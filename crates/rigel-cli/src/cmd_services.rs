//! `rigel services up|down|status|init`: the project's test services (mail, SMS,
//! webhooks, fake OIDC provider, mock server) as one set, for CI and terminals.
//! Reads the same `services/services.toml` as the desktop "Test services" panel.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rigel_capture::oidc::{DEFAULT_OIDC_TOML, OidcConfig};
use rigel_capture::services::{
    Addrs, Control, HandlerFactory, OIDC_FILE, RunningState, SERVICES_FILE, Service,
    ServicesConfig, oidc_key_file,
};
use rigel_capture::{Capture, CaptureHandler};
use serde_json::json;

#[derive(clap::Args)]
pub struct ServicesArgs {
    #[command(subcommand)]
    cmd: ServicesCmd,
}

#[derive(clap::Subcommand)]
enum ServicesCmd {
    /// Start the enabled services in the background (or `--foreground`) and print
    /// what to set in the app under test.
    Up(UpArgs),
    /// Stop the services started by `up`.
    Down(ProjectArg),
    /// Show which services run, where, and the `.env` block.
    Status(StatusArgs),
    /// Write `services/services.toml` and `services/oidc.toml` with defaults (kept if present).
    Init(ProjectArg),
}

#[derive(clap::Args)]
struct ProjectArg {
    /// Project folder (or any folder inside it).
    #[arg(long, value_name = "DIR", default_value = ".")]
    project: PathBuf,
}

#[derive(clap::Args)]
struct UpArgs {
    #[command(flatten)]
    project: ProjectArg,
    /// Start only these services (comma-separated: mail, sms, webhooks, oidc, mock).
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    only: Vec<String>,
    /// Stay in the terminal until Ctrl-C (or `rigel services down`).
    #[arg(long)]
    foreground: bool,
}

#[derive(clap::Args)]
struct StatusArgs {
    #[command(flatten)]
    project: ProjectArg,
    /// Machine-readable output.
    #[arg(long)]
    json: bool,
}

/// The project root above `dir` (or `dir` itself when it is in no project).
pub fn project_root(dir: &Path) -> PathBuf {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    rigel_model::project::find_project(&dir).unwrap_or(dir)
}

/// The project's signing-key file in the per-user config folder.
fn key_file(root: &Path) -> Option<PathBuf> {
    let config = rigel_workspace::default_trust_file()?
        .parent()?
        .to_path_buf();
    let scope = rigel_model::project::load_project(root)
        .ok()
        .map(|m| m.id)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| rigel_model::project::path_scope(root));
    Some(oidc_key_file(&config, &scope))
}

/// A running `rigel services up` for the project of `dir`, if it answers.
pub fn attach(dir: &Path) -> Option<RunningState> {
    let st = RunningState::load(&project_root(dir))?;
    st.alive().then_some(st)
}

/// Run values for a run attached to `st` (the same names `rigel run --capture` sets).
pub fn run_values(st: &RunningState, run_id: &str) -> Vec<(String, String)> {
    let mut v = vec![("rigel_run_id".to_owned(), run_id.to_owned())];
    if let Some(a) = st.addrs.smtp {
        v.push(("rigel_smtp_host".into(), a.ip().to_string()));
        v.push(("rigel_smtp_port".into(), a.port().to_string()));
    }
    if let Some(a) = st.addrs.http {
        v.push(("rigel_http_base".into(), format!("http://{a}")));
    }
    if let Some(a) = st.addrs.oidc {
        v.push(("rigel_oidc_base".into(), format!("http://{a}")));
    }
    if let Some(a) = st.addrs.mock {
        v.push(("rigel_mock_base".into(), format!("http://{a}")));
    }
    v
}

fn parse_only(list: &[String]) -> Result<Vec<Service>> {
    list.iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            Service::parse(s).with_context(|| {
                format!("unknown service {s:?} (one of: mail, sms, webhooks, oidc, mock)")
            })
        })
        .collect()
}

pub async fn run(args: ServicesArgs, json: bool) -> Result<bool> {
    match args.cmd {
        ServicesCmd::Up(a) if a.foreground => foreground(a).await,
        ServicesCmd::Up(a) => background(a, json).await,
        ServicesCmd::Down(a) => down(&project_root(&a.project)),
        ServicesCmd::Status(a) => status(&project_root(&a.project.project), a.json || json),
        ServicesCmd::Init(a) => init(&project_root(&a.project)),
    }
}

