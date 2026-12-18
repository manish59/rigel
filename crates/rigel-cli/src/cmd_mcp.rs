//! `rigel mcp`: serve collections to AI agents over MCP.

use std::path::PathBuf;

use anyhow::{Result, bail};
use rigel_mcp::{McpConfig, ToolProfile};

/// Tool subset exposed by `rigel mcp`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
enum CliProfile {
    /// Essential API/E2E tools (~17 tools; lowest context overhead).
    #[default]
    Core,
    /// `core` plus GxP/SOX validation, traceability, protocol run and report tools.
    Validation,
    /// Every registered MCP tool (including connections, fixtures, env/folder edits and history).
    All,
}

impl CliProfile {
    fn to_tool_profile(self) -> ToolProfile {
        match self {
            Self::Core => ToolProfile::Core,
            Self::Validation => ToolProfile::Validation,
            Self::All => ToolProfile::All,
        }
    }

    fn as_str(self) -> &'static str {
        self.to_tool_profile().as_str()
    }
}

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct McpArgs {
    #[command(subcommand)]
    command: Option<McpCommand>,
    /// Collection directories (or project roots: every collection of the project) to expose.
    /// Default: the project found by walking up from the current directory (like git); when
    /// there is none, the server starts without a project and offers `create_project`.
    collections: Vec<PathBuf>,
    /// Serve streamable HTTP on this host:port instead of stdio. Must be a loopback address
    /// (127.0.0.1, ::1, localhost) unless `--allow-remote` is passed.
    #[arg(long, value_name = "ADDR")]
    http: Option<String>,
    /// Allow `--http` to listen on a non-loopback address. The transport is plain HTTP and
    /// the bearer token is the only protection.
    #[arg(long, requires = "http")]
    allow_remote: bool,
    /// Bearer token for `--http` (or env RIGEL_MCP_TOKEN). Generated and
    /// printed to stderr when omitted.
    #[arg(long)]
    token: Option<String>,
    /// Collection directory (or ancestor) trusted to run scripts and request-level
    /// proxy/TLS settings (repeatable). Others run restricted.
    #[arg(long = "trust", value_name = "DIR")]
    trusted: Vec<PathBuf>,
    /// Trust the project this server found (or was given): its scripts, request-level
    /// proxy/TLS settings and protocol runs are allowed (each run_protocol still needs your
    /// approval in the chat). Same as `--trust <project folder>` without an absolute path.
    /// Use it in a per-repository config only; refused for a project at your home folder or a
    /// filesystem root. A project created in the session by `create_project` is trusted only
    /// after the server restarts with this flag.
    #[arg(long)]
    trust_project: bool,
    /// Let the agent send data-changing requests (non-GET/HEAD/OPTIONS, database writes,
    /// message publishes) without asking you each time. Without this flag every such action
    /// asks you in the chat (MCP elicitation) and is refused when the client cannot ask.
    /// In a production environment every such action still asks you. Set it yourself in the
    /// MCP config; never on by default.
    #[arg(long)]
    allow_agent_writes: bool,
    /// MCP tool profile to expose: `core` (default, essential API/E2E tools), `validation`
    /// (`core` + GxP/SOX validation, authoring and fixture tools), or `all` (every registered
    /// tool). Falls back to `RIGEL_MCP_PROFILE` when omitted, else `core`.
    #[arg(long, value_enum)]
    profile: Option<CliProfile>,
}

fn resolve_profile(cli: Option<CliProfile>, env_val: Option<&str>) -> Result<ToolProfile> {
    if let Some(p) = cli {
        return Ok(p.to_tool_profile());
    }
    if let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return ToolProfile::parse(raw).ok_or_else(|| {
            anyhow::anyhow!("unknown RIGEL_MCP_PROFILE {raw:?}: use core, validation or all")
        });
    }
    Ok(ToolProfile::Core)
}

#[derive(clap::Subcommand)]
enum McpCommand {
    /// Print (default) or write the config that registers Rigel with an MCP client.
    Install(InstallArgs),
    /// Show which AI assistants are installed and whether Rigel is connected to each.
    Status(StatusArgs),
    /// Remove Rigel from an AI assistant's config (only the `rigel` entry; the rest is kept).
    Uninstall(UninstallArgs),
}

#[derive(clap::Args)]
pub struct StatusArgs {
    /// One assistant (claude, vscode, gemini, cursor, codex, copilot, antigravity); default:
    /// all of them.
    #[arg(long, value_name = "CLIENT")]
    client: Option<String>,
    /// Folder whose project-level config files are checked (default: the current directory).
    #[arg(long, value_name = "DIR", default_value = ".")]
    project: PathBuf,
    /// One line per installed assistant for scripts: `name<TAB>label<TAB>state`, where state is
    /// connected, not-connected, other or unreadable (user-level config).
    #[arg(long)]
    porcelain: bool,
    /// Home folder (tests only).
    #[arg(skip)]
    home: Option<PathBuf>,
    /// PATH to search for programs (tests only; used when `home` is set).
    #[arg(skip)]
    path: Option<std::ffi::OsString>,
}

#[derive(clap::Args)]
pub struct UninstallArgs {
    /// Assistant to disconnect, or `all`.
    #[arg(long, value_name = "CLIENT|all")]
    client: String,
    /// Folder for project-level files (default: the current directory).
    #[arg(long, value_name = "DIR", default_value = ".")]
    project: PathBuf,
    /// `project` or `user`. Default: user for `all`, else the assistant's usual place.
    #[arg(long, value_name = "SCOPE")]
    scope: Option<String>,
    /// Actually edit the files (without it, only shows what would be removed). Removes any
    /// entry named `rigel` that runs `rigel mcp ...`, including one a person added by hand
    /// or with `--trust` / `--allow-agent-writes`; an entry that runs something else is kept.
    #[arg(long)]
    write: bool,
    /// Home folder (tests only).
    #[arg(skip)]
    home: Option<PathBuf>,
    /// PATH to search for programs (tests only; used when `home` is set).
    #[arg(skip)]
    path: Option<std::ffi::OsString>,
}

