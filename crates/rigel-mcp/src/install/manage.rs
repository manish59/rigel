//! Looking at, writing and removing Rigel's entry in AI assistants' config files: which
//! assistants are installed ([`detect`]), whether Rigel is connected ([`status`]), connecting
//! ([`connect`], [`install_write`]) and disconnecting ([`disconnect`], [`remove`]).
//!
//! Every function takes the folders it works in as arguments (`base` is the project folder for
//! [`Scope::Project`] and the home folder for [`Scope::User`]), so tests use temp folders and
//! never touch the real home. Environment overrides (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
//! `XDG_CONFIG_HOME`, `APPDATA`) travel in an [`Env`]; the short names use the process
//! environment only when `base` is the real home folder, the `*_env` names take it explicitly.
//!
//! No network is used and no shell is involved. The only process ever started is the
//! `claude` program, for [`connect`] and [`disconnect`] of Claude Code's user-level config
//! (its `~/.claude.json` is a live state file that a running session rewrites, so Claude's own
//! `claude mcp add|remove` does the edit); it is run with an argument list, a time limit and
//! captured stderr, in its own process group that a timeout kills. Without `claude` the file is edited directly and the outcome says so.
//! Only the `rigel` entry is ever added or removed; every other server and key is kept, a
//! symlinked file is written through, a dangling symlink is refused, and a file keeps its
//! permissions (and is refused when it belongs to another user).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::{Client, Format, Scope, merge_at};

/// What `detect` found for one assistant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    /// The assistant.
    pub client: Client,
    /// True when its program is on `PATH` or its config folder exists.
    pub installed: bool,
    /// The program found on `PATH`, if any.
    pub binary: Option<PathBuf>,
    /// The user-level config file (it may not exist yet), if the assistant has one.
    pub user_config: Option<PathBuf>,
}

/// Whether Rigel is connected to one assistant at one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// There is no `rigel` entry (or no config file).
    NotConfigured,
    /// A `rigel` entry that runs the `rigel` program with `mcp`.
    Configured {
        /// The program the assistant starts.
        command: String,
        /// Its arguments (`mcp`, plus `--trust-project` / `--allow-agent-writes` if set).
        args: Vec<String>,
    },
    /// An entry named `rigel` that runs something else; Rigel never edits or removes it.
    ConfiguredOther {
        /// The program the entry starts (empty when the entry has none).
        command: String,
        /// Its arguments.
        args: Vec<String>,
    },
    /// The config file cannot be read or understood; the reason is for the user.
    Unreadable(String),
}

/// What `remove` did (or, without `write`, would do).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// There was no `rigel` entry.
    NotConfigured,
    /// An entry named `rigel` runs something else; it was left alone.
    LeftAlone(PathBuf),
    /// The entry was removed from this file.
    Removed(PathBuf),
    /// Dry run: the entry is in this file and would be removed.
    WouldRemove(PathBuf),
}

/// How [`connect`] made the change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Through the assistant's own command (`claude mcp add`).
    Cli,
    /// By editing the config file.
    File,
}

/// What [`connect`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectOutcome {
    /// How the entry was added.
    pub via: Via,
    /// The config file that now holds the entry.
    pub path: PathBuf,
    /// False when Rigel was already connected and nothing was changed.
    pub changed: bool,
    /// Something the user should know (for example that `claude` was not found and the file
    /// was edited directly, or that Rigel was already connected).
    pub note: Option<String>,
}