fn load(root: &Path, only: &[String]) -> Result<ServicesConfig> {
    let mut cfg = ServicesConfig::load(root).map_err(anyhow::Error::msg)?;
    let only = parse_only(only)?;
    if !only.is_empty() {
        for s in &only {
            cfg.set_enabled(*s, true);
        }
        cfg.restrict(&only);
    }
    Ok(cfg)
}

fn oidc_config(root: &Path, cfg: &ServicesConfig) -> Option<OidcConfig> {
    cfg.oidc
        .enabled
        .then(|| OidcConfig::load(&root.join(OIDC_FILE)).ok())
        .flatten()
}

fn print_env(cfg: &ServicesConfig, addrs: &Addrs, root: &Path) {
    print!("{}", cfg.env_block(addrs, oidc_config(root, cfg).as_ref()));
}

async fn foreground(a: UpArgs) -> Result<bool> {
    let root = project_root(&a.project.project);
    if let Some(st) = attach(&root) {
        bail!(
            "services are already running for {} (pid {}); `rigel services down` first",
            root.display(),
            st.pid
        );
    }
    let cfg = load(&root, &a.only)?;
    let opts = cfg
        .capture_options(&root, key_file(&root))
        .map_err(anyhow::Error::msg)?;
    let cap = Capture::start(opts).await?;
    let mock = if cfg.mock.enabled {
        let src = cfg
            .mock_source(&root)
            .context("[mock] is on but has no `collection` in services/services.toml")?;
        Some(crate::cmd_mock::start_for_run(&src, cfg.mock.port, &[]).await?)
    } else {
        None
    };
    let addrs = Addrs {
        smtp: cap.smtp_addr,
        http: cap.http_addr,
        oidc: cap.oidc_addr,
        mock: mock.as_ref().map(|m| m.addr),
    };
    let store = cap.store.clone();
    let idp = cap.oidc.clone();
    let mock_handler = mock.as_ref().map(|m| m.handler.clone());
    let factory: HandlerFactory = Arc::new(move |run_id| {
        let capture: Arc<dyn rigel_script::CaptureService> =
            Arc::new(CaptureHandler::new(store.clone(), run_id).with_oidc(idp.clone()));
        Arc::new(crate::cmd_mock::Composite {
            mock: mock_handler.clone(),
            capture: Some(capture),
        })
    });
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let control = Control::start(
        factory,
        json!({ "project": root, "addrs": addrs }),
        shutdown.clone(),
    )
    .await?;
    let state = RunningState {
        pid: std::process::id(),
        control: control.addr,
        token: control.token.clone(),
        addrs: addrs.clone(),
        started_ms: rigel_capture::store::now_ms(),
    };
    state
        .save(&root)
        .with_context(|| format!("writing {}", RunningState::path(&root).display()))?;
    eprintln!(
        "services: up for {} (Ctrl-C or `rigel services down` to stop)",
        root.display()
    );
    print_env(&cfg, &addrs, &root);
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = shutdown.notified() => {}
    }
    RunningState::remove(&root);
    drop(control);
    drop(mock);
    drop(cap);
    eprintln!("services: stopped");
    Ok(true)
}

