//! `rigel plugin`: install, inspect, grant and remove WASM plugins.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use rigel_plugin::{Capabilities, FsAccess, InstalledPlugin, PluginStore};
use serde_json::json;

#[derive(clap::Args)]
pub struct PluginArgs {
    #[command(subcommand)]
    command: PluginCommand,
}

#[derive(clap::Args, Default)]
struct GrantFlags {
    /// Grant everything the plugin requests (a filesystem request also needs --fs).
    #[arg(long)]
    all: bool,
    /// Allow network access to a host (repeatable): `api.example.com` or `*.example.com`.
    #[arg(long, value_name = "HOST")]
    network: Vec<String>,
    /// Allow reading an environment variable (repeatable).
    #[arg(long, value_name = "NAME")]
    env: Vec<String>,
    /// Allow reading a named secret (repeatable).
    #[arg(long, value_name = "NAME")]
    secret: Vec<String>,
    /// Allow reading the wall-clock time.
    #[arg(long)]
    time: bool,
    /// Allow host-provided random bytes.
    #[arg(long)]
    random: bool,
    /// Allow access to this one directory.
    #[arg(long, value_name = "DIR")]
    fs: Option<PathBuf>,
    /// With --fs: allow writes (otherwise read-only).
    #[arg(long)]
    fs_write: bool,
}

#[derive(Subcommand)]
enum PluginCommand {
    /// Install a plugin from a directory, a manifest, a `.wasm` file or an https URL.
    Install {
        /// Path or URL. A URL must end in `.wasm`; its manifest is fetched from the `.toml` beside it.
        source: String,
        /// Expected SHA-256 of the `.wasm` (required for URLs).
        #[arg(long, value_name = "HEX")]
        sha256: Option<String>,
        /// Grant what is requested without asking (use `--fs` for a directory).
        #[arg(long)]
        grant: bool,
        /// Directory to expose when granting a filesystem request.
        #[arg(long, value_name = "DIR")]
        fs: Option<PathBuf>,
        /// Allow writes in the `--fs` directory.
        #[arg(long)]
        fs_write: bool,
    },
    /// List installed plugins.
    List,
    /// Show a plugin's manifest, requested and granted capabilities.
    Info { id: String },
    /// Uninstall a plugin and drop its grants.
    Remove { id: String },
    /// Grant capabilities the plugin requested.
    Grant {
        id: String,
        #[command(flatten)]
        flags: GrantFlags,
    },
    /// Revoke capabilities (`--all` revokes everything).
    Revoke {
        id: String,
        #[command(flatten)]
        flags: GrantFlags,
    },
}

pub async fn run(args: PluginArgs, json: bool) -> Result<bool> {
    let store = PluginStore::default_store();
    match args.command {
        PluginCommand::Install {
            source,
            sha256,
            grant,
            fs,
            fs_write,
        } => {
            install(
                &store,
                &source,
                sha256.as_deref(),
                grant,
                fs,
                fs_write,
                json,
            )
            .await
        }
        PluginCommand::List => list(&store, json),
        PluginCommand::Info { id } => info(&store, &id, json),
        PluginCommand::Remove { id } => {
            store.remove(&id)?;
            say(
                json,
                "plugin remove",
                &json!({ "removed": id }),
                &format!("removed {id}"),
            );
            Ok(true)
        }
        PluginCommand::Grant { id, flags } => {
            let p = store.get(&id)?;
            let caps = caps_from_flags(&flags, Some(&p))?;
            let now = store.grant(&id, &caps)?;
            say(
                json,
                "plugin grant",
                &json!({ "id": id, "granted": now }),
                &format!("granted; {id} now has: {}", describe(&now)),
            );
            Ok(true)
        }
        PluginCommand::Revoke { id, flags } => {
            if flags.all {
                store.revoke(&id, None)?;
            } else {
                store.revoke(&id, Some(&caps_from_flags(&flags, None)?))?;
            }
            let p = store.get(&id)?;
            say(
                json,
                "plugin revoke",
                &json!({ "id": id, "granted": p.granted }),
                &format!("revoked; {id} now has: {}", describe(&p.granted)),
            );
            Ok(true)
        }
    }
}

fn describe(c: &Capabilities) -> String {
    if c.is_empty() {
        "no capabilities".into()
    } else {
        c.describe().join(", ")
    }
}

fn say(json: bool, command: &str, data: &serde_json::Value, text: &str) {
    if json {
        crate::json_out::emit(command, true, data, &[]);
    } else {
        println!("{text}");
    }
}

fn caps_from_flags(f: &GrantFlags, plugin: Option<&InstalledPlugin>) -> Result<Capabilities> {
    if f.all {
        let Some(p) = plugin else {
            bail!("--all is only valid here for grant");
        };
        let mut caps = p.manifest.capabilities.clone();
        if let Some(fs) = caps.filesystem.as_mut() {
            let dir = f
                .fs
                .clone()
                .context("the plugin requests filesystem access: pass --fs <DIR> (or grant the rest by name)")?;
            fs.dir = Some(absolute(dir)?);
            fs.write &= f.fs_write;
        }
        return Ok(caps);
    }
    Ok(Capabilities {
        network: f.network.clone(),
        env: f.env.clone(),
        secrets: f.secret.clone(),
        time: f.time,
        random: f.random,
        filesystem: match &f.fs {
            Some(d) => Some(FsAccess {
                dir: Some(absolute(d.clone())?),
                write: f.fs_write,
            }),
            None => None,
        },
    })
}