/// Environment values that move an assistant's config file. Pass it explicitly so tests never
/// read the real environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    /// The home folder.
    pub home: PathBuf,
    /// `%APPDATA%` (Windows; VS Code's user folder).
    pub appdata: Option<PathBuf>,
    /// `XDG_CONFIG_HOME` (Linux; VS Code's user folder).
    pub xdg_config_home: Option<PathBuf>,
    /// `CODEX_HOME` (Codex's folder instead of `~/.codex`).
    pub codex_home: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR` (Claude Code's folder instead of the home folder).
    pub claude_config_dir: Option<PathBuf>,
    /// Also look for programs in well-known system folders (`/opt/homebrew/bin`,
    /// `/usr/local/bin`): a desktop app started by the OS has a short `PATH`. Off for tests.
    pub search_system_dirs: bool,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

impl Env {
    /// `home` with no overrides.
    pub fn bare(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            ..Self::default()
        }
    }

    /// `home` with the overrides found in this process's environment.
    pub fn from_process(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            appdata: env_path("APPDATA"),
            xdg_config_home: env_path("XDG_CONFIG_HOME"),
            codex_home: env_path("CODEX_HOME"),
            claude_config_dir: env_path("CLAUDE_CONFIG_DIR"),
            search_system_dirs: true,
        }
    }

    /// Process overrides when `base` is the real home folder, none otherwise (a temp folder in
    /// a test is never affected by the developer's environment).
    pub fn for_base(base: &Path) -> Self {
        let real = home_dir().is_some_and(|h| {
            h == base
                || matches!(
                    (
                        rigel_model::portable::canonicalize(&h),
                        rigel_model::portable::canonicalize(base)
                    ),
                    (Ok(a), Ok(b)) if a == b
                )
        });
        if real {
            Self::from_process(base)
        } else {
            Self::bare(base)
        }
    }
}

/// The user's home folder (`USERPROFILE`, else `HOME` on Windows; `HOME`, else `USERPROFILE`
/// elsewhere).
pub fn home_dir() -> Option<PathBuf> {
    let (first, second) = if cfg!(windows) {
        ("USERPROFILE", "HOME")
    } else {
        ("HOME", "USERPROFILE")
    };
    env_path(first).or_else(|| env_path(second))
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, s| p.join(s))
}

/// The user-level config file of `client` (before symlinks are resolved), honouring `env`.
/// `None` when the client has none.
pub fn user_config_path(client: Client, env: &Env) -> Option<PathBuf> {
    let rel = client.config_path(Scope::User)?;
    Some(match client {
        Client::Claude => match &env.claude_config_dir {
            Some(d) => d.join(".claude.json"),
            None => join_rel(&env.home, rel),
        },
        Client::Codex => match &env.codex_home {
            Some(d) => d.join("config.toml"),
            None => join_rel(&env.home, rel),
        },
        Client::Vscode if cfg!(windows) => env
            .appdata
            .clone()
            .unwrap_or_else(|| env.home.join("AppData").join("Roaming"))
            .join("Code")
            .join("User")
            .join("mcp.json"),
        Client::Vscode if !cfg!(target_os = "macos") => env
            .xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("Code")
            .join("User")
            .join("mcp.json"),
        _ => join_rel(&env.home, rel),
    })
}

/// The config file of `client` at `scope` under `base` (the project folder for project scope,
/// the home folder for user scope). A symlinked file is resolved to its real path. `None` when
/// the client has no file at that scope.
pub fn config_file(client: Client, scope: Scope, base: &Path) -> Option<PathBuf> {
    config_file_env(client, scope, base, &Env::for_base(base))
}

/// [`config_file`] with explicit environment overrides (used for user scope).
pub fn config_file_env(client: Client, scope: Scope, base: &Path, env: &Env) -> Option<PathBuf> {
    let target = match scope {
        Scope::User => user_config_path(client, env)?,
        Scope::Project => join_rel(base, client.config_path(scope)?),
    };
    Some(rigel_model::portable::canonicalize(&target).unwrap_or(target))
}

/// Refuses a path that is still a symlink after resolution (its target does not exist).
fn check_not_dangling(path: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "{} is a symlink whose target does not exist; fix or remove the link, then run \
             this again. Nothing was changed.",
            path.display()
        ));
    }
    Ok(())
}

/// The program names and home-relative paths that show an assistant is installed.
fn markers(client: Client) -> (&'static [&'static str], &'static [&'static str]) {
    match client {
        Client::Claude => (&["claude"], &[".claude", ".claude.json"]),
        Client::Vscode => (&["code"], &[".vscode"]),
        Client::Gemini => (
            &["gemini"],
            &[".gemini/settings.json", ".gemini/oauth_creds.json"],
        ),
        Client::Cursor => (&["cursor"], &[".cursor"]),
        Client::Codex => (&["codex"], &[".codex"]),
        Client::Copilot => (&["copilot"], &[".copilot"]),
        Client::Antigravity => (&["antigravity"], &[".gemini/antigravity"]),
        Client::Generic => (&[], &[]),
    }
}

/// The file names tried for the program `name` in one folder. On Windows never the bare name
/// (an extensionless file next to `claude.cmd` is not runnable): `.exe`, `.cmd`, `.bat` in that
/// order; elsewhere the bare name.
pub fn candidate_names(name: &str, windows: bool) -> Vec<String> {
    if windows {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|e| format!("{name}.{e}"))
            .collect()
    } else {
        vec![name.to_owned()]
    }
}

fn find_in_dirs(name: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let names = candidate_names(name, cfg!(windows));
    dirs.into_iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

fn find_on_path(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    find_in_dirs(name, std::env::split_paths(path_var))
}

/// Folders where command-line programs are usually installed, besides `PATH`: the user's
/// `~/.local/bin`, `~/.claude/local`, npm's global folder, and (with
/// [`Env::search_system_dirs`]) Homebrew's and `/usr/local/bin`.
pub fn extra_bin_dirs(env: &Env) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if !env.home.as_os_str().is_empty() {
        v.push(env.home.join(".local").join("bin"));
        v.push(env.home.join(".claude").join("local"));
        if cfg!(windows) {
            v.push(
                env.appdata
                    .clone()
                    .unwrap_or_else(|| env.home.join("AppData").join("Roaming"))
                    .join("npm"),
            );
        } else {
            v.push(env.home.join(".npm-global").join("bin"));
        }
    }
    if let Some(d) = &env.claude_config_dir {
        v.push(d.join("local"));
    }
    if env.search_system_dirs && !cfg!(windows) {
        v.push(PathBuf::from("/opt/homebrew/bin"));
        v.push(PathBuf::from("/usr/local/bin"));
    }
    v
}

/// The program of `client` on `path_var` (for example `claude`), if any.
pub fn find_binary(client: Client, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let pv = path_var?;
    markers(client).0.iter().find_map(|b| find_on_path(b, pv))
}

/// [`find_binary`] that also looks in the well-known folders of [`extra_bin_dirs`] (a GUI app
/// started by the OS has a minimal `PATH`).
pub fn find_binary_env(client: Client, path_var: Option<&OsStr>, env: &Env) -> Option<PathBuf> {
    markers(client).0.iter().find_map(|b| {
        path_var
            .and_then(|pv| find_on_path(b, pv))
            .or_else(|| find_in_dirs(b, extra_bin_dirs(env)))
    })
}

/// True when `path`'s file name is `rigel` (or `rigel.exe`), excluding Cargo test binaries
/// such as `rigel-<hash>`.
fn is_rigel_binary(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    stem == "rigel"
}

/// Resolve an absolute `rigel` executable path when available:
/// 1. If `exe` is a `rigel` binary, prefer the first `rigel` entry on `path_var` or in
///    [`extra_bin_dirs`] that points to the same canonical file (so Homebrew or
///    version-manager symlinks survive upgrades).
/// 2. Otherwise search `path_var`, then [`extra_bin_dirs`] (including `~/.local/bin`), for an
///    installed `rigel` executable (so `cargo run -- mcp install` does not write
///    `target/debug/rigel` when an installed `rigel` exists).
/// 3. Fall back to `exe` itself when it is an absolute `rigel` binary, else `"rigel"`.
pub fn resolve_rigel_command(exe: Option<&Path>, path_var: Option<&OsStr>, env: &Env) -> String {
    let search_dirs = || {
        let from_path = path_var
            .into_iter()
            .flat_map(std::env::split_paths)
            .filter(|d| d.is_absolute());
        let from_extra = extra_bin_dirs(env).into_iter().filter(|d| d.is_absolute());
        from_path.chain(from_extra)
    };
    let names = candidate_names("rigel", cfg!(windows));

    if let Some(exe) = exe
        && is_rigel_binary(exe)
        && let Ok(want) = rigel_model::portable::canonicalize(exe)
    {
        for dir in search_dirs() {
            for n in &names {
                let c = dir.join(n);
                if c.is_file()
                    && rigel_model::portable::canonicalize(&c).is_ok_and(|x| x == want)
                    && let Some(s) = c.to_str()
                {
                    return s.to_owned();
                }
            }
        }
    }

    for dir in search_dirs() {
        for n in &names {
            let c = dir.join(n);
            if c.is_file()
                && let Some(s) = c.to_str()
            {
                return s.to_owned();
            }
        }
    }

    if let Some(exe) = exe
        && is_rigel_binary(exe)
        && exe.is_absolute()
        && let Some(s) = exe.to_str()
    {
        return s.to_owned();
    }

    "rigel".to_owned()
}

/// Choose the `command` string to write for `client` at `scope`.
///
/// Project-scope configs always keep the portable `"rigel"`. User-scope configs for GUI
/// clients ([`Client::is_gui`]: Antigravity, Cursor, VS Code) resolve `rigel` to an absolute
/// executable path so macOS/desktop GUI apps launched without `~/.local/bin` on `PATH` can
/// start Rigel reliably.
pub fn command_for_install(
    client: Client,
    scope: Scope,
    exe: Option<&Path>,
    path_var: Option<&OsStr>,
    env: &Env,
) -> String {
    if scope == Scope::User && client.is_gui() {
        resolve_rigel_command(exe, path_var, env)
    } else {
        "rigel".to_owned()
    }
}

/// Which assistants are installed, judged from files only: a program on `path_var` or a config
/// folder under `home`. One entry per client in [`Client::ALL`] order.
pub fn detect(home: &Path, path_var: Option<&OsStr>) -> Vec<Detected> {
    detect_env(&Env::for_base(home), path_var)
}

/// [`detect`] with explicit environment overrides.
pub fn detect_env(env: &Env, path_var: Option<&OsStr>) -> Vec<Detected> {
    Client::ALL
        .iter()
        .map(|&client| {
            let (_, dirs) = markers(client);
            let binary = find_binary_env(client, path_var, env);
            let mut marker = dirs.iter().any(|d| join_rel(&env.home, d).exists());
            marker |= match client {
                Client::Claude => env.claude_config_dir.as_ref().is_some_and(|d| d.exists()),
                Client::Codex => env.codex_home.as_ref().is_some_and(|d| d.exists()),
                _ => false,
            };
            Detected {
                client,
                installed: binary.is_some() || marker,
                binary,
                user_config: config_file_env(client, Scope::User, &env.home, env),
            }
        })
        .collect()
}

/// [`detect`] for this machine: the real home folder, process environment and `PATH`. Without
/// a home folder only programs on `PATH` are found.
pub fn detect_system() -> Vec<Detected> {
    let home = home_dir().unwrap_or_default();
    detect_env(
        &Env::from_process(&home),
        std::env::var_os("PATH").as_deref(),
    )
}

fn read_existing(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

type Entry = Option<(String, Vec<String>)>;

fn json_strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Command and args of the `rigel` entry in a config text; `Ok(None)` when there is none.
fn parse_entry(text: &str, client: Client, label: &str) -> Result<Entry, String> {
    match client.format() {
        Format::Json => {
            if text.trim().is_empty() {
                return Ok(None);
            }
            let root: Value = serde_json::from_str(text)
                .map_err(|e| format!("{label} is not valid JSON ({e})"))?;
            let Some(obj) = root.as_object() else {
                return Err(format!("{label} does not hold a JSON object"));
            };
            let Some(servers) = obj.get(client.servers_key()) else {
                return Ok(None);
            };
            let Some(servers) = servers.as_object() else {
                return Err(format!(
                    "`{}` in {label} is not an object",
                    client.servers_key()
                ));
            };
            Ok(servers.get("rigel").map(|e| {
                (
                    e.get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    json_strings(e.get("args")),
                )
            }))
        }
        Format::Toml => {
            let t: toml::Table = text.parse().map_err(|e: toml::de::Error| {
                format!("{label} is not valid TOML ({})", e.message())
            })?;
            let Some(e) = t
                .get("mcp_servers")
                .and_then(|m| m.as_table())
                .and_then(|m| m.get("rigel"))
            else {
                return Ok(None);
            };
            let command = e
                .get("command")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_owned();
            let args = e
                .get("args")
                .and_then(|a| a.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some((command, args)))
        }
    }
}

/// True for the entry Rigel writes: the `rigel` program run with `mcp`.
fn is_ours(command: &str, args: &[String]) -> bool {
    let name = command.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    stem == "rigel" && args.first().is_some_and(|a| a == "mcp")
}

/// Whether Rigel is connected to `client` at `scope`. Read-only; a missing file is
/// [`Status::NotConfigured`].
pub fn status(client: Client, scope: Scope, base: &Path) -> Status {
    status_env(client, scope, base, &Env::for_base(base))
}

/// [`status`] with explicit environment overrides.
pub fn status_env(client: Client, scope: Scope, base: &Path, env: &Env) -> Status {
    let Some(path) = config_file_env(client, scope, base, env) else {
        return Status::NotConfigured;
    };
    if let Err(e) = check_not_dangling(&path) {
        return Status::Unreadable(e);
    }
    let text = match read_existing(&path) {
        Ok(Some(t)) => t,
        Ok(None) => return Status::NotConfigured,
        Err(e) => return Status::Unreadable(e),
    };
    match parse_entry(&text, client, &path.display().to_string()) {
        Ok(None) => Status::NotConfigured,
        Ok(Some((command, args))) if is_ours(&command, &args) => {
            Status::Configured { command, args }
        }
        Ok(Some((command, args))) => Status::ConfiguredOther { command, args },
        Err(e) => Status::Unreadable(e),
    }
}

/// Refuses to continue when the temp file and the file it replaces have different owners (the
/// command was run with `sudo`, which would leave a root-owned file in the user's home).
#[cfg(unix)]
fn check_same_owner(tmp_uid: u32, target_uid: u32, target: &Path) -> Result<(), String> {
    if tmp_uid == target_uid {
        return Ok(());
    }
    Err(format!(
        "{} belongs to another user; run this as the user who owns it, not with sudo. \
         Nothing was changed.",
        target.display()
    ))
}

/// The user id this process runs as, learned from the owner of a file it just created.
#[cfg(unix)]
fn effective_uid(dir: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = dir.join(format!(".rigel-uid-{}-{nanos}", std::process::id()));
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .ok()?;
    let uid = f.metadata().ok().map(|m| m.uid());
    drop(f);
    let _ = std::fs::remove_file(&p);
    uid
}

/// Refuses (Unix) when `target`, or the nearest existing folder above it, belongs to another
/// user than the one running this: the command was run with `sudo`. Checked before any write
/// and before `claude` is started. Nothing is changed when it refuses.
pub fn check_owner(target: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // The nearest existing folder: the probe file goes there (the filesystem the write
        // lands on), and its owner, or the target's, is compared with ours.
        let Some(dir) = target.ancestors().skip(1).find(|p| p.is_dir()) else {
            return Ok(());
        };
        let owner = std::fs::metadata(target)
            .or_else(|_| std::fs::metadata(dir))
            .map(|m| m.uid());
        let Ok(owner) = owner else {
            return Ok(());
        };
        let me = match effective_uid(dir) {
            Some(me) => me,
            // Can't create a file there: the write fails anyway unless we are another user.
            None => std::env::temp_dir()
                .is_dir()
                .then(|| effective_uid(&std::env::temp_dir()))
                .flatten()
                .ok_or_else(|| {
                    format!(
                        "Could not check who owns {}; nothing was changed. Check the folder's \
                         permissions.",
                        target.display()
                    )
                })?,
        };
        check_same_owner(me, owner, target)
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Ok(())
    }
}

/// Write `bytes` to `target` through a temp file in the same folder (atomic rename). An
/// existing file's permissions are kept: the temp file gets them at creation, so the new
/// content is never readable by more users than the old file was. Refused when `target` is a
/// dangling symlink, or (Unix) when it belongs to another user than the one running this.
pub fn write_keeping_mode(target: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    check_not_dangling(target)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = target.with_file_name(format!(
        ".{}.rigel-{}-{nanos}.tmp",
        target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = std::fs::metadata(target)
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0o644);
        o.mode(mode);
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut refusal: Option<String> = None;
    let result = (|| -> std::io::Result<()> {
        let mut f = o.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(t) = std::fs::metadata(target)
                && let Err(e) = check_same_owner(f.metadata()?.uid(), t.uid(), target)
            {
                refusal = Some(e);
                return Err(std::io::Error::other("owner differs"));
            }
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            // The creation mode is cut by the umask; restore the file's own.
            if let Ok(m) = std::fs::metadata(target) {
                std::fs::set_permissions(&tmp, m.permissions())?;
            }
        }
        std::fs::rename(&tmp, target)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(refusal.unwrap_or_else(|| format!("cannot write {}: {e}", target.display())));
    }
    Ok(())
}

/// Merge the `rigel` entry (`command` with `args`) into `client`'s config file at `scope` and
/// write it; returns the file written. Refuses what [`merge_at`] refuses (invalid file, an
/// existing Codex table), an existing `rigel` entry that runs something else, and a dangling
/// symlink, and leaves the file untouched then. This edits the file directly; for Claude Code's
/// user-level config prefer [`connect`].
pub fn install_write(
    client: Client,
    scope: Scope,
    base: &Path,
    command: &str,
    args: &[String],
) -> Result<PathBuf, String> {
    install_write_env(client, scope, base, &Env::for_base(base), command, args)
}

/// [`install_write`] with explicit environment overrides.
pub fn install_write_env(
    client: Client,
    scope: Scope,
    base: &Path,
    env: &Env,
    command: &str,
    args: &[String],
) -> Result<PathBuf, String> {
    let target = config_file_env(client, scope, base, env).ok_or_else(|| {
        format!(
            "{} has no {} config file",
            client.label(),
            if scope == Scope::User {
                "user-level"
            } else {
                "project"
            }
        )
    })?;
    check_not_dangling(&target)?;
    if let Status::ConfiguredOther { command: c, .. } = status_env(client, scope, base, env) {
        return Err(other_entry_message(&target, &c));
    }
    check_owner(&target)?;
    let existing = read_existing(&target)?;
    let text = merge_at(
        existing.as_deref(),
        client,
        command,
        args,
        &target.display().to_string(),
    )?;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    write_keeping_mode(&target, text.as_bytes())?;
    Ok(target)
}

fn other_entry_message(target: &Path, command: &str) -> String {
    format!(
        "{} already has a `rigel` entry that runs {}; Rigel will not replace it. Remove or \
         rename that entry, then run this again. Nothing was changed.",
        target.display(),
        if command.is_empty() {
            "something else"
        } else {
            command
        }
    )
}

/// Longest time a `claude` command may run.
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(30);

/// Run `bin` with `args` (no shell), a time limit and captured stderr. Home and the Claude
/// config folder are passed from `env`, so a fake home stays fake.
fn run_program(bin: &Path, args: &[&str], env: &Env, timeout: Duration) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let name = bin
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "program".into());
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env("HOME", &env.home)
        .env("USERPROFILE", &env.home);
    match &env.claude_config_dir {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    #[cfg(unix)]
    {
        // Its own process group, so a timeout stops the program and everything it started.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
    let stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = s.by_ref().take(8192).read_to_end(&mut buf);
            let _ = std::io::copy(&mut s, &mut std::io::sink());
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() >= timeout => {
                #[cfg(unix)]
                let _ = Command::new("kill")
                    .args(["-s", "KILL", "--", &format!("-{}", child.id())])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                // A grandchild may still hold the pipe: do not wait for the reader.
                drop(reader);
                return Err(format!(
                    "`{name}` did not finish within {} seconds and was stopped. Nothing was \
                     changed by Rigel.",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("cannot wait for `{name}`: {e}")),
        }
    };
    let err = reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let detail: String = err.trim().chars().take(400).collect();
    Err(format!(
        "`{name} {}` failed ({status}){}{detail}",
        args.iter().take(3).copied().collect::<Vec<_>>().join(" "),
        if detail.is_empty() { "" } else { ": " }
    ))
}

/// Connect Rigel to `client` at `scope`. For Claude Code's user-level config with `claude_bin`
/// given (see [`find_binary`]) this runs `claude mcp add --scope user rigel -- <command>
/// <args>`, because `~/.claude.json` is Claude's live state file; otherwise it edits the file
/// like [`install_write`] (and says so in the outcome's note when `claude` was expected).
/// An entry named `rigel` that runs something else is refused; one that is already ours is
/// left as is.
pub fn connect(
    client: Client,
    scope: Scope,
    base: &Path,
    claude_bin: Option<&Path>,
    command: &str,
    args: &[String],
) -> Result<ConnectOutcome, String> {
    connect_env(
        client,
        scope,
        base,
        &Env::for_base(base),
        claude_bin,
        command,
        args,
    )
}

