//! `rigel update check|apply`: signed self-update of the standalone CLI (ADR 0018).

use std::io::IsTerminal as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rigel_update::apply::{self, Staged};
use rigel_update::check::{self, CheckConfig, Proxy, Verdict};
use rigel_update::download::{self, Progress};
use rigel_update::install::{self, InstallKind};
use rigel_update::policy::{self, UserSettings};
use rigel_update::{Channel, Product, Release, UpdateError, Version};
use serde::Serialize;

use crate::json_out::{self, ErrorKind};

/// Exit code of `rigel update check` when a newer release is available.
pub const UPDATE_AVAILABLE: u8 = 10;

#[derive(clap::Args)]
pub struct UpdateArgs {
    #[command(subcommand)]
    cmd: UpdateCmd,
}

#[derive(clap::Subcommand)]
enum UpdateCmd {
    /// Check for a newer release (exit 10 when one is available).
    Check(Opts),
    /// Download, verify and install the newest release over this binary.
    Apply(Opts),
}

#[derive(clap::Args)]
struct Opts {
    /// Release channel (`stable` or `beta`); a managed policy may override it.
    #[arg(long, value_parser = parse_channel)]
    channel: Option<Channel>,
}

fn parse_channel(s: &str) -> Result<Channel, String> {
    s.parse()
}

/// The `--json` payload of both subcommands.
#[derive(Serialize)]
struct Report {
    current: String,
    latest: Option<String>,
    channel: String,
    update_available: bool,
    required: bool,
    pub_date: Option<String>,
    notes: Option<String>,
    install: String,
    /// The package-manager command to run instead of `rigel update apply`.
    command: Option<String>,
    note: Option<String>,
    managed: bool,
    /// `apply` only: the version now installed.
    installed: Option<String>,
}

fn fail(name: &str, json: bool, kind: ErrorKind, msg: String) -> ExitCode {
    if json {
        json_out::emit_error_kind(name, kind, msg)
    } else {
        eprintln!("error: {msg}");
        ExitCode::from(kind.exit_code())
    }
}

fn error_kind(e: &UpdateError) -> ErrorKind {
    match e {
        UpdateError::Network(_) | UpdateError::Http { .. } | UpdateError::Io(_) => ErrorKind::Io,
        _ => ErrorKind::Config,
    }
}

fn pm_command(kind: &InstallKind, latest: Option<&Version>) -> Option<String> {
    match kind {
        InstallKind::Managed(m) => Some(install::upgrade_command(
            *m,
            Product::Cli,
            latest,
            rigel_update::platform::arch(),
        )),
        _ => None,
    }
}

/// Run `rigel update ...`.
pub async fn run(args: UpdateArgs, json: bool) -> ExitCode {
    let (opts, apply) = match args.cmd {
        UpdateCmd::Check(o) => (o, false),
        UpdateCmd::Apply(o) => (o, true),
    };
    let name = "update";
    let managed = policy::load_system();
    let user = UserSettings {
        channel: opts.channel.unwrap_or_default(),
        ..UserSettings::default()
    };
    let eff = policy::effective(&user, &managed);
    let mut warnings = Vec::new();
    if let Some(c) = opts.channel
        && c != eff.channel
    {
        warnings.push(format!(
            "the channel is set by your organization's policy; using {}",
            eff.channel
        ));
    }
    if !eff.enabled {
        let msg = eff
            .notice
            .clone()
            .unwrap_or_else(|| "updates are turned off by policy".into());
        return fail(name, json, ErrorKind::Config, msg);
    }
    let kind = install::detect_current(Product::Cli);
    let cfg = CheckConfig::new(Product::Cli, &eff, &kind, Proxy::System);
    let verdict = match check::check(&cfg).await {
        Ok(v) => v,
        Err(e) => return fail(name, json, error_kind(&e), e.to_string()),
    };
    let mut report = Report {
        current: cfg.current.to_string(),
        latest: None,
        channel: eff.channel.to_string(),
        update_available: false,
        required: false,
        pub_date: None,
        notes: None,
        install: kind.label(),
        command: None,
        note: None,
        managed: eff.managed,
        installed: None,
    };
    let release = match verdict {
        Verdict::UpToDate { latest, note } => {
            report.latest = Some(latest.to_string());
            report.note = note;
            None
        }
        Verdict::Available(r) => {
            report.latest = Some(r.version.to_string());
            report.update_available = true;
            report.required = r.required;
            report.pub_date = Some(r.pub_date.clone());
            report.notes = Some(r.notes.clone());
            report.command = pm_command(&kind, Some(&r.version));
            Some(r)
        }
    };
    if apply && let Some(r) = &release {
        if !kind.can_self_update() {
            let how = report.command.clone().map_or_else(
                || "this is a development build; rebuild it from source".to_owned(),
                |c| format!("{} manages this install; run: {c}", pm_name(&kind)),
            );
            return fail(name, json, ErrorKind::Config, how);
        }
        if let Err(e) = install_release(r, &kind, &cfg, json).await {
            return fail(name, json, error_kind(&e), e.to_string());
        }
        report.installed = Some(r.version.to_string());
    }
    let code = if release.is_some() && !apply {
        UPDATE_AVAILABLE
    } else {
        json_out::exit::OK
    };
    if json {
        json_out::emit_code(name, true, code, &report, &warnings);
    } else {
        for w in &warnings {
            eprintln!("warning: {w}");
        }
        print_human(&report, apply);
    }
    ExitCode::from(code)
}

