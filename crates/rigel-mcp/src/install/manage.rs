//! Looking at, writing and removing Rigel's entry in AI assistants' config files: which
//! assistants are installed ([`detect`]), whether Rigel is connected ([`status`]), connecting
//! ([`install_write`]) and disconnecting ([`remove`]).
//!
//! Every function takes the folders it works in as arguments (`base` is the project folder for
//! [`Scope::Project`] and the home folder for [`Scope::User`]), so tests use temp folders and
//! never touch the real home. Nothing here starts a process or uses the network. Only the
//! `rigel` entry is ever added or removed; every other server and key is kept, a symlinked file
//! is written through, and a file keeps its permissions.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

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

/// The user's home folder (`HOME`, else `USERPROFILE`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// The config file of `client` at `scope` under `base` (the project folder for project scope,
/// the home folder for user scope). A symlinked file is resolved to its real path. `None` when
/// the client has no file at that scope.
pub fn config_file(client: Client, scope: Scope, base: &Path) -> Option<PathBuf> {
    let rel = client.config_path(scope)?;
    let target = rel.split('/').fold(base.to_path_buf(), |p, s| p.join(s));
    Some(rigel_model::portable::canonicalize(&target).unwrap_or(target))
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
        Client::Antigravity => (&["antigravity"], &[".gemini/antigravity", ".gemini/config"]),
        Client::Generic => (&[], &[]),
    }
}

fn find_on_path(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(path_var) {
        for ext in exts {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Which assistants are installed, judged from files only: a program on `path_var` or a config
/// folder under `home`. One entry per client in [`Client::ALL`] order.
pub fn detect(home: &Path, path_var: Option<&OsStr>) -> Vec<Detected> {
    Client::ALL
        .iter()
        .map(|&client| {
            let (bins, dirs) = markers(client);
            let binary = path_var.and_then(|pv| bins.iter().find_map(|b| find_on_path(b, pv)));
            let marker = dirs.iter().any(|d| {
                d.split('/')
                    .fold(home.to_path_buf(), |p, s| p.join(s))
                    .exists()
            });
            Detected {
                client,
                installed: binary.is_some() || marker,
                binary,
                user_config: config_file(client, Scope::User, home),
            }
        })
        .collect()
}

/// [`detect`] for this machine: the real home folder and `PATH`. Without a home folder only
/// programs on `PATH` are found.
pub fn detect_system() -> Vec<Detected> {
    let home = home_dir().unwrap_or_default();
    detect(&home, std::env::var_os("PATH").as_deref())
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
    let Some(path) = config_file(client, scope, base) else {
        return Status::NotConfigured;
    };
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

/// Write `bytes` to `target` through a temp file in the same folder (atomic rename). An
/// existing file's permissions are kept: the temp file gets them at creation, so the new
/// content is never readable by more users than the old file was.
pub fn write_keeping_mode(target: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = target.with_file_name(format!(
        ".{}.rigel-{}.tmp",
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
    let result = (|| -> std::io::Result<()> {
        let mut f = o.open(&tmp)?;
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
        return Err(format!("cannot write {}: {e}", target.display()));
    }
    Ok(())
}

/// Merge the `rigel` entry (`command` with `args`) into `client`'s config file at `scope` and
/// write it; returns the file written. Refuses what [`merge_at`] refuses (invalid file, an
/// existing Codex table) and leaves the file untouched then.
pub fn install_write(
    client: Client,
    scope: Scope,
    base: &Path,
    command: &str,
    args: &[String],
) -> Result<PathBuf, String> {
    let target = config_file(client, scope, base).ok_or_else(|| {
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

/// Remove the `rigel` entry from `client`'s config file at `scope`, keeping everything else.
/// Only an entry that runs Rigel (`rigel mcp ...`) is removed; one that runs something else is
/// [`RemoveOutcome::LeftAlone`]. Without `write` nothing changes and the result says what
/// would happen. Codex: only the `[mcp_servers.rigel]` table Rigel writes is cut out; any other
/// shape is refused with a message.
pub fn remove(
    client: Client,
    scope: Scope,
    base: &Path,
    write: bool,
) -> Result<RemoveOutcome, String> {
    let Some(path) = config_file(client, scope, base) else {
        return Ok(RemoveOutcome::NotConfigured);
    };
    match status(client, scope, base) {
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
    write_keeping_mode(&path, new.as_bytes())?;
    Ok(RemoveOutcome::Removed(path))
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
}
