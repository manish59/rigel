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
    /// proxy/TLS settings and protocol runs are allowed. Same as `--trust <project folder>`
    /// without an absolute path, so one user-level config works for every project. A project
    /// created in the session by `create_project` stays untrusted.
    #[arg(long)]
    trust_project: bool,
}

#[derive(clap::Subcommand)]
enum McpCommand {
    /// Print (default) or write the config that registers Rigel with an MCP client.
    Install(InstallArgs),
}

#[derive(clap::Args)]
pub struct InstallArgs {
    /// Client to configure: claude (.mcp.json), vscode (.vscode/mcp.json), gemini
    /// (.gemini/settings.json), cursor (.cursor/mcp.json), codex (~/.codex/config.toml),
    /// copilot (~/.copilot/mcp-config.json), antigravity (~/.gemini/config/mcp_config.json)
    /// or generic (prints the plain command for any other client).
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
    /// Print the snippet (the default; nothing is written).
    #[arg(long, conflicts_with = "write")]
    print: bool,
    /// Write the config file into the project, merging with what is there.
    #[arg(long)]
    write: bool,
    /// Also pass `--trust-project`, so the agent can run protocols (with your approval in
    /// the chat each time). Off by default.
    #[arg(long)]
    trust: bool,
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

fn install(a: InstallArgs) -> Result<bool> {
    use rigel_mcp::install::{Client, Format, Scope};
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
    let command = "rigel";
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
        Scope::Project => std::fs::canonicalize(&a.project)
            .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", a.project.display()))?,
        Scope::User => a
            .home
            .clone()
            .or_else(home_dir)
            .ok_or_else(|| anyhow::anyhow!("cannot find your home folder (HOME is not set)"))?,
    };
    let target = rel_path.split('/').fold(base, |p, s| p.join(s));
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
    let existing = match std::fs::read_to_string(&target) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => bail!("cannot read {}: {e}", target.display()),
    };
    let text = rigel_mcp::install::merge(existing.as_deref(), client, command, &args)
        .map_err(|e| anyhow::anyhow!(e))?;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    rigel_model::fs::atomic_write(&target, text.as_bytes())?;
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
    if let Some(McpCommand::Install(a)) = args.command {
        return install(a);
    }
    let mut cols = Vec::new();
    let mut create_root = None;
    let mut trust_roots = Vec::new();
    let cwd = std::env::current_dir()?;
    let given: Vec<PathBuf> = if args.collections.is_empty() {
        // No path: the collection here, else the project found by walking up (like git).
        if cwd.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            vec![cwd.clone()]
        } else if let Some(p) = rigel_model::project::find_project(&cwd) {
            vec![p]
        } else {
            create_root = Some(cwd.clone());
            Vec::new()
        }
    } else {
        args.collections.clone()
    };
    for c in &given {
        let p = std::fs::canonicalize(c)?;
        if p.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            trust_roots.push(p.clone());
            cols.push(p);
            continue;
        }
        // A project root serves every collection of the project.
        if p.join(rigel_model::project::PROJECT_FILE).is_file() {
            let found = rigel_model::project::find_collections(&p);
            if found.is_empty() {
                bail!(
                    "the project {} has no collection yet; create one with `rigel new {}`",
                    p.display(),
                    p.join(rigel_model::project::COLLECTIONS_DIR)
                        .join("my-api")
                        .display()
                );
            }
            trust_roots.push(p.clone());
            cols.extend(found);
            continue;
        }
        bail!(
            "{} is not a collection or project (no rigel.toml or rigel-project.toml)",
            p.display()
        );
    }
    if cols.is_empty() {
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
    cfg.create_root = create_root;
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
            print: false,
            write: true,
            trust: false,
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
        let mut bad = args(d.path(), "claude");
        bad.scope = Some("user".into());
        assert!(install(bad).is_err());
        // Codex: TOML appended, comments kept, an existing table refused.
        let cx = home.join(".codex/config.toml");
        std::fs::create_dir_all(cx.parent().unwrap()).unwrap();
        std::fs::write(&cx, "# mine\nmodel = \"m\"\n").unwrap();
        let mut c = args(d.path(), "codex");
        c.trust = true;
        install(c).unwrap();
        let t = std::fs::read_to_string(&cx).unwrap();
        assert!(t.starts_with("# mine\nmodel = \"m\"\n"), "{t}");
        assert!(
            t.contains("[mcp_servers.rigel]") && t.contains("--trust-project"),
            "{t}"
        );
        assert!(install(args(d.path(), "codex")).is_err());
        assert_eq!(std::fs::read_to_string(&cx).unwrap(), t);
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
            print: false,
            write: true,
            trust: false,
        }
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
}