/// [`connect`] with explicit environment overrides.
pub fn connect_env(
    client: Client,
    scope: Scope,
    base: &Path,
    env: &Env,
    claude_bin: Option<&Path>,
    command: &str,
    args: &[String],
) -> Result<ConnectOutcome, String> {
    let claude_user = client == Client::Claude && scope == Scope::User;
    if !claude_user {
        let path = install_write_env(client, scope, base, env, command, args)?;
        return Ok(ConnectOutcome {
            via: Via::File,
            path,
            changed: true,
            note: None,
        });
    }
    let path = config_file_env(client, scope, base, env)
        .ok_or_else(|| "Claude Code has no user-level config file".to_owned())?;
    match status_env(client, scope, base, env) {
        Status::Configured { .. } => {
            return Ok(ConnectOutcome {
                via: if claude_bin.is_some() {
                    Via::Cli
                } else {
                    Via::File
                },
                path,
                changed: false,
                note: Some("Rigel was already connected, so nothing was changed.".into()),
            });
        }
        Status::ConfiguredOther { command: c, .. } => {
            return Err(other_entry_message(&path, &c));
        }
        Status::Unreadable(why) => return Err(format!("{why}. Nothing was changed.")),
        Status::NotConfigured => {}
    }
    check_owner(&path)?;
    if let Some(bin) = claude_bin {
        let mut a: Vec<&str> = vec!["mcp", "add", "--scope", "user", "rigel", "--", command];
        a.extend(args.iter().map(String::as_str));
        run_program(bin, &a, env, CLAUDE_TIMEOUT)?;
        return Ok(ConnectOutcome {
            via: Via::Cli,
            path,
            changed: true,
            note: None,
        });
    }
    let path = install_write_env(client, scope, base, env, command, args)?;
    Ok(ConnectOutcome {
        via: Via::File,
        path,
        changed: true,
        note: Some(
            "Claude Code's `claude` command was not found, so the file was edited directly. \
             If Claude Code is running, quit it and run this again: it may overwrite the file."
                .into(),
        ),
    })
}

