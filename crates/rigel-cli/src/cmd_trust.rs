//! `rigel trust`: manage the workspace trust store, and the trust decision
//! `rigel run` makes from it.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use rigel_engine::Trust;
use rigel_workspace::TrustStore;

#[derive(clap::Args)]
pub struct TrustArgs {
    /// Collection directory to trust (default: the current directory).
    #[arg(default_value = ".")]
    dir: PathBuf,
    /// List trusted directories instead.
    #[arg(long, conflicts_with = "revoke")]
    list: bool,
    /// Stop trusting the directory.
    #[arg(long)]
    revoke: bool,
}

/// The trust store: `RIGEL_TRUST_FILE` if set, else the app config directory.
pub fn store() -> Option<TrustStore> {
    match std::env::var_os("RIGEL_TRUST_FILE") {
        Some(p) if !p.is_empty() => Some(TrustStore::at(p)),
        _ => TrustStore::default_store(),
    }
}

/// True when `RIGEL_TRUST` asks to trust this invocation (CI).
pub fn env_trust() -> bool {
    std::env::var("RIGEL_TRUST")
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Decide how `rigel run` treats `dir`: `--trust`/`RIGEL_TRUST` trust this
/// invocation only; otherwise the store decides.
pub fn decide(dir: &Path, flag: bool) -> Trust {
    if flag || env_trust() || store().is_some_and(|s| s.is_trusted(dir)) {
        Trust::Full
    } else {
        Trust::Restricted
    }
}

/// One-line notice for a restricted run.
pub fn notice(dir: &Path) -> String {
    format!(
        "workspace not trusted: scripts are skipped and request-level proxy/TLS overrides and \
         file reads are disabled. Trust it with `rigel trust {}` (or pass --trust for this run only)",
        dir.display()
    )
}

/// Trust a freshly created collection; failures are non-fatal.
pub fn trust_new(dir: &Path) {
    if let Some(s) = store()
        && let Err(e) = s.trust(dir)
    {
        eprintln!("warning: could not record trust for {}: {e}", dir.display());
    }
}

pub fn run(args: TrustArgs, json: bool) -> Result<bool> {
    let Some(store) = store() else {
        bail!("no config directory available for the trust store (set RIGEL_TRUST_FILE)");
    };
    if args.list {
        let entries = store.list();
        if json {
            crate::json_out::emit("trust", true, &entries, &[]);
        } else if entries.is_empty() {
            println!("no trusted directories");
        } else {
            for e in &entries {
                match &e.remote {
                    Some(r) => println!("{}  {}  {}", e.path.display(), e.date, r),
                    None => println!("{}  {}", e.path.display(), e.date),
                }
            }
        }
        return Ok(true);
    }
    if !args.dir.is_dir() {
        bail!("{} is not a directory", args.dir.display());
    }
    // Messages name the directory itself, not `.`.
    let shown = std::fs::canonicalize(&args.dir).unwrap_or_else(|_| args.dir.clone());
    let changed = if args.revoke {
        let removed = store.revoke(&args.dir)?;
        if !removed {
            eprintln!("{} was not listed as trusted itself", shown.display());
        }
        removed
    } else {
        store.trust(&args.dir)?;
        true
    };
    if json {
        crate::json_out::emit(
            "trust",
            true,
            &serde_json::json!({ "path": shown.display().to_string(), "changed": changed,
                "trusted": store.is_trusted(&args.dir) }),
            &[],
        );
    } else if args.revoke {
        println!("revoked {}", shown.display());
    } else {
        println!("trusted {}", shown.display());
    }
    Ok(true)
}