fn absolute(p: PathBuf) -> Result<PathBuf> {
    let p = std::fs::canonicalize(&p).with_context(|| format!("directory {}", p.display()))?;
    if !p.is_dir() {
        bail!("{} is not a directory", p.display());
    }
    Ok(p)
}

async fn install(
    store: &PluginStore,
    source: &str,
    sha256: Option<&str>,
    grant: bool,
    fs: Option<PathBuf>,
    fs_write: bool,
    json: bool,
) -> Result<bool> {
    let outcome = if source.starts_with("https://") || source.starts_with("http://") {
        store.install_url(source, sha256).await?
    } else {
        store.install_path(std::path::Path::new(source), sha256)?
    };
    let p = store.get(&outcome.id)?;
    let requested = p.manifest.capabilities.clone();
    let pending = outcome.needs_consent.clone();
    let mut granted_now = false;
    if !pending.is_empty() {
        let flags = GrantFlags {
            all: true,
            fs,
            fs_write,
            ..Default::default()
        };
        if grant {
            store.grant(&p.manifest.id, &caps_from_flags(&flags, Some(&p))?)?;
            granted_now = true;
        } else if !json && std::io::stdin().is_terminal() {
            granted_now = prompt_grant(store, &p, &pending)?;
        }
    }
    let after = store.get(&outcome.id)?;
    if json {
        crate::json_out::emit(
            "plugin install",
            true,
            &json!({
                "id": outcome.id, "version": outcome.version, "updated": outcome.updated,
                "requested": requested, "granted": after.granted, "missing": after.missing,
            }),
            &[],
        );
    } else {
        println!(
            "{} {} {}",
            if outcome.updated {
                "updated"
            } else {
                "installed"
            },
            outcome.id,
            outcome.version
        );
        if !after.missing.is_empty() {
            println!(
                "not granted (denied until you run `rigel plugin grant {}`):",
                outcome.id
            );
            for l in after.missing.describe() {
                println!("  {l}");
            }
        } else if granted_now {
            println!("granted: {}", describe(&after.granted));
        }
    }
    Ok(true)
}

fn prompt_grant(store: &PluginStore, p: &InstalledPlugin, pending: &Capabilities) -> Result<bool> {
    let id = &p.manifest.id;
    eprintln!("Plugin `{id}` {} requests:", p.manifest.version);
    for l in pending.describe() {
        eprintln!("  {l}");
    }
    eprint!("Grant these? [y/N] ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(false);
    }
    let mut caps = pending.clone();
    if let Some(fs) = caps.filesystem.as_mut() {
        eprint!("Directory to expose for filesystem access (empty to skip): ");
        std::io::stderr().flush().ok();
        let mut dir = String::new();
        std::io::stdin().lock().read_line(&mut dir)?;
        let dir = dir.trim();
        if dir.is_empty() {
            caps.filesystem = None;
        } else {
            fs.dir = Some(absolute(PathBuf::from(dir))?);
        }
    }
    store.grant(id, &caps)?;
    Ok(true)
}

fn list(store: &PluginStore, json: bool) -> Result<bool> {
    let (plugins, problems) = store.list()?;
    if json {
        let items: Vec<_> = plugins
            .iter()
            .map(|p| {
                json!({
                    "id": p.manifest.id, "version": p.manifest.version,
                    "kinds": p.manifest.kinds, "description": p.manifest.description,
                    "needs_consent": !p.missing.is_empty(),
                })
            })
            .collect();
        crate::json_out::emit("plugin list", true, &items, &problems);
        return Ok(true);
    }
    if plugins.is_empty() {
        println!("no plugins installed (store: {})", store.root().display());
    }
    for p in &plugins {
        let kinds: Vec<_> = p.manifest.kinds.iter().map(|k| k.name()).collect();
        println!(
            "{:<24} {:<10} {:<10} {}{}",
            p.manifest.id,
            p.manifest.version,
            kinds.join(","),
            p.manifest.description,
            if p.missing.is_empty() {
                ""
            } else {
                "  [needs consent]"
            }
        );
    }
    for pr in problems {
        eprintln!("warning: {pr}");
    }
    Ok(true)
}

fn info(store: &PluginStore, id: &str, json: bool) -> Result<bool> {
    let p = store.get(id)?;
    if json {
        crate::json_out::emit(
            "plugin info",
            true,
            &json!({
                "manifest": p.manifest, "dir": p.dir,
                "granted": p.granted, "missing": p.missing,
            }),
            &[],
        );
        return Ok(true);
    }
    let m = &p.manifest;
    println!("{} {}", m.id, m.version);
    if !m.description.is_empty() {
        println!("  {}", m.description);
    }
    let kinds: Vec<_> = m.kinds.iter().map(|k| k.name()).collect();
    println!("  kind:    {}", kinds.join(", "));
    println!("  sha256:  {}", m.sha256);
    println!("  dir:     {}", p.dir.display());
    println!("  requests: {}", describe(&m.capabilities));
    println!("  granted:  {}", describe(&p.granted));
    if !p.missing.is_empty() {
        println!("  needs consent: {}", describe(&p.missing));
    }
    Ok(true)
}
