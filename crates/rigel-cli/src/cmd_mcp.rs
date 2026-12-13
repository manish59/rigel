//! `rigel mcp`: serve collections to AI agents over MCP.

use std::path::PathBuf;

use anyhow::{Result, bail};
use rigel_mcp::McpConfig;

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
    /// Production stays read-only either way. Set it yourself in the MCP config; never on by
    /// default.
    #[arg(long)]
    allow_agent_writes: bool,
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
    /// Actually edit the files (without it, only shows what would be removed).
    #[arg(long)]
    write: bool,
    /// Home folder (tests only).
    #[arg(skip)]
    home: Option<PathBuf>,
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
    /// asking you each time (production stays read-only). Off by default.
    #[arg(long)]
    allow_agent_writes: bool,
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

/// The user's home folder.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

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

/// `install --client all`: connect every assistant found on this machine.
fn install_all(a: &InstallArgs) -> Result<bool> {
    use rigel_mcp::install::{Scope, Status, detect, install_write, status};
    let scope = parse_scope(a.scope.as_deref())?.unwrap_or(Scope::User);
    if a.trust && scope == Scope::User {
        bail!(
            "--trust is refused for a user-level config: it would trust every project you open, \
             including repositories you cloned and have not read. Use `--scope project --trust` \
             with one client, or leave --trust out"
        );
    }
    let mut args = vec!["mcp".to_owned()];
    if a.trust {
        args.push("--trust-project".into());
    }
    if a.allow_agent_writes {
        args.push("--allow-agent-writes".into());
    }
    let home = scope_base(Scope::User, &a.project, a.home.as_ref())?;
    let base = scope_base(scope, &a.project, a.home.as_ref())?;
    let path_var = search_path(a.home.as_ref(), &a.path);
    let found: Vec<_> = detect(&home, path_var.as_deref())
        .into_iter()
        .filter(|d| d.installed)
        .collect();
    if found.is_empty() {
        println!("No supported AI assistant found on this machine. Nothing to connect.");
        return Ok(true);
    }
    let mut ok = true;
    let mut wrote = false;
    for d in found {
        let c = d.client;
        let label = c.label();
        if c.config_path(scope).is_none() {
            println!("{label}: has no config file at that scope; skipped");
            continue;
        }
        match status(c, scope, &base) {
            Status::Configured { .. } => println!("{label}: already connected"),
            Status::ConfiguredOther { .. } => {
                println!("{label}: has a `rigel` entry that runs something else; left alone");
            }
            Status::Unreadable(why) => {
                ok = false;
                eprintln!("{label}: {why}. Nothing was changed.");
            }
            Status::NotConfigured if !a.write => println!("{label}: would be connected"),
            Status::NotConfigured => match install_write(c, scope, &base, "rigel", &args) {
                Ok(p) => {
                    wrote = true;
                    println!("{label}: connected ({})", p.display());
                }
                Err(e) => {
                    ok = false;
                    eprintln!("{label}: {e}");
                }
            },
        }
    }
    if !a.write {
        println!("Run again with --write to connect them.");
    } else if wrote {
        println!("Restart the assistant (or reload its MCP servers) to pick Rigel up.");
        if !rigel_on_path() {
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
    use rigel_mcp::install::{Client, Scope, Status, detect, status};
    let home = scope_base(Scope::User, &a.project, a.home.as_ref())?;
    let path_var = search_path(a.home.as_ref(), &a.path);
    let only = match a.client.as_deref() {
        None | Some("all") => None,
        Some(c) => Some(parse_client(c)?),
    };
    if only == Some(Client::Generic) {
        bail!("generic has no config file to check");
    }
    let project = rigel_model::portable::canonicalize(&a.project).ok();
    let detected: Vec<_> = detect(&home, path_var.as_deref())
        .into_iter()
        .filter(|d| only.is_none_or(|c| d.client == c))
        .collect();
    if a.porcelain {
        for d in detected.iter().filter(|d| d.installed) {
            let state = match status(d.client, Scope::User, &home) {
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
                state_cell(&status(d.client, Scope::User, &home))
            } else {
                "-".into()
            };
            let proj = match (&project, d.client.config_path(Scope::Project)) {
                (Some(p), Some(_)) => state_cell(&status(d.client, Scope::Project, p)),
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
        if let Status::Unreadable(why) = status(d.client, Scope::User, &home) {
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
    use rigel_mcp::install::{Client, RemoveOutcome, Scope, remove};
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
        match remove(c, scope, &base, a.write) {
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
    // No absolute paths in the entry: the server finds the project from the folder the
    // client starts it in.
    let mut args = vec!["mcp".to_owned()];
    if a.trust {
        args.push("--trust-project".into());
    }
    if a.allow_agent_writes {
        args.push("--allow-agent-writes".into());
    }
    let command = "rigel";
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
                rigel_mcp::install::snippet_text(client, command, &args)
            );
        }
        println!(
            "{}",
            rigel_mcp::install::snippet_text(client, command, &args)
        );
        return Ok(true);
    }
    let Some(rel_path) = client.config_path(scope) else {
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
    };
    let base = match scope {
        Scope::Project => rigel_model::portable::canonicalize(&a.project)
            .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", a.project.display()))?,
        Scope::User => a
            .home
            .clone()
            .or_else(home_dir)
            .ok_or_else(|| anyhow::anyhow!("cannot find your home folder (HOME is not set)"))?,
    };
    let mut target = rel_path.split('/').fold(base.clone(), |p, s| p.join(s));
    // A symlinked config file (dotfiles managers) is written through to its real file.
    if let Ok(real) = rigel_model::portable::canonicalize(&target) {
        target = real;
    }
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
            rigel_mcp::install::snippet_text(client, command, &args)
        );
        if everywhere {
            println!("# This is your user-level config: it applies to every project.");
        }
        return Ok(true);
    }
    let target = rigel_mcp::install::install_write(client, scope, &base, command, &args)
        .map_err(|e| anyhow::anyhow!(e))?;
    println!("wrote {}", target.display());
    if everywhere {
        println!("This is your user-level config: it applies to every project, not only this one.");
    }
    if !rigel_on_path() {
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
            // Never offer to create a project in the home folder or a filesystem root.
            if !is_home_or_root(&cwd, home.as_deref()) {
                create_root = Some(cwd.clone());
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
    cfg.create_root = create_root;
    if cfg.collections.is_empty() {
        cfg.project_root = empty_project;
    }
    match bind {
        None => rigel_mcp::serve_stdio(cfg).await?,
        Some(addr) => {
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
        }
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
