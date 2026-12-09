//! `rigel mcp`: serve collections to AI agents over MCP.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Result, bail};
use rigel_mcp::McpConfig;

#[derive(clap::Args)]
pub struct McpArgs {
    /// Collection directories (or project roots: every collection of the project) to expose
    /// (default: the current directory).
    #[arg(default_value = ".")]
    collections: Vec<PathBuf>,
    /// Serve streamable HTTP on this address instead of stdio.
    #[arg(long, value_name = "ADDR")]
    http: Option<SocketAddr>,
    /// Bearer token for `--http` (or env RIGEL_MCP_TOKEN). Generated and
    /// printed to stderr when omitted.
    #[arg(long)]
    token: Option<String>,
    /// Collection directory (or ancestor) trusted to run scripts and request-level
    /// proxy/TLS settings (repeatable). Others run restricted.
    #[arg(long = "trust", value_name = "DIR")]
    trusted: Vec<PathBuf>,
}

pub async fn run(args: McpArgs) -> Result<bool> {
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
    let mut cfg = McpConfig::with_defaults(cols);
    cfg.trusted_roots = args.trusted.clone();
    match args.http {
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
            rigel_mcp::serve_http(cfg, addr, token).await?;
        }
    }
    Ok(true)
}