/// Remove the `rigel` entry from `client`'s config file at `scope`, keeping everything else.
/// Only an entry that runs Rigel (`rigel mcp ...`, with any extra flags) is removed; one that
/// runs something else is [`RemoveOutcome::LeftAlone`]. Without `write` nothing changes and the
/// result says what would happen. Codex: only the `[mcp_servers.rigel]` table Rigel writes is
/// cut out; any other shape is refused with a message. For Claude Code's user-level config use
/// [`disconnect`].
pub fn remove(
    client: Client,
    scope: Scope,
    base: &Path,
    write: bool,
) -> Result<RemoveOutcome, String> {
    remove_env(client, scope, base, &Env::for_base(base), write)
}

/// [`remove`] with explicit environment overrides.
pub fn remove_env(
    client: Client,
    scope: Scope,
    base: &Path,
    env: &Env,
    write: bool,
) -> Result<RemoveOutcome, String> {
    let Some(path) = config_file_env(client, scope, base, env) else {
        return Ok(RemoveOutcome::NotConfigured);
    };
    match status_env(client, scope, base, env) {
        Status::NotConfigured => return Ok(RemoveOutcome::NotConfigured),
        Status::ConfiguredOther { .. } => return Ok(RemoveOutcome::LeftAlone(path)),
        Status::Unreadable(why) => return Err(format!("{why}. Nothing was changed.")),
        Status::Configured { .. } => {}
    }
    let text = read_existing(&path)?.unwrap_or_default();
    let label = path.display().to_string();
    // Checked even on a dry run, so a refusal shows before anyone asks for --write.
    let Some(new) = remove_text(&text, client, &label)? else {
        return Ok(RemoveOutcome::NotConfigured);
    };
    if !write {
        return Ok(RemoveOutcome::WouldRemove(path));
    }
    check_owner(&path)?;
    write_keeping_mode(&path, new.as_bytes())?;
    Ok(RemoveOutcome::Removed(path))
}