#[derive(clap::Args)]
pub struct InstallArgs {
    /// Client to configure: claude (.mcp.json), vscode (.vscode/mcp.json), gemini
    /// (.gemini/settings.json), cursor (.cursor/mcp.json), codex (~/.codex/config.toml),
    /// copilot (~/.copilot/mcp-config.json), antigravity (~/.gemini/config/mcp_config.json)
    /// or generic (prints the plain command for any other client). `all`: every assistant
    /// found on this machine (use with `--scope user`, the default for `all`).
    #[arg(long, value_name = "CLIENT")]
    client: String,
    /// Where project-scoped config files go (default: the current directory). The folder
    /// does not need to be a Rigel project yet.
    #[arg(long, value_name = "DIR", default_value = ".")]
    project: PathBuf,
    /// `project` (a file in the project folder) or `user` (a file in your home folder that
    /// applies to every project). Default: the client's usual place (user for codex, copilot
    /// and antigravity, project for the others).
    #[arg(long, value_name = "SCOPE")]
    scope: Option<String>,
    /// Home folder for user-scoped files (tests only).
    #[arg(skip)]
    home: Option<PathBuf>,
    /// PATH to search for programs (tests only; used when `home` is set).
    #[arg(skip)]
    path: Option<std::ffi::OsString>,
    /// Print the snippet (the default; nothing is written).
    #[arg(long, conflicts_with = "write")]
    print: bool,
    /// Write the config file into the project, merging with what is there.
    #[arg(long)]
    write: bool,
    /// Also pass `--trust-project`: the project's scripts and protocol runs are allowed
    /// (each run_protocol still needs your approval in the chat). Only for project-scope
    /// configs (`--scope project`): a user-level file would trust every project you open,
    /// including cloned ones you have not read. Off by default.
    #[arg(long)]
    trust: bool,
    /// Also pass `--allow-agent-writes`: the agent may send data-changing requests without
    /// asking you each time (production environments still ask). Off by default.
    #[arg(long)]
    allow_agent_writes: bool,
    /// Also pass `--profile <core|validation|all>` to `rigel mcp` (when omitted, `rigel mcp`
    /// defaults to `core`).
    #[arg(long, value_enum)]
    profile: Option<CliProfile>,
}

/// The home folder, canonical, when it can be found.
fn canonical_home() -> Option<PathBuf> {
    home_dir().and_then(|h| rigel_model::portable::canonicalize(&h).ok())
}

/// A folder that must never be a project root for trust or discovery: the home folder or a
/// filesystem root.
fn is_home_or_root(p: &std::path::Path, home: Option<&std::path::Path>) -> bool {
    p.parent().is_none() || home == Some(p)
}

/// Walk up from `start` for a project (like git): at most the same number of levels as
/// `find_project`, never above a git root, and never into the home folder or above.
fn discover_project(start: &std::path::Path, home: Option<&std::path::Path>) -> Option<PathBuf> {
    let mut dir = start;
    for _ in 0..rigel_model::project::MAX_LEVELS {
        if is_home_or_root(dir, home) {
            return None;
        }
        if dir.join(rigel_model::project::PROJECT_FILE).is_file() {
            return Some(dir.to_path_buf());
        }
        if dir.join(".git").exists() {
            return None;
        }
        dir = dir.parent()?;
    }
    None
}

/// True when `rigel` resolves on `PATH`.
fn rigel_on_path() -> bool {
    let name = if cfg!(windows) { "rigel.exe" } else { "rigel" };
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

use rigel_mcp::install::home_dir;

fn parse_scope(s: Option<&str>) -> Result<Option<rigel_mcp::install::Scope>> {
    use rigel_mcp::install::Scope;
    Ok(match s.map(str::trim) {
        None | Some("") => None,
        Some("project") => Some(Scope::Project),
        Some("user") => Some(Scope::User),
        Some(o) => bail!("unknown scope {o:?}: use project or user"),
    })
}

/// The folder a scope's files live under: the project folder or the home folder.
fn scope_base(
    scope: rigel_mcp::install::Scope,
    project: &std::path::Path,
    home: Option<&PathBuf>,
) -> Result<PathBuf> {
    use rigel_mcp::install::Scope;
    match scope {
        Scope::Project => rigel_model::portable::canonicalize(project)
            .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", project.display())),
        Scope::User => home
            .cloned()
            .or_else(home_dir)
            .ok_or_else(|| anyhow::anyhow!("cannot find your home folder (HOME is not set)")),
    }
}

fn parse_client(name: &str) -> Result<rigel_mcp::install::Client> {
    use rigel_mcp::install::Client;
    Client::parse(name).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown client {:?}: use {}",
            name,
            Client::NAMES.replace(", generic", " or generic")
        )
    })
}

/// The PATH to search: the real one, or the injected one when tests inject a home folder.
fn search_path(
    home: Option<&PathBuf>,
    injected: &Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if home.is_some() {
        injected.clone()
    } else {
        std::env::var_os("PATH")
    }
}

/// The program Claude Code is told to start: an installed `rigel` (or this running binary)
/// by absolute path, so the entry works even when the folder is not on Claude's `PATH`.
fn claude_command(path_var: Option<&std::ffi::OsStr>, env: &rigel_mcp::install::Env) -> String {
    rigel_mcp::install::resolve_rigel_command(
        std::env::current_exe().ok().as_deref(),
        path_var,
        env,
    )
}

