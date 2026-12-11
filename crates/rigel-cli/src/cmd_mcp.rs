//! `rigel mcp`: serve collections to AI agents over MCP.

use std::path::PathBuf;

use anyhow::{Result, bail};
use rigel_mcp::McpConfig;

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct McpArgs {
    #[command(subcommand)]
    command: Option<McpCommand>,
    /// Collection directories (or project roots: every collection of the project) to expose
    /// (default: the current directory).
    #[arg(default_value = ".")]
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
}

#[derive(clap::Subcommand)]
enum McpCommand {
    /// Print (default) or write the config that registers Rigel with an MCP client.
    Install(InstallArgs),
}

#[derive(clap::Args)]
pub struct InstallArgs {
    /// Client to configure: claude (.mcp.json), vscode (.vscode/mcp.json) or gemini
    /// (.gemini/settings.json).
    #[arg(long, value_name = "CLIENT")]
    client: String,
    /// Project folder to serve (default: the current directory).
    #[arg(long, value_name = "DIR", default_value = ".")]
    project: PathBuf,
    /// Print the snippet (the default; nothing is written).
    #[arg(long, conflicts_with = "write")]
    print: bool,
    /// Write the config file into the project, merging with what is there.
    #[arg(long)]
    write: bool,
    /// Also pass `--trust <project>`, so the agent can run protocols (with your approval in
    /// the chat each time). Off by default.
    #[arg(long)]
    trust: bool,
}

/// `rigel` when it resolves on `PATH` to this very binary, else this binary's absolute path.
fn server_command() -> String {
    let Ok(me) = std::env::current_exe() else {
        return "rigel".into();
    };
    let me = std::fs::canonicalize(&me).unwrap_or(me);
    let name = if cfg!(windows) { "rigel.exe" } else { "rigel" };
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p)
            .any(|d| std::fs::canonicalize(d.join(name)).is_ok_and(|f| f == me))
    });
    if on_path {
        "rigel".into()
    } else {
        me.display().to_string()
    }
}

fn install(a: InstallArgs) -> Result<bool> {
    let client = rigel_mcp::install::Client::parse(&a.client).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown client {:?}: use claude, vscode or gemini",
            a.client
        )
    })?;
    let project = std::fs::canonicalize(&a.project)
        .map_err(|e| anyhow::anyhow!("cannot open project {}: {e}", a.project.display()))?;
    if !project.join(rigel_model::project::PROJECT_FILE).is_file()
        && !project.join(rigel_model::fs::COLLECTION_FILE).is_file()
    {
        bail!(
            "{} is not a Rigel project or collection (no rigel-project.toml or rigel.toml)",
            project.display()
        );
    }
    let mut args = vec!["mcp".to_owned(), project.display().to_string()];
    if a.trust {
        args.push("--trust".into());
        args.push(project.display().to_string());
    }
    let command = server_command();
    let target = project.join(client.config_file());
    if !a.write {
        let snippet = rigel_mcp::install::snippet(client, &command, &args);
        println!(
            "# {} (run again with --write to merge it into the file)",
            target.display()
        );
        println!("{}", serde_json::to_string_pretty(&snippet)?);
        return Ok(true);
    }
    let existing = match std::fs::read_to_string(&target) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => bail!("cannot read {}: {e}", target.display()),
    };
    let text = rigel_mcp::install::merge(existing.as_deref(), client, &command, &args)
        .map_err(|e| anyhow::anyhow!(e))?;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    rigel_model::fs::atomic_write(&target, text.as_bytes())?;
    println!("wrote {}", target.display());
    Ok(true)
}

pub async fn run(args: McpArgs) -> Result<bool> {
    if let Some(McpCommand::Install(a)) = args.command {
        return install(a);
    }
    let mut cols = Vec::new();
    for c in &args.collections {
        let p = std::fs::canonicalize(c)?;
        if p.join(rigel_model::fs::COLLECTION_FILE).is_file() {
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
            cols.extend(found);
            continue;
        }
        bail!(
            "{} is not a collection or project (no rigel.toml or rigel-project.toml)",
            p.display()
        );
    }
    // Check the address before doing anything else, so a refused bind fails fast.
    let bind = match &args.http {
        Some(a) => Some(rigel_mcp::resolve_bind(a, args.allow_remote).await?),
        None => None,
    };
    let mut cfg = McpConfig::with_defaults(cols);
    cfg.trusted_roots = args.trusted.clone();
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
        assert!(install(args(d.path(), "cursor")).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(install(args(empty.path(), "claude")).is_err());
    }

    #[test]
    fn trust_flag_adds_the_trust_argument() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
        let mut a = args(d.path(), "claude");
        a.trust = true;
        install(a).unwrap();
        let v = read_json(&d.path().join(".mcp.json"));
        assert_eq!(v["mcpServers"]["rigel"]["args"][2], "--trust");
    }
}