/// Disconnect Rigel from `client` at `scope`. For Claude Code's user-level config with
/// `claude_bin` given and an entry that is ours, this runs `claude mcp remove --scope user
/// rigel`; in every other case it is [`remove`]. Without `write` nothing changes.
pub fn disconnect(
    client: Client,
    scope: Scope,
    base: &Path,
    claude_bin: Option<&Path>,
    write: bool,
) -> Result<RemoveOutcome, String> {
    disconnect_env(client, scope, base, &Env::for_base(base), claude_bin, write)
}

/// [`disconnect`] with explicit environment overrides.
pub fn disconnect_env(
    client: Client,
    scope: Scope,
    base: &Path,
    env: &Env,
    claude_bin: Option<&Path>,
    write: bool,
) -> Result<RemoveOutcome, String> {
    let via_cli = client == Client::Claude && scope == Scope::User && claude_bin.is_some();
    if !via_cli {
        return remove_env(client, scope, base, env, write);
    }
    let Some(bin) = claude_bin else {
        return remove_env(client, scope, base, env, write);
    };
    let Some(path) = config_file_env(client, scope, base, env) else {
        return Ok(RemoveOutcome::NotConfigured);
    };
    match status_env(client, scope, base, env) {
        Status::NotConfigured => Ok(RemoveOutcome::NotConfigured),
        Status::ConfiguredOther { .. } => Ok(RemoveOutcome::LeftAlone(path)),
        Status::Unreadable(why) => Err(format!("{why}. Nothing was changed.")),
        Status::Configured { .. } if !write => Ok(RemoveOutcome::WouldRemove(path)),
        Status::Configured { .. } => {
            check_owner(&path)?;
            run_program(
                bin,
                &["mcp", "remove", "--scope", "user", "rigel"],
                env,
                CLAUDE_TIMEOUT,
            )?;
            Ok(RemoveOutcome::Removed(path))
        }
    }
}

/// The config text without the `rigel` entry; `None` when it has none. `label` names the file
/// in errors.
pub fn remove_text(existing: &str, client: Client, label: &str) -> Result<Option<String>, String> {
    match client.format() {
        Format::Json => remove_json(existing, client, label),
        Format::Toml => remove_toml(existing, label),
    }
}

fn remove_json(existing: &str, client: Client, label: &str) -> Result<Option<String>, String> {
    if existing.trim().is_empty() {
        return Ok(None);
    }
    let mut root: Value = serde_json::from_str(existing)
        .map_err(|e| format!("{label} is not valid JSON ({e}). Nothing was changed."))?;
    let Some(servers) = root
        .as_object_mut()
        .and_then(|o| o.get_mut(client.servers_key()))
        .and_then(Value::as_object_mut)
    else {
        return Ok(None);
    };
    if !servers.contains_key("rigel") {
        return Ok(None);
    }
    // Rebuild without the entry: keeps every other server in its place.
    let kept: serde_json::Map<String, Value> = std::mem::take(servers)
        .into_iter()
        .filter(|(k, _)| k != "rigel")
        .collect();
    *servers = kept;
    let mut text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok(Some(text))
}