/// Connect one detected assistant: through the `claude` program for Claude Code's user-level
/// file, otherwise by editing its config file.
fn connect_one(
    d: &rigel_mcp::install::Detected,
    scope: rigel_mcp::install::Scope,
    base: &std::path::Path,
    env: &rigel_mcp::install::Env,
    path_var: Option<&std::ffi::OsStr>,
    args: &[String],
) -> std::result::Result<(rigel_mcp::install::ConnectOutcome, String), String> {
    use rigel_mcp::install::{Client, Scope, command_for_install};
    let cli = (d.client == Client::Claude && scope == Scope::User)
        .then(|| d.binary.clone())
        .flatten();
    let cmd = if cli.is_some() {
        claude_command(path_var, env)
    } else {
        command_for_install(
            d.client,
            scope,
            std::env::current_exe().ok().as_deref(),
            path_var,
            env,
        )
    };
    let out =
        rigel_mcp::install::connect_env(d.client, scope, base, env, cli.as_deref(), &cmd, args)?;
    Ok((out, cmd))
}

/// `install --client all`: connect every assistant found on this machine.
fn install_all(a: &InstallArgs) -> Result<bool> {
    use rigel_mcp::install::{Env, Scope, Status, detect_env, status_env};
    let scope = parse_scope(a.scope.as_deref())?.unwrap_or(Scope::User);
    if a.trust && scope == Scope::User {
        bail!(
            "--trust is refused for a user-level config: it would trust every project you open, \
             including repositories you cloned and have not read. Use `--scope project --trust` \
             with one client, or leave --trust out"
        );
    }
    let mut args = vec!["mcp".to_owned()];
    if let Some(p) = a.profile {
        args.push("--profile".into());
        args.push(p.as_str().into());
    }
    if a.trust {
        args.push("--trust-project".into());
    }
    if a.allow_agent_writes {
        args.push("--allow-agent-writes".into());
    }
    let home = scope_base(Scope::User, &a.project, a.home.as_ref())?;
    let base = scope_base(scope, &a.project, a.home.as_ref())?;
    let path_var = search_path(a.home.as_ref(), &a.path);
    let env = Env::for_base(&home);
    let found: Vec<_> = detect_env(&env, path_var.as_deref())
        .into_iter()
        .filter(|d| d.installed)
        .collect();
    if found.is_empty() {
        println!("No supported AI assistant found on this machine. Nothing to connect.");
        return Ok(true);
    }
    let mut ok = true;
    let mut wrote = false;
    let mut wrote_bare_rigel = false;
    for d in found {
        let c = d.client;
        let label = c.label();
        if !c.auto_connect() {
            println!(
                "{label}: not connected automatically (its config location is not certain); \
                 use `rigel mcp install --client {}` to do it explicitly",
                c.name()
            );
            continue;
        }
        if c.config_path(scope).is_none() {
            println!("{label}: has no config file at that scope; skipped");
            continue;
        }
        match status_env(c, scope, &base, &env) {
            Status::Configured { .. } => println!("{label}: already connected"),
            Status::ConfiguredOther { .. } => {
                println!("{label}: has a `rigel` entry that runs something else; left alone");
            }
            Status::Unreadable(why) => {
                ok = false;
                eprintln!("{label}: {why}. Nothing was changed.");
            }
            Status::NotConfigured if !a.write => println!("{label}: would be connected"),
            Status::NotConfigured => {
                match connect_one(&d, scope, &base, &env, path_var.as_deref(), &args) {
                    Ok((o, cmd)) => {
                        wrote = true;
                        if cmd == "rigel" {
                            wrote_bare_rigel = true;
                        }
                        if o.changed {
                            println!("{label}: connected ({})", o.path.display());
                        } else {
                            println!("{label}: already connected ({})", o.path.display());
                        }
                        if let Some(n) = o.note {
                            eprintln!("note: {n}");
                        }
                    }
                    Err(e) => {
                        ok = false;
                        eprintln!("{label}: {e}");
                    }
                }
            }
        }
    }
    if !a.write {
        println!("Run again with --write to connect them.");
    } else if wrote {
        println!("Restart the assistant (or reload its MCP servers) to pick Rigel up.");
        if wrote_bare_rigel && !rigel_on_path() {
            eprintln!(
                "note: `rigel` is not on your PATH, so the assistants cannot start it yet. \
                 Install it with the one-line installer, or add its folder to PATH."
            );
        }
    }
    Ok(ok)
}

fn state_cell(s: &rigel_mcp::install::Status) -> String {
    use rigel_mcp::install::Status;
    match s {
        Status::NotConfigured => "not connected".into(),
        Status::Configured { .. } => "connected".into(),
        Status::ConfiguredOther { command, .. } => format!("other ({command})"),
        Status::Unreadable(_) => "unreadable".into(),
    }
}