async fn background(a: UpArgs, json: bool) -> Result<bool> {
    let root = project_root(&a.project.project);
    if let Some(st) = attach(&root) {
        eprintln!("services: already running (pid {})", st.pid);
        let cfg = ServicesConfig::load(&root).map_err(anyhow::Error::msg)?;
        print_env(&cfg, &st.addrs, &root);
        return Ok(true);
    }
    // Validate before spawning, so mistakes show here and not in a log file.
    let cfg = load(&root, &a.only)?;
    cfg.capture_options(&root, None)
        .map_err(anyhow::Error::msg)?;
    RunningState::remove(&root);
    let log_path = root.join(".rigel/services.log");
    if let Some(d) = log_path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let log = std::fs::File::create(&log_path)
        .with_context(|| format!("creating {}", log_path.display()))?;
    let exe = std::env::current_exe().context("finding the rigel executable")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("services")
        .arg("up")
        .arg("--foreground")
        .arg("--project")
        .arg(&root);
    if !a.only.is_empty() {
        cmd.arg("--only").arg(a.only.join(","));
    }
    // Windows children inherit every inheritable handle, so the background process would
    // hold this process's stdout/stderr pipes open: a script, CI step or test reading
    // `rigel services up` would then wait until `services down`.
    #[cfg(windows)]
    keep_std_handles_from_children();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .context("starting the services process")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(st) = RunningState::load(&root)
            && st.alive()
        {
            if json {
                println!(
                    "{}",
                    json!({ "pid": st.pid, "addrs": st.addrs, "env": cfg.env_vars(&st.addrs, oidc_config(&root, &cfg).as_ref()).iter().map(|e| (e.key.clone(), e.value.clone())).collect::<std::collections::BTreeMap<_, _>>() })
                );
            } else {
                eprintln!(
                    "services: up (pid {}); log in {}",
                    st.pid,
                    log_path.display()
                );
                print_env(&cfg, &st.addrs, &root);
            }
            return Ok(true);
        }
        if let Ok(Some(code)) = child.try_wait() {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            bail!("services failed to start ({code}):\n{}", log.trim());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            bail!(
                "services did not start within 20 s (see {})",
                log_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Mark this process's stdin, stdout and stderr not inheritable. `Stdio::inherit` still
/// works afterwards (std duplicates the handle for the child).
#[cfg(windows)]
fn keep_std_handles_from_children() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle returns this process's own handle (or null/invalid, skipped);
        // SetHandleInformation only clears its inherit flag.
        unsafe {
            let h = GetStdHandle(id);
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn down(root: &Path) -> Result<bool> {
    let Some(st) = RunningState::load(root) else {
        eprintln!("services: not running");
        return Ok(true);
    };
    if st
        .request("POST", "/shutdown", &json!({}), Duration::from_secs(5))
        .is_err()
    {
        RunningState::remove(root);
        eprintln!("services: not running (removed a stale state file)");
        return Ok(true);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while RunningState::path(root).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if RunningState::path(root).exists() {
        bail!("services (pid {}) did not stop within 10 s", st.pid);
    }
    eprintln!("services: stopped");
    Ok(true)
}

fn status(root: &Path, json: bool) -> Result<bool> {
    let cfg = ServicesConfig::load(root).map_err(anyhow::Error::msg)?;
    let running = RunningState::load(root).filter(RunningState::alive);
    let addrs = running
        .as_ref()
        .map_or_else(|| cfg.planned(), |s| s.addrs.clone());
    let addr_of = |s: Service| match s {
        Service::Mail => addrs.smtp,
        Service::Sms | Service::Webhooks => addrs.http,
        Service::Oidc => addrs.oidc,
        Service::Mock => addrs.mock,
    };
    if json {
        let services: Vec<_> = Service::ALL
            .iter()
            .map(|s| {
                json!({
                    "service": s.key(),
                    "enabled": cfg.enabled(*s),
                    "address": addr_of(*s),
                    "running": running.is_some() && addr_of(*s).is_some(),
                })
            })
            .collect();
        let env: std::collections::BTreeMap<_, _> = cfg
            .env_vars(&addrs, oidc_config(root, &cfg).as_ref())
            .into_iter()
            .map(|e| (e.key, e.value))
            .collect();
        println!(
            "{}",
            json!({ "running": running.is_some(), "pid": running.as_ref().map(|s| s.pid), "services": services, "env": env })
        );
        return Ok(true);
    }
    match &running {
        Some(s) => println!("running (pid {}) for {}", s.pid, root.display()),
        None => println!("not running (`rigel services up` would start the enabled ones)"),
    }
    for s in Service::ALL {
        let state = match (cfg.enabled(s), running.is_some() && addr_of(s).is_some()) {
            (_, true) => "up",
            (true, false) => "off (not started)",
            (false, false) => "disabled",
        };
        let addr = addr_of(s).map_or_else(|| "-".to_owned(), |a| a.to_string());
        println!("  {:<13} {:<18} {addr}", s.title(), state);
    }
    println!();
    print_env(&cfg, &addrs, root);
    Ok(true)
}

fn init(root: &Path) -> Result<bool> {
    let services = root.join(SERVICES_FILE);
    if services.exists() {
        eprintln!("kept {}", services.display());
    } else {
        ServicesConfig::default()
            .save(root)
            .map_err(anyhow::Error::msg)?;
        eprintln!("wrote {}", services.display());
    }
    let oidc = root.join(OIDC_FILE);
    if oidc.exists() {
        eprintln!("kept {}", oidc.display());
    } else {
        std::fs::write(&oidc, DEFAULT_OIDC_TOML)
            .with_context(|| format!("writing {}", oidc.display()))?;
        eprintln!("wrote {}", oidc.display());
    }
    Ok(true)
}