fn remove_toml(existing: &str, label: &str) -> Result<Option<String>, String> {
    let table: toml::Table = existing.parse().map_err(|e: toml::de::Error| {
        format!(
            "{label} is not valid TOML ({}). Nothing was changed.",
            e.message()
        )
    })?;
    let Some(entry) = table
        .get("mcp_servers")
        .and_then(|m| m.as_table())
        .and_then(|m| m.get("rigel"))
    else {
        return Ok(None);
    };
    let refuse = |why: &str| {
        format!(
            "{label}: {why}, so Rigel will not edit your file. Delete the [mcp_servers.rigel] \
             table by hand. Nothing was changed."
        )
    };
    let only_ours = entry
        .as_table()
        .is_some_and(|t| t.keys().all(|k| k == "command" || k == "args"));
    if !only_ours {
        return Err(refuse(
            "[mcp_servers.rigel] has more than a command and args",
        ));
    }
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let Some(start) = lines.iter().position(|l| l.trim() == "[mcp_servers.rigel]") else {
        return Err(refuse(
            "[mcp_servers.rigel] is written in a form Rigel did not write",
        ));
    };
    let mut end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| start + 1 + i);
    // The block must be exactly the one-line `command` and `args` keys.
    let simple = lines[start + 1..end].iter().all(|l| {
        let t = l.trim();
        t.is_empty()
            || ["command", "args"].iter().any(|k| {
                t.strip_prefix(k)
                    .is_some_and(|r| r.trim_start().starts_with('='))
            })
    });
    if !simple {
        return Err(refuse(
            "[mcp_servers.rigel] has comments or multi-line values",
        ));
    }
    while end > start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let from = if start > 0 && lines[start - 1].trim().is_empty() {
        start - 1
    } else {
        start
    };
    let mut out: String = lines[..from].concat();
    out.push_str(&lines[end..].concat());
    let still = out.parse::<toml::Table>().map_err(|e| {
        refuse(&format!(
            "removing the table would break the file ({})",
            e.message()
        ))
    })?;
    if still
        .get("mcp_servers")
        .and_then(|m| m.as_table())
        .is_some_and(|m| m.contains_key("rigel"))
    {
        return Err(refuse("the table could not be cut out cleanly"));
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn margs() -> Vec<String> {
        vec!["mcp".to_owned()]
    }

    #[test]
    fn detect_uses_path_and_home_folders_only() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let bin = d.path().join("bin");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        std::fs::write(bin.join(name), "").unwrap();
        let path = std::env::join_paths([&bin]).unwrap();
        let all = detect(&home, Some(&path));
        assert_eq!(all.len(), Client::ALL.len());
        let get = |c| all.iter().find(|x| x.client == c).unwrap();
        assert!(get(Client::Claude).installed && get(Client::Claude).binary.is_some());
        assert!(get(Client::Codex).installed && get(Client::Codex).binary.is_none());
        assert!(!get(Client::Cursor).installed);
        assert!(!get(Client::Gemini).installed);
        assert!(
            get(Client::Codex)
                .user_config
                .as_ref()
                .unwrap()
                .ends_with("config.toml")
        );
        // Nothing found with an empty home and no PATH.
        assert!(
            detect(&d.path().join("none"), None)
                .iter()
                .all(|x| !x.installed)
        );
    }

    #[test]
    fn status_install_remove_round_trip_json() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        for client in [
            Client::Claude,
            Client::Gemini,
            Client::Cursor,
            Client::Copilot,
            Client::Vscode,
        ] {
            assert_eq!(
                status(client, Scope::User, home),
                Status::NotConfigured,
                "{client:?}"
            );
            let p = config_file(client, Scope::User, home).unwrap();
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            let key = client.servers_key();
            std::fs::write(
                &p,
                format!(
                    r#"{{"theme":"dark","{key}":{{"a":{{"command":"x"}},"b":{{"command":"y"}}}}}}"#
                ),
            )
            .unwrap();
            install_write(client, Scope::User, home, "rigel", &margs()).unwrap();
            assert!(matches!(
                status(client, Scope::User, home),
                Status::Configured { .. }
            ));
            // Dry run changes nothing.
            let before = std::fs::read_to_string(&p).unwrap();
            assert!(matches!(
                remove(client, Scope::User, home, false).unwrap(),
                RemoveOutcome::WouldRemove(_)
            ));
            assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
            assert!(matches!(
                remove(client, Scope::User, home, true).unwrap(),
                RemoveOutcome::Removed(_)
            ));
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
            assert_eq!(v["theme"], "dark");
            assert_eq!(v[key]["a"]["command"], "x");
            assert_eq!(v[key]["b"]["command"], "y");
            assert!(v[key].get("rigel").is_none());
            assert_eq!(status(client, Scope::User, home), Status::NotConfigured);
            assert_eq!(
                remove(client, Scope::User, home, true).unwrap(),
                RemoveOutcome::NotConfigured
            );
        }
    }

    #[test]
    fn other_entry_is_left_alone_and_broken_files_are_unreadable() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let p = config_file(Client::Cursor, Scope::User, home).unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let text = r#"{"mcpServers":{"rigel":{"command":"node","args":["my.js"]}}}"#;
        std::fs::write(&p, text).unwrap();
        assert!(matches!(
            status(Client::Cursor, Scope::User, home),
            Status::ConfiguredOther { ref command, .. } if command == "node"
        ));
        assert!(matches!(
            remove(Client::Cursor, Scope::User, home, true).unwrap(),
            RemoveOutcome::LeftAlone(_)
        ));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), text);
        std::fs::write(&p, "{oops").unwrap();
        assert!(matches!(
            status(Client::Cursor, Scope::User, home),
            Status::Unreadable(_)
        ));
        assert!(remove(Client::Cursor, Scope::User, home, true).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{oops");
        // An absolute path to rigel (or rigel.exe) still counts as ours.
        assert!(is_ours("/usr/local/bin/rigel", &margs()));
        assert!(is_ours(r"C:\Rigel\rigel.exe", &margs()));
        assert!(!is_ours("rigel", &["serve".to_owned()]));
    }

    #[test]
    fn codex_remove_cuts_only_the_table_it_wrote() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let p = config_file(Client::Codex, Scope::User, home).unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let old = "# mine\nmodel = \"m\"\n\n[mcp_servers.other]\ncommand = \"o\"\n";
        std::fs::write(&p, old).unwrap();
        install_write(Client::Codex, Scope::User, home, "rigel", &margs()).unwrap();
        assert!(matches!(
            status(Client::Codex, Scope::User, home),
            Status::Configured { .. }
        ));
        remove(Client::Codex, Scope::User, home, true).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), old);
        // In the middle of the file, with a table after it.
        let mid = "a = 1\n\n[mcp_servers.rigel]\ncommand = \"rigel\"\nargs = [\"mcp\"]\n\n[other]\nb = 2\n";
        std::fs::write(&p, mid).unwrap();
        remove(Client::Codex, Scope::User, home, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "a = 1\n\n[other]\nb = 2\n"
        );
        // A hand-edited table (comment, extra key, inline form) is refused untouched.
        for odd in [
            "[mcp_servers.rigel]\ncommand = \"rigel\"\n# keep me\nargs = [\"mcp\"]\n",
            "[mcp_servers.rigel]\ncommand = \"rigel\"\nargs = [\"mcp\"]\nenv = { A = \"1\" }\n",
            "[mcp_servers]\nrigel = { command = \"rigel\", args = [\"mcp\"] }\n",
        ] {
            std::fs::write(&p, odd).unwrap();
            let e = remove(Client::Codex, Scope::User, home, true).unwrap_err();
            assert!(e.contains("Nothing was changed"), "{e}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), odd);
        }
    }

    #[test]
    fn project_scope_works_in_a_project_folder() {
        let d = tempfile::tempdir().unwrap();
        install_write(Client::Claude, Scope::Project, d.path(), "rigel", &margs()).unwrap();
        assert!(d.path().join(".mcp.json").is_file());
        assert!(matches!(
            status(Client::Claude, Scope::Project, d.path()),
            Status::Configured { .. }
        ));
        assert!(config_file(Client::Copilot, Scope::Project, d.path()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn remove_keeps_mode_and_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        let real = d.path().join("dots.json");
        std::fs::write(
            &real,
            r#"{"mcpServers":{"o":{"command":"x"},"rigel":{"command":"rigel","args":["mcp"]}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = home.join(".copilot/mcp-config.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        remove(Client::Copilot, Scope::User, &home, true).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
        assert!(v["mcpServers"].get("rigel").is_none());
        assert_eq!(v["mcpServers"]["o"]["command"], "x");
    }

    #[test]
    fn env_overrides_move_the_config_files() {
        let h = Path::new("/h");
        let bare = Env::bare(h);
        assert_eq!(
            user_config_path(Client::Claude, &bare),
            Some(PathBuf::from("/h/.claude.json"))
        );
        let e = Env {
            claude_config_dir: Some("/cc".into()),
            codex_home: Some("/cx".into()),
            ..Env::bare(h)
        };
        assert_eq!(
            user_config_path(Client::Claude, &e),
            Some(PathBuf::from("/cc/.claude.json"))
        );
        assert_eq!(
            user_config_path(Client::Codex, &e),
            Some(PathBuf::from("/cx/config.toml"))
        );
        assert_eq!(
            user_config_path(Client::Cursor, &e),
            Some(PathBuf::from("/h/.cursor/mcp.json"))
        );
        let v = Env {
            appdata: Some("/ad".into()),
            xdg_config_home: Some("/xdg".into()),
            ..Env::bare(h)
        };
        let vs = user_config_path(Client::Vscode, &v).unwrap();
        if cfg!(windows) {
            assert!(vs.starts_with("/ad"));
        } else if cfg!(target_os = "macos") {
            assert!(vs.starts_with("/h/Library/Application Support"));
        } else {
            assert!(vs.starts_with("/xdg"));
        }
        assert!(vs.ends_with("Code/User/mcp.json") || vs.ends_with(r"Code\User\mcp.json"));
        // Status reads the moved file; detection sees the moved folder.
        let d = tempfile::tempdir().unwrap();
        let cc = d.path().join("cc");
        std::fs::create_dir_all(&cc).unwrap();
        let env = Env {
            claude_config_dir: Some(cc.clone()),
            ..Env::bare(&d.path().join("home"))
        };
        std::fs::write(
            cc.join(".claude.json"),
            r#"{"mcpServers":{"rigel":{"command":"rigel","args":["mcp"]}}}"#,
        )
        .unwrap();
        let base = d.path().join("home");
        assert!(matches!(
            status_env(Client::Claude, Scope::User, &base, &env),
            Status::Configured { .. }
        ));
        assert!(
            detect_env(&env, None)
                .iter()
                .any(|x| x.client == Client::Claude && x.installed)
        );
    }

    #[test]
    fn antigravity_is_not_connected_automatically() {
        assert!(!Client::Antigravity.auto_connect());
        assert!(Client::Claude.auto_connect() && Client::Codex.auto_connect());
    }

    #[test]
    fn other_entry_is_never_replaced_by_a_write() {
        let d = tempfile::tempdir().unwrap();
        let p = config_file(Client::Cursor, Scope::User, d.path()).unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let text = r#"{"mcpServers":{"rigel":{"command":"node","args":["x.js"]}}}"#;
        std::fs::write(&p, text).unwrap();
        let e =
            install_write(Client::Cursor, Scope::User, d.path(), "rigel", &margs()).unwrap_err();
        assert!(e.contains("will not replace"), "{e}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), text);
    }

    #[cfg(unix)]
    fn fake_claude(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("claude");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    const FAKE_OK: &str = r#"echo "$@" > "$HOME/args.log"
case "$1 $2" in
  "mcp add") printf '{"mcpServers":{"rigel":{"command":"%s","args":["mcp"]}}}' "$7" > "$HOME/.claude.json" ;;
  "mcp remove") echo '{"mcpServers":{}}' > "$HOME/.claude.json" ;;
esac"#;

    #[cfg(unix)]
    #[test]
    fn claude_user_scope_goes_through_the_claude_program() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin = fake_claude(&d.path().join("bin"), FAKE_OK);
        // The detection finds it on a temp PATH.
        let path = std::env::join_paths([d.path().join("bin")]).unwrap();
        assert_eq!(find_binary(Client::Claude, Some(&path)), Some(bin.clone()));
        let out = connect(
            Client::Claude,
            Scope::User,
            &home,
            Some(&bin),
            "/opt/rigel",
            &margs(),
        )
        .unwrap();
        assert_eq!(out.via, Via::Cli);
        assert_eq!(
            std::fs::read_to_string(home.join("args.log"))
                .unwrap()
                .trim(),
            "mcp add --scope user rigel -- /opt/rigel mcp"
        );
        assert!(matches!(
            status(Client::Claude, Scope::User, &home),
            Status::Configured { .. }
        ));
        // Connecting again changes nothing and does not spawn.
        std::fs::remove_file(home.join("args.log")).unwrap();
        let again = connect(
            Client::Claude,
            Scope::User,
            &home,
            Some(&bin),
            "/opt/rigel",
            &margs(),
        )
        .unwrap();
        assert!(again.note.is_some() && !home.join("args.log").exists());
        // Disconnect: dry run does not spawn, write does.
        assert!(matches!(
            disconnect(Client::Claude, Scope::User, &home, Some(&bin), false).unwrap(),
            RemoveOutcome::WouldRemove(_)
        ));
        assert!(!home.join("args.log").exists());
        assert!(matches!(
            disconnect(Client::Claude, Scope::User, &home, Some(&bin), true).unwrap(),
            RemoveOutcome::Removed(_)
        ));
        assert_eq!(
            std::fs::read_to_string(home.join("args.log"))
                .unwrap()
                .trim(),
            "mcp remove --scope user rigel"
        );
        assert_eq!(
            status(Client::Claude, Scope::User, &home),
            Status::NotConfigured
        );
    }

    #[cfg(unix)]
    #[test]
    fn claude_program_failure_timeout_and_other_entries() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bad = fake_claude(&d.path().join("bad"), "echo 'boom: nope' >&2\nexit 3");
        let e = connect(
            Client::Claude,
            Scope::User,
            &home,
            Some(&bad),
            "rigel",
            &margs(),
        )
        .unwrap_err();
        assert!(e.contains("boom: nope") && e.contains("failed"), "{e}");
        assert!(!home.join(".claude.json").exists());
        // A stuck program is stopped.
        let slow = fake_claude(&d.path().join("slow"), "exec sleep 5");
        let t = std::time::Instant::now();
        let e = run_program(
            &slow,
            &["mcp"],
            &Env::bare(&home),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(
            e.contains("did not finish") && t.elapsed() < Duration::from_secs(4),
            "{e}"
        );
        // An entry that is not ours is refused and the program is never run.
        let ok = fake_claude(&d.path().join("ok"), FAKE_OK);
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"rigel":{"command":"node","args":["x"]}}}"#,
        )
        .unwrap();
        let e = connect(
            Client::Claude,
            Scope::User,
            &home,
            Some(&ok),
            "rigel",
            &margs(),
        )
        .unwrap_err();
        assert!(e.contains("will not replace"), "{e}");
        assert!(!home.join("args.log").exists());
        assert!(matches!(
            disconnect(Client::Claude, Scope::User, &home, Some(&ok), true).unwrap(),
            RemoveOutcome::LeftAlone(_)
        ));
        assert!(!home.join("args.log").exists());
    }

    #[test]
    fn without_claude_the_file_is_edited_and_the_note_says_so() {
        let d = tempfile::tempdir().unwrap();
        let out = connect(
            Client::Claude,
            Scope::User,
            d.path(),
            None,
            "rigel",
            &margs(),
        )
        .unwrap();
        assert_eq!(out.via, Via::File);
        assert!(
            out.note
                .unwrap()
                .contains("was not found, so the file was edited directly")
        );
        assert!(matches!(
            status(Client::Claude, Scope::User, d.path()),
            Status::Configured { .. }
        ));
        assert!(matches!(
            disconnect(Client::Claude, Scope::User, d.path(), None, true).unwrap(),
            RemoveOutcome::Removed(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let link = config_file(Client::Cursor, Scope::User, d.path()).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(d.path().join("missing.json"), &link).unwrap();
        let e =
            install_write(Client::Cursor, Scope::User, d.path(), "rigel", &margs()).unwrap_err();
        assert!(e.contains("symlink"), "{e}");
        assert!(matches!(
            status(Client::Cursor, Scope::User, d.path()),
            Status::Unreadable(_)
        ));
        assert!(write_keeping_mode(&link, b"{}").is_err());
        assert!(!d.path().join("missing.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_owned_by_someone_else_is_refused() {
        let p = Path::new("/home/u/.claude.json");
        assert!(check_same_owner(501, 501, p).is_ok());
        let e = check_same_owner(0, 501, p).unwrap_err();
        assert!(
            e.contains("not with sudo") && e.contains(".claude.json"),
            "{e}"
        );
        // The normal case still writes and leaves no temp file behind.
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.json");
        std::fs::write(&f, "{}").unwrap();
        write_keeping_mode(&f, b"{\"a\":1}").unwrap();
        write_keeping_mode(&f, b"{\"a\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\":2}");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn windows_never_matches_the_bare_name() {
        assert_eq!(
            candidate_names("claude", true),
            ["claude.exe", "claude.cmd", "claude.bat"]
        );
        assert_eq!(candidate_names("claude", false), ["claude"]);
        // A bare `claude` next to `claude.cmd` is found as the `.cmd` on Windows.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("claude"), "").unwrap();
        std::fs::write(d.path().join("claude.cmd"), "").unwrap();
        let path = std::env::join_paths([d.path()]).unwrap();
        let found = find_binary(Client::Claude, Some(&path)).unwrap();
        assert_eq!(
            found.file_name().unwrap(),
            if cfg!(windows) {
                "claude.cmd"
            } else {
                "claude"
            }
        );
    }

    #[test]
    fn well_known_folders_are_searched_after_path() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let local = home.join(".local").join("bin");
        std::fs::create_dir_all(&local).unwrap();
        let name = candidate_names("claude", cfg!(windows)).remove(0);
        std::fs::write(local.join(&name), "").unwrap();
        let env = Env::bare(&home);
        // Not on PATH (a GUI app's short PATH), still found.
        let short = std::env::join_paths([d.path().join("empty")]).unwrap();
        assert_eq!(
            find_binary_env(Client::Claude, Some(&short), &env),
            Some(local.join(&name))
        );
        assert_eq!(find_binary(Client::Claude, Some(&short)), None);
        assert!(detect_env(&env, Some(&short))[0].binary.is_some());
        let dirs = extra_bin_dirs(&Env {
            search_system_dirs: true,
            ..env.clone()
        });
        assert!(dirs.contains(&home.join(".claude").join("local")));
        assert!(dirs.contains(&home.join(".local").join("bin")));
        #[cfg(not(windows))]
        assert!(
            dirs.iter()
                .any(|p| p.ends_with("opt/homebrew/bin") || p.ends_with("usr/local/bin"))
        );
        assert!(!extra_bin_dirs(&env).iter().any(|p| p.starts_with("/opt")));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_owned_by_another_user_is_refused_before_any_write() {
        // `/etc/hosts` belongs to root; skip as root (then it is our own file).
        if effective_uid(&std::env::temp_dir()) == Some(0) {
            return;
        }
        let e = check_owner(Path::new("/etc/hosts")).unwrap_err();
        assert!(e.contains("not with sudo"), "{e}");
        // The nearest existing folder decides for a file that does not exist yet.
        assert!(check_owner(Path::new("/etc/rigel-not-there/x.json")).is_err());
        let d = tempfile::tempdir().unwrap();
        assert!(check_owner(&d.path().join("new/dir/a.json")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_stuck_claude_and_its_children_are_stopped_without_waiting() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // The child inherits stderr and outlives a plain kill of the script. Its unique
        // argument finds it afterwards even if, under load, the script is stopped before it
        // could write anything down.
        let marker = format!("30.{}", std::process::id());
        let slow = fake_claude(&d.path().join("slow"), &format!("sleep {marker} &\nwait"));
        let t = std::time::Instant::now();
        let e = run_program(
            &slow,
            &["mcp"],
            &Env::bare(&home),
            Duration::from_millis(1500),
        )
        .unwrap_err();
        assert!(e.contains("did not finish"), "{e}");
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "waited for the reader"
        );
        std::thread::sleep(Duration::from_millis(300));
        let alive = std::process::Command::new("pgrep")
            .args(["-f", &format!("sleep {marker}")])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the grandchild was left running");
    }

    #[test]
    fn unreadable_and_other_entries_return_the_reason_without_writing() {
        let d = tempfile::tempdir().unwrap();
        let f = config_file(Client::Claude, Scope::User, d.path()).unwrap();
        std::fs::write(&f, "{ nope").unwrap();
        let e = connect(
            Client::Claude,
            Scope::User,
            d.path(),
            None,
            "rigel",
            &margs(),
        )
        .unwrap_err();
        assert!(
            e.contains("not valid JSON") && e.contains("Nothing was changed"),
            "{e}"
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{ nope");
        let other = r#"{"mcpServers":{"rigel":{"command":"node","args":["x"]}}}"#;
        std::fs::write(&f, other).unwrap();
        let e = connect(
            Client::Claude,
            Scope::User,
            d.path(),
            None,
            "rigel",
            &margs(),
        )
        .unwrap_err();
        assert!(e.contains("will not replace"), "{e}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), other);
    }

    #[test]
    fn already_connected_says_nothing_changed() {
        let d = tempfile::tempdir().unwrap();
        connect(
            Client::Claude,
            Scope::User,
            d.path(),
            None,
            "rigel",
            &margs(),
        )
        .unwrap();
        let again = connect(
            Client::Claude,
            Scope::User,
            d.path(),
            None,
            "rigel",
            &margs(),
        )
        .unwrap();
        assert!(!again.changed);
        assert!(again.note.unwrap().contains("so nothing was changed"));
    }

    #[test]
    fn command_for_install_resolves_gui_user_scope_and_keeps_project_portable() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let local_bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let bin_name = if cfg!(windows) { "rigel.exe" } else { "rigel" };
        let local_rigel = local_bin.join(bin_name);
        std::fs::write(&local_rigel, "").unwrap();
        let env = Env::bare(&home);

        // GUI clients at user scope resolve ~/.local/bin/rigel even without PATH.
        for client in [Client::Antigravity, Client::Cursor, Client::Vscode] {
            let cmd = command_for_install(client, Scope::User, Some(&local_rigel), None, &env);
            assert_eq!(cmd, local_rigel.to_str().unwrap(), "{client:?}");
            // Even when current_exe is not `rigel`, falls back to discovering ~/.local/bin/rigel.
            let discovered = command_for_install(
                client,
                Scope::User,
                Some(Path::new("/tmp/rigel-deadbeef")),
                None,
                &env,
            );
            assert_eq!(discovered, local_rigel.to_str().unwrap(), "{client:?}");
            // Project scope stays portable.
            let proj = command_for_install(client, Scope::Project, Some(&local_rigel), None, &env);
            assert_eq!(proj, "rigel", "{client:?} project scope");
        }

        // Dev build (`target/debug/rigel`) prefers installed `~/.local/bin/rigel` over itself.
        let dev_dir = d.path().join("target/debug");
        std::fs::create_dir_all(&dev_dir).unwrap();
        let dev_rigel = dev_dir.join(bin_name);
        std::fs::write(&dev_rigel, "dev").unwrap();
        assert_eq!(
            command_for_install(Client::Cursor, Scope::User, Some(&dev_rigel), None, &env),
            local_rigel.to_str().unwrap()
        );

        // Non-GUI clients keep portable "rigel" from command_for_install.
        for client in [
            Client::Claude,
            Client::Gemini,
            Client::Codex,
            Client::Copilot,
        ] {
            assert_eq!(
                command_for_install(client, Scope::User, Some(&local_rigel), None, &env),
                "rigel",
                "{client:?}"
            );
        }
    }
}