fn mcp_status(a: StatusArgs) -> Result<bool> {
    use rigel_mcp::install::{Client, Env, Scope, Status, detect_env, status_env};
    let home = scope_base(Scope::User, &a.project, a.home.as_ref())?;
    let path_var = search_path(a.home.as_ref(), &a.path);
    let env = Env::for_base(&home);
    let only = match a.client.as_deref() {
        None | Some("all") => None,
        Some(c) => Some(parse_client(c)?),
    };
    if only == Some(Client::Generic) {
        bail!("generic has no config file to check");
    }
    let project = rigel_model::portable::canonicalize(&a.project).ok();
    let detected: Vec<_> = detect_env(&env, path_var.as_deref())
        .into_iter()
        .filter(|d| only.is_none_or(|c| d.client == c))
        .collect();
    if a.porcelain {
        for d in detected
            .iter()
            .filter(|d| d.installed && d.client.auto_connect())
        {
            let state = match status_env(d.client, Scope::User, &home, &env) {
                Status::NotConfigured => "not-connected",
                Status::Configured { .. } => "connected",
                Status::ConfiguredOther { .. } => "other",
                Status::Unreadable(_) => "unreadable",
            };
            println!("{}\t{}\t{state}", d.client.name(), d.client.label());
        }
        return Ok(true);
    }
    let rows: Vec<[String; 4]> = detected
        .iter()
        .map(|d| {
            let user = if d.client.config_path(Scope::User).is_some() {
                state_cell(&status_env(d.client, Scope::User, &home, &env))
            } else {
                "-".into()
            };
            let proj = match (&project, d.client.config_path(Scope::Project)) {
                (Some(p), Some(_)) => state_cell(&status_env(d.client, Scope::Project, p, &env)),
                _ => "-".into(),
            };
            [
                d.client.label().to_owned(),
                if d.installed { "yes" } else { "no" }.to_owned(),
                user,
                proj,
            ]
        })
        .collect();
    let head = ["Assistant", "Found", "User config", "This project"];
    let w: Vec<usize> = (0..3)
        .map(|i| {
            rows.iter()
                .map(|r| r[i].len())
                .chain([head[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |c: [&str; 4]| {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {}",
            c[0],
            c[1],
            c[2],
            c[3],
            w0 = w[0],
            w1 = w[1],
            w2 = w[2]
        );
    };
    line(head);
    for r in &rows {
        line([&r[0], &r[1], &r[2], &r[3]]);
    }
    for d in &detected {
        if let Status::Unreadable(why) = status_env(d.client, Scope::User, &home, &env) {
            eprintln!("{}: {why}", d.client.label());
        }
    }
    if rows
        .iter()
        .any(|r| r[1] == "yes" && r[2] == "not connected")
    {
        println!("Connect them with: rigel mcp install --client all --scope user --write");
    }
    Ok(true)
}

fn uninstall(a: UninstallArgs) -> Result<bool> {
    use rigel_mcp::install::{Client, Env, RemoveOutcome, Scope, disconnect_env, find_binary_env};
    let all = a.client.trim().eq_ignore_ascii_case("all");
    let clients: Vec<Client> = if all {
        Client::ALL.to_vec()
    } else {
        let c = parse_client(&a.client)?;
        if c == Client::Generic {
            bail!(
                "generic has no config file to edit; remove the server from that client yourself"
            );
        }
        vec![c]
    };
    let explicit = parse_scope(a.scope.as_deref())?;
    let mut ok = true;
    for c in clients {
        let scope = explicit.unwrap_or(if all { Scope::User } else { c.default_scope() });
        if c.config_path(scope).is_none() {
            if !all {
                bail!("{} has no config file at that scope", c.label());
            }
            continue;
        }
        let base = scope_base(scope, &a.project, a.home.as_ref())?;
        let label = c.label();
        let env = Env::for_base(&base);
        let cli = (c == Client::Claude && scope == Scope::User)
            .then(|| find_binary_env(c, search_path(a.home.as_ref(), &a.path).as_deref(), &env))
            .flatten();
        match disconnect_env(c, scope, &base, &env, cli.as_deref(), a.write) {
            Ok(RemoveOutcome::NotConfigured) => {
                if !all {
                    println!("{label}: Rigel is not connected; nothing to remove");
                }
            }
            Ok(RemoveOutcome::LeftAlone(p)) => println!(
                "{label}: the `rigel` entry in {} runs something else; left alone",
                p.display()
            ),
            Ok(RemoveOutcome::Removed(p)) => println!("{label}: removed ({})", p.display()),
            Ok(RemoveOutcome::WouldRemove(p)) => {
                println!("{label}: would remove the entry from {}", p.display());
            }
            Err(e) => {
                ok = false;
                eprintln!("{label}: {e}");
            }
        }
    }
    if !a.write {
        println!("Run again with --write to remove it.");
    }
    Ok(ok)
}

fn install(a: InstallArgs) -> Result<bool> {
    use rigel_mcp::install::{Client, Format, Scope};
    if a.client.trim().eq_ignore_ascii_case("all") {
        return install_all(&a);
    }
    let client = Client::parse(&a.client).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown client {:?}: use {}",
            a.client,
            Client::NAMES.replace(", generic", " or generic")
        )
    })?;
    let scope = match a.scope.as_deref().map(str::trim) {
        None | Some("") => client.default_scope(),
        Some("project") => Scope::Project,
        Some("user") => Scope::User,
        Some(o) => bail!("unknown scope {o:?}: use project or user"),
    };
    // Project-scope entries stay portable (`rigel mcp`); user-scope entries for GUI clients
    // resolve `rigel` to an absolute path so macOS/desktop apps without `~/.local/bin` on PATH
    // can launch it reliably.
    let mut args = vec!["mcp".to_owned()];
    if let Some(p) = a.profile {
        args.push("--profile".into());
        args.push(p.as_str().into());
    }
    if a.trust {
        args.push("--trust-project".into());
    }
    if a.allow_agent_writes {
        args.push("--allow-agent-writes".into());
    }
    if a.trust && scope == Scope::User && client != Client::Generic {
        bail!(
            "--trust is refused for a user-level config: it would trust every project you open, \
             including repositories you cloned and have not read. Use `--scope project --trust` \
             (a per-repository file the client asks you to approve), or leave --trust out"
        );
    }
    if client == Client::Generic {
        if a.write {
            bail!(
                "--write needs a known client ({}). For any other client, add this server \
                 yourself:\n{}",
                Client::NAMES.replace(", generic", ""),
                rigel_mcp::install::snippet_text(client, "rigel", &args)
            );
        }
        println!(
            "{}",
            rigel_mcp::install::snippet_text(client, "rigel", &args)
        );
        return Ok(true);
    }
    if client.config_path(scope).is_none() {
        bail!(
            "{} has no {} config file; use --scope {}",
            a.client,
            if scope == Scope::User {
                "user-level"
            } else {
                "project"
            },
            if scope == Scope::User {
                "project"
            } else {
                "user"
            }
        );
    }
    let base = match scope {
        Scope::Project => rigel_model::portable::canonicalize(&a.project)
            .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", a.project.display()))?,
        Scope::User => a
            .home
            .clone()
            .or_else(home_dir)
            .ok_or_else(|| anyhow::anyhow!("cannot find your home folder (HOME is not set)"))?,
    };
    let env = rigel_mcp::install::Env::for_base(&base);
    let path_var = search_path(a.home.as_ref(), &a.path);
    let default_cmd = rigel_mcp::install::command_for_install(
        client,
        scope,
        std::env::current_exe().ok().as_deref(),
        path_var.as_deref(),
        &env,
    );
    // A symlinked config file (dotfiles managers) is written through to its real file.
    let target = rigel_mcp::install::config_file(client, scope, &base)
        .ok_or_else(|| anyhow::anyhow!("no config file for {}", a.client))?;
    let everywhere = scope == Scope::User;
    if !a.write {
        println!(
            "# {} (run again with --write to {} it)",
            target.display(),
            if client.format() == Format::Toml {
                "append"
            } else {
                "merge"
            }
        );
        println!(
            "{}",
            rigel_mcp::install::snippet_text(client, &default_cmd, &args)
        );
        if everywhere {
            println!("# This is your user-level config: it applies to every project.");
        }
        return Ok(true);
    }
    let claude_bin = if client == Client::Claude && scope == Scope::User {
        rigel_mcp::install::find_binary_env(client, path_var.as_deref(), &env)
    } else {
        None
    };
    let command = if claude_bin.is_some() {
        claude_command(path_var.as_deref(), &env)
    } else {
        default_cmd
    };
    let out =
        rigel_mcp::install::connect(client, scope, &base, claude_bin.as_deref(), &command, &args)
            .map_err(|e| anyhow::anyhow!(e))?;
    if !out.changed {
        println!(
            "Rigel was already connected; nothing was changed ({})",
            out.path.display()
        );
        if everywhere {
            println!("This is your user-level config: it applies to every project.");
        }
        return Ok(true);
    }
    match out.via {
        rigel_mcp::install::Via::Cli => {
            println!(
                "connected through `claude mcp add` ({})",
                out.path.display()
            );
        }
        rigel_mcp::install::Via::File => println!("wrote {}", out.path.display()),
    }
    if let Some(n) = &out.note {
        eprintln!("note: {n}");
    }
    if everywhere {
        println!("This is your user-level config: it applies to every project, not only this one.");
    }
    if command == "rigel" && !rigel_on_path() {
        eprintln!(
            "note: `rigel` is not on your PATH, so the client cannot start it yet. Install it \
             with the one-line installer, or add its folder to PATH."
        );
    }
    Ok(true)
}

pub async fn run(args: McpArgs) -> Result<bool> {
    match args.command {
        Some(McpCommand::Install(a)) => return install(a),
        Some(McpCommand::Status(a)) => return mcp_status(a),
        Some(McpCommand::Uninstall(a)) => return uninstall(a),
        None => {}
    }
    let mut cols = Vec::new();
    let mut create_root = None;
    let mut create_in_home = false;
    let mut trust_roots = Vec::new();
    let cwd = std::env::current_dir()?;
    let cwd = rigel_model::portable::canonicalize(&cwd).unwrap_or(cwd);
    let home = canonical_home();
    let mut empty_project = None;
    let given: Vec<PathBuf> = if args.collections.is_empty() {
        // No path: the collection here, else the project found by walking up (like git).
        if cwd.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            vec![cwd.clone()]
        } else if let Some(p) = discover_project(&cwd, home.as_deref()) {
            vec![p]
        } else {
            // Never create a project at the home folder or a filesystem root. Started in the
            // home folder, create_project may make one in a named folder below it, after the
            // user confirms in the client (ADR 0048).
            if !is_home_or_root(&cwd, home.as_deref()) {
                create_root = Some(cwd.clone());
            } else if home.as_deref() == Some(cwd.as_path()) && cwd.parent().is_some() {
                create_root = Some(cwd.clone());
                create_in_home = true;
            }
            Vec::new()
        }
    } else {
        args.collections.clone()
    };
    for c in &given {
        let p = rigel_model::portable::canonicalize(c)?;
        if p.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            trust_roots.push(p.clone());
            cols.push(p);
            continue;
        }
        // A project root serves every collection of the project.
        if p.join(rigel_model::project::PROJECT_FILE).is_file() {
            let found = rigel_model::project::find_collections(&p);
            trust_roots.push(p.clone());
            if found.is_empty() {
                eprintln!(
                    "rigel mcp: the project {} has no collection yet; tools that need one will \
                     say so. Create one with `rigel new {}` and restart.",
                    p.display(),
                    p.join(rigel_model::project::COLLECTIONS_DIR)
                        .join("my-api")
                        .display()
                );
                empty_project = Some(p);
                continue;
            }
            cols.extend(found);
            continue;
        }
        bail!(
            "{} is not a collection or project (no rigel.toml or rigel-project.toml)",
            p.display()
        );
    }
    if args.trust_project
        && let Some(bad) = trust_roots
            .iter()
            .find(|r| is_home_or_root(r, home.as_deref()))
    {
        bail!(
            "refusing --trust-project: {} is your home folder or a filesystem root, so trusting \
             it would trust every project below it. Start the server inside the project folder",
            bad.display()
        );
    }
    if cols.is_empty() && empty_project.is_none() {
        eprintln!(
            "rigel mcp: no Rigel project found from {}; starting without one. The agent can call \
             create_project.",
            cwd.display()
        );
    }
    // Check the address before doing anything else, so a refused bind fails fast.
    let bind = match &args.http {
        Some(a) => Some(rigel_mcp::resolve_bind(a, args.allow_remote).await?),
        None => None,
    };
    let mut cfg = McpConfig::with_defaults(cols);
    cfg.trusted_roots = args.trusted.clone();
    if args.trust_project {
        cfg.trusted_roots.extend(trust_roots);
    }
    cfg.allow_agent_writes = args.allow_agent_writes;
    cfg.profile = resolve_profile(
        args.profile,
        std::env::var("RIGEL_MCP_PROFILE").ok().as_deref(),
    )?;
    cfg.create_root = create_root;
    cfg.create_in_home = create_in_home;
    if cfg.collections.is_empty() {
        cfg.project_root = empty_project;
    }
    match bind {
        None => rigel_mcp::serve_stdio(cfg).await?,
        Some(addr) => {
            if args.token.is_some() {
                eprintln!(
                    "note: a --token on the command line is visible to other local users (ps); \
                     prefer RIGEL_MCP_TOKEN"
                );
            }
            let token = args
                .token
                .or_else(|| std::env::var("RIGEL_MCP_TOKEN").ok())
                .unwrap_or_else(|| {
                    let t = format!(
                        "{}{}",
                        uuid::Uuid::new_v4().simple(),
                        uuid::Uuid::new_v4().simple()
                    );
                    eprintln!("generated bearer token: {t}");
                    t
                });
            if args.allow_remote && !addr.ip().to_canonical().is_loopback() {
                eprintln!(
                    "warning: --allow-remote: listening on {addr} over plain HTTP. Traffic is \
                     not encrypted and the bearer token is the only protection; anyone who can \
                     reach this port and has the token can run requests with your secrets."
                );
            }
            rigel_mcp::serve_http(cfg, addr, token).await?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_command_keeps_the_path_spelling_of_this_program() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("cellar");
        let bin = d.path().join("bin");
        let other = d.path().join("other");
        for p in [&real, &bin, &other] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(real.join("rigel"), "").unwrap();
        std::fs::write(other.join("rigel"), "different").unwrap();
        std::os::unix::fs::symlink(real.join("rigel"), bin.join("rigel")).unwrap();
        let pv = std::env::join_paths([&other, &bin]).unwrap();
        let exe = real.join("rigel");
        let env = rigel_mcp::install::Env::bare(std::path::Path::new(""));
        // The first `rigel` on PATH that is this file (not the unrelated one before it).
        assert_eq!(
            rigel_mcp::install::resolve_rigel_command(Some(&exe), Some(&pv), &env),
            bin.join("rigel").to_str().unwrap()
        );
        // Not on PATH: the running program's own path.
        assert_eq!(
            rigel_mcp::install::resolve_rigel_command(Some(&exe), None, &env),
            exe.to_str().unwrap()
        );
        assert_eq!(
            rigel_mcp::install::resolve_rigel_command(None, None, &env),
            "rigel"
        );
    }

    fn args(dir: &std::path::Path, client: &str) -> InstallArgs {
        InstallArgs {
            client: client.into(),
            project: dir.to_owned(),
            scope: None,
            home: Some(dir.join("home")),
            path: None,
            print: false,
            write: true,
            trust: false,
            allow_agent_writes: false,
            profile: None,
        }
    }

    fn read_json(p: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn install_writes_merges_and_refuses_bad_json() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
        // Fresh file.
        install(args(d.path(), "vscode")).unwrap();
        let v = read_json(&d.path().join(".vscode/mcp.json"));
        assert_eq!(v["servers"]["rigel"]["type"], "stdio");
        assert_eq!(v["servers"]["rigel"]["args"][0], "mcp");
        // Existing servers survive.
        let g = d.path().join(".gemini/settings.json");
        std::fs::create_dir_all(g.parent().unwrap()).unwrap();
        std::fs::write(&g, r#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        install(args(d.path(), "gemini")).unwrap();
        let v = read_json(&g);
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert!(v["mcpServers"]["rigel"]["command"].is_string());
        // Invalid JSON is refused and left alone.
        let c = d.path().join(".mcp.json");
        std::fs::write(&c, "{oops").unwrap();
        assert!(install(args(d.path(), "claude")).is_err());
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "{oops");
        // Printing writes nothing; an unknown client and a non-project are errors.
        let mut p = args(d.path(), "claude");
        p.write = false;
        assert!(install(p).is_ok());
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "{oops");
        assert!(install(args(d.path(), "nope")).is_err());
        // A folder without a project works too, and the entry holds no absolute path.
        let empty = tempfile::tempdir().unwrap();
        install(args(empty.path(), "claude")).unwrap();
        let v = read_json(&empty.path().join(".mcp.json"));
        assert_eq!(v["mcpServers"]["rigel"]["command"], "rigel");
        assert_eq!(v["mcpServers"]["rigel"]["args"], serde_json::json!(["mcp"]));
    }

    #[test]
    fn all_connects_detected_assistants_status_and_uninstall() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(home.join(".codex/config.toml"), "model = \"m\"\n").unwrap();
        // Dry run first: nothing written.
        let mut dry = args(d.path(), "all");
        dry.write = false;
        assert!(install(dry).unwrap());
        assert!(!home.join(".cursor/mcp.json").exists());
        // Write: only detected assistants, only in the fake home.
        assert!(install(args(d.path(), "all")).unwrap());
        let v = read_json(&home.join(".cursor/mcp.json"));
        assert_eq!(v["mcpServers"]["rigel"]["args"], serde_json::json!(["mcp"]));
        assert!(
            std::fs::read_to_string(home.join(".codex/config.toml"))
                .unwrap()
                .contains("[mcp_servers.rigel]")
        );
        assert!(!home.join(".copilot").exists());
        assert!(!home.join(".claude.json").exists());
        // Running again is a no-op, not an error (Codex would otherwise refuse).
        assert!(install(args(d.path(), "all")).unwrap());
        // --trust is refused for user scope.
        let mut t = args(d.path(), "all");
        t.trust = true;
        assert!(install(t).is_err());
        // Status and porcelain.
        let st = |porcelain| StatusArgs {
            client: None,
            project: d.path().to_owned(),
            porcelain,
            home: Some(home.clone()),
            path: None,
        };
        assert!(mcp_status(st(false)).unwrap());
        assert!(mcp_status(st(true)).unwrap());
        // Uninstall: dry run keeps files, write removes only the rigel entry.
        let un = |write| UninstallArgs {
            client: "all".into(),
            project: d.path().to_owned(),
            scope: None,
            write,
            home: Some(home.clone()),
            path: None,
        };
        assert!(uninstall(un(false)).unwrap());
        assert!(read_json(&home.join(".cursor/mcp.json"))["mcpServers"]["rigel"].is_object());
        assert!(uninstall(un(true)).unwrap());
        assert!(read_json(&home.join(".cursor/mcp.json"))["mcpServers"]["rigel"].is_null());
        assert_eq!(
            std::fs::read_to_string(home.join(".codex/config.toml")).unwrap(),
            "model = \"m\"\n"
        );
    }

    #[test]
    fn all_skips_antigravity_and_single_install_keeps_another_rigel_entry() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        assert!(install(args(d.path(), "all")).unwrap());
        assert!(home.join(".cursor/mcp.json").is_file());
        assert!(!home.join(".gemini/config/mcp_config.json").exists());
        // An explicit request still works for Antigravity.
        install(args(d.path(), "antigravity")).unwrap();
        assert!(home.join(".gemini/config/mcp_config.json").is_file());
        // A `rigel` entry that runs something else is never overwritten.
        let c = home.join(".copilot/mcp-config.json");
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        let text = r#"{"mcpServers":{"rigel":{"command":"node","args":["x"]}}}"#;
        std::fs::write(&c, text).unwrap();
        let e = install(args(d.path(), "copilot")).unwrap_err().to_string();
        assert!(e.contains("will not replace"), "{e}");
        assert_eq!(std::fs::read_to_string(&c).unwrap(), text);
    }

    #[cfg(unix)]
    #[test]
    fn all_and_uninstall_use_the_claude_program_when_it_is_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("claude");
        std::fs::write(
            &script,
            "#!/bin/sh\necho \"$@\" >> \"$HOME/args.log\"\ncase \"$2\" in\n  add) printf '{\"mcpServers\":{\"rigel\":{\"command\":\"rigel\",\"args\":[\"mcp\"]}}}' > \"$HOME/.claude.json\" ;;\n  remove) echo '{\"mcpServers\":{}}' > \"$HOME/.claude.json\" ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut a = args(d.path(), "all");
        a.path = Some(bin.clone().into_os_string());
        assert!(install(a).unwrap());
        let log = std::fs::read_to_string(home.join("args.log")).unwrap();
        assert!(log.starts_with("mcp add --scope user rigel -- "), "{log}");
        assert!(read_json(&home.join(".claude.json"))["mcpServers"]["rigel"].is_object());
        let un = UninstallArgs {
            client: "claude".into(),
            project: d.path().to_owned(),
            scope: Some("user".into()),
            write: true,
            home: Some(home.clone()),
            path: Some(bin.into_os_string()),
        };
        assert!(uninstall(un).unwrap());
        let log = std::fs::read_to_string(home.join("args.log")).unwrap();
        assert!(log.contains("mcp remove --scope user rigel"), "{log}");
        assert!(read_json(&home.join(".claude.json"))["mcpServers"]["rigel"].is_null());
    }

    #[test]
    fn user_level_clients_write_into_home_and_merge() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        // Copilot and Antigravity: JSON in the home folder, other servers kept.
        let cp = home.join(".copilot/mcp-config.json");
        std::fs::create_dir_all(cp.parent().unwrap()).unwrap();
        std::fs::write(
            &cp,
            r#"{"mcpServers":{"other":{"type":"local","command":"x","args":[],"tools":["*"]}}}"#,
        )
        .unwrap();
        install(args(d.path(), "copilot")).unwrap();
        let v = read_json(&cp);
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["rigel"]["type"], "local");
        assert_eq!(v["mcpServers"]["rigel"]["tools"][0], "*");
        install(args(d.path(), "antigravity")).unwrap();
        let v = read_json(&home.join(".gemini/config/mcp_config.json"));
        assert_eq!(v["mcpServers"]["rigel"]["args"][0], "mcp");
        // Cursor is project-scoped by default, user-scoped on request.
        install(args(d.path(), "cursor")).unwrap();
        assert!(d.path().join(".cursor/mcp.json").is_file());
        let mut u = args(d.path(), "cursor");
        u.scope = Some("user".into());
        install(u).unwrap();
        assert!(home.join(".cursor/mcp.json").is_file());
        // Nothing user-level is written into the project, nor the reverse.
        assert!(!d.path().join(".copilot").exists());
        let mut bad = args(d.path(), "copilot");
        bad.scope = Some("project".into());
        assert!(install(bad).is_err());
        // Codex: TOML appended, comments kept, an existing table refused.
        let cx = home.join(".codex/config.toml");
        std::fs::create_dir_all(cx.parent().unwrap()).unwrap();
        std::fs::write(&cx, "# mine\nmodel = \"m\"\n").unwrap();
        // --trust is refused for a user-level file (it would trust every project).
        let mut c = args(d.path(), "codex");
        c.trust = true;
        let e = install(c).unwrap_err().to_string();
        assert!(e.contains("--scope project --trust"), "{e}");
        assert_eq!(
            std::fs::read_to_string(&cx).unwrap(),
            "# mine\nmodel = \"m\"\n"
        );
        install(args(d.path(), "codex")).unwrap();
        let t = std::fs::read_to_string(&cx).unwrap();
        assert!(t.starts_with("# mine\nmodel = \"m\"\n"), "{t}");
        assert!(t.contains("[mcp_servers.rigel]"), "{t}");
        let e = install(args(d.path(), "codex")).unwrap_err().to_string();
        // The message names the file's real path (Windows: long names, `\` separators,
        // no `\\?\` prefix), not the temp path as the test spelled it.
        let shown = rigel_model::portable::canonicalize(&cx).unwrap();
        assert!(!e.contains(r"\\?\"), "{e}");
        assert!(
            e.contains(&shown.display().to_string()) && e.contains("args = [\"mcp\"]"),
            "{e}"
        );
        assert_eq!(std::fs::read_to_string(&cx).unwrap(), t);
        // Project scope may trust.
        let mut pc = args(d.path(), "codex");
        pc.scope = Some("project".into());
        pc.trust = true;
        install(pc).unwrap();
        assert!(
            std::fs::read_to_string(d.path().join(".codex/config.toml"))
                .unwrap()
                .contains("--trust-project")
        );
        // Generic prints only; --write is refused.
        let mut g = args(d.path(), "generic");
        assert!(install(g_clone(&mut g)).is_err());
        g.write = false;
        assert!(install(g).is_ok());
    }

    fn g_clone(a: &mut InstallArgs) -> InstallArgs {
        InstallArgs {
            client: a.client.clone(),
            project: a.project.clone(),
            scope: None,
            home: a.home.clone(),
            path: None,
            print: false,
            write: true,
            trust: false,
            allow_agent_writes: false,
            profile: None,
        }
    }

    #[test]
    fn gui_user_scope_resolves_local_bin_while_project_scope_stays_portable() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let local_bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let bin_name = if cfg!(windows) { "rigel.exe" } else { "rigel" };
        let fake_rigel = local_bin.join(bin_name);
        std::fs::write(&fake_rigel, "").unwrap();

        for (client, rel, key) in [
            (
                "antigravity",
                ".gemini/config/mcp_config.json",
                "mcpServers",
            ),
            ("cursor", ".cursor/mcp.json", "mcpServers"),
            (
                "vscode",
                rigel_mcp::install::Client::Vscode
                    .config_path(rigel_mcp::install::Scope::User)
                    .unwrap(),
                "servers",
            ),
        ] {
            let mut u = args(d.path(), client);
            u.scope = Some("user".into());
            install(u).unwrap();
            let v = read_json(&home.join(rel));
            assert_eq!(
                v[key]["rigel"]["command"],
                fake_rigel.to_str().unwrap(),
                "{client} user scope should resolve absolute rigel path"
            );
        }

        // Project scope stays portable ("rigel").
        let mut p = args(d.path(), "cursor");
        p.scope = Some("project".into());
        install(p).unwrap();
        let v = read_json(&d.path().join(".cursor/mcp.json"));
        assert_eq!(v["mcpServers"]["rigel"]["command"], "rigel");

        let mut pv = args(d.path(), "vscode");
        pv.scope = Some("project".into());
        install(pv).unwrap();
        let v = read_json(&d.path().join(".vscode/mcp.json"));
        assert_eq!(v["servers"]["rigel"]["command"], "rigel");
    }

    #[test]
    fn mcp_cli_profile_defaults_to_core_and_accepts_validation_all_and_env() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            mcp: McpArgs,
        }
        let def = Wrap::try_parse_from(["rigel"]).unwrap();
        assert_eq!(def.mcp.profile, None);
        assert_eq!(
            resolve_profile(def.mcp.profile, None).unwrap(),
            ToolProfile::Core
        );
        assert_eq!(
            resolve_profile(def.mcp.profile, Some("validation")).unwrap(),
            ToolProfile::Validation
        );
        assert_eq!(
            resolve_profile(def.mcp.profile, Some("all")).unwrap(),
            ToolProfile::All
        );
        assert!(resolve_profile(def.mcp.profile, Some("bogus")).is_err());

        let val = Wrap::try_parse_from(["rigel", "--profile", "validation"]).unwrap();
        assert_eq!(val.mcp.profile, Some(CliProfile::Validation));
        // Explicit CLI flag overrides RIGEL_MCP_PROFILE.
        assert_eq!(
            resolve_profile(val.mcp.profile, Some("all")).unwrap(),
            ToolProfile::Validation
        );
        let all = Wrap::try_parse_from(["rigel", "--profile", "all"]).unwrap();
        assert_eq!(all.mcp.profile, Some(CliProfile::All));
        assert!(Wrap::try_parse_from(["rigel", "--profile", "bogus"]).is_err());
    }

    #[test]
    fn allow_agent_writes_flag_adds_the_argument() {
        let d = tempfile::tempdir().unwrap();
        let mut a = args(d.path(), "claude");
        a.allow_agent_writes = true;
        assert!(install(a).unwrap());
        let v = read_json(&d.path().join(".mcp.json"));
        let list = v["mcpServers"]["rigel"]["args"].as_array().unwrap();
        assert!(list.iter().any(|x| x == "--allow-agent-writes"));
        let d2 = tempfile::tempdir().unwrap();
        assert!(install(args(d2.path(), "claude")).unwrap());
        let v = read_json(&d2.path().join(".mcp.json"));
        assert!(
            !v["mcpServers"]["rigel"]["args"]
                .to_string()
                .contains("allow-agent-writes")
        );
    }

    #[test]
    fn trust_flag_adds_the_trust_argument() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
        let mut a = args(d.path(), "claude");
        a.trust = true;
        install(a).unwrap();
        let v = read_json(&d.path().join(".mcp.json"));
        assert_eq!(v["mcpServers"]["rigel"]["args"][1], "--trust-project");
    }

    #[cfg(unix)]
    #[test]
    fn user_file_symlink_is_resolved_and_mode_kept() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let dots = d.path().join("dotfiles");
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        std::fs::create_dir_all(&dots).unwrap();
        let real = dots.join("mcp-config.json");
        std::fs::write(&real, r#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = home.join(".copilot/mcp-config.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        install(args(d.path(), "copilot")).unwrap();
        // The symlink survives; the real file changed and is still private.
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let v = read_json(&real);
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["rigel"]["command"], "rigel");
        let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn discovery_stops_at_home_and_git_roots() {
        let d = tempfile::tempdir().unwrap();
        let home = rigel_model::portable::canonicalize(d.path()).unwrap();
        std::fs::write(home.join("rigel-project.toml"), "name = \"h\"\n").unwrap();
        let sub = home.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        // A project in the home folder itself is never discovered from below it.
        assert_eq!(discover_project(&sub, Some(&home)), None);
        assert_eq!(discover_project(&sub, None), Some(home.clone()));
        let repo = home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("rigel-project.toml"), "name = \"r\"\n").unwrap();
        std::fs::create_dir_all(repo.join("x")).unwrap();
        assert_eq!(discover_project(&repo.join("x"), Some(&home)), Some(repo));
        assert!(is_home_or_root(std::path::Path::new("/"), None));
    }
}