fn pm_name(kind: &InstallKind) -> &'static str {
    match kind {
        InstallKind::Managed(m) => match m {
            rigel_update::PackageManager::Homebrew => "Homebrew",
            rigel_update::PackageManager::Winget => "winget",
            rigel_update::PackageManager::Apt => "apt",
            rigel_update::PackageManager::Rpm => "rpm",
            rigel_update::PackageManager::Cargo => "cargo",
        },
        _ => "a package manager",
    }
}

fn print_human(r: &Report, apply: bool) {
    println!("rigel {} ({} channel)", r.current, r.channel);
    if let Some(v) = &r.installed {
        println!("Updated to {v}. The new version runs from the next start.");
        return;
    }
    match (&r.latest, r.update_available) {
        (Some(l), true) => {
            let req = if r.required { " (required)" } else { "" };
            println!("Update available: {l}{req}");
            match &r.command {
                Some(c) => println!("Installed with a package manager. Update with:\n  {c}"),
                None if !apply => println!("Run `rigel update apply` to install it."),
                None => {}
            }
        }
        (Some(l), false) => println!("Up to date (latest {l})."),
        (None, _) => println!("Up to date."),
    }
    if let Some(n) = &r.note {
        println!("{n}");
    }
}

async fn install_release(
    r: &Release,
    kind: &InstallKind,
    cfg: &CheckConfig,
    json: bool,
) -> Result<(), UpdateError> {
    let work = std::env::temp_dir().join("rigel-update");
    let dest = work.join(download::file_name(r));
    let ua = rigel_update::platform::user_agent(Product::Cli, &cfg.current.to_string());
    let http = check::client(&cfg.proxy, &ua, None)?;
    let progress = Arc::new(Progress::default());
    let show = !json && std::io::stderr().is_terminal();
    let ticker = show.then(|| {
        let p = progress.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let done = p.done.load(Ordering::Relaxed);
                let total = p.total.load(Ordering::Relaxed).max(1);
                eprint!(
                    "\rDownloading {:>5.1} / {:.1} MB ({:>3.0}%)",
                    done as f64 / 1e6,
                    total as f64 / 1e6,
                    done as f64 * 100.0 / total as f64
                );
            }
        })
    });
    let got = download::download(&http, &r.asset, &dest, &progress).await;
    if let Some(t) = ticker {
        t.abort();
        eprintln!();
    }
    let file = got?;
    if show {
        eprintln!("Verified SHA-256 {}", r.asset.sha256);
    }
    let kind = kind.clone();
    let asset = r.asset.kind;
    tokio::task::spawn_blocking(move || {
        let staged = apply::stage(&kind, Product::Cli, &file, asset, &work)?;
        if let Staged::OpenInstaller { reason, .. } = &staged {
            return Err(UpdateError::Apply(reason.clone()));
        }
        apply::install(&staged)?;
        let _ = std::fs::remove_file(&file);
        Ok(())
    })
    .await
    .map_err(|e| UpdateError::Io(e.to_string()))?
}
