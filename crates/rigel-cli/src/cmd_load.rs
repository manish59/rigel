//! `rigel load`: performance / load testing on the normal send path.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use rigel_engine::load::{self, LoadSpec, report};
use rigel_engine::{HttpClient, RunOptions, Runner};
use rigel_model::fs::{load_collection, load_environment};
use rigel_model::load::{Executor, LoadProfile, Stage, ThresholdSpec};
use rigel_script::{Engines, Limits, VarMap};

use crate::cmd_policy::PolicyOpts;

/// Arguments of `rigel load`.
#[derive(Args)]
pub struct LoadArgs {
    /// Collection directory.
    collection: PathBuf,
    /// Saved profile (`load/<name>.load.toml`) by name or file path.
    #[arg(long)]
    profile: Option<String>,
    /// Load only this request (path or name).
    #[arg(long, conflicts_with = "folder")]
    request: Option<String>,
    /// Load this folder (path or name) as a user journey.
    #[arg(long)]
    folder: Option<String>,
    /// Environment name or file.
    #[arg(short = 'e', long = "environment")]
    environment: Option<String>,
    /// Virtual users (closed model).
    #[arg(long)]
    vus: Option<u32>,
    /// Run length (`30s`, `2m`).
    #[arg(long)]
    duration: Option<String>,
    /// Total journeys shared by the virtual users (instead of a duration).
    #[arg(long)]
    iterations: Option<u32>,
    /// Open model: journeys per second (`200` or `200/s`).
    #[arg(long)]
    rate: Option<String>,
    /// Most journeys in flight under `--rate`.
    #[arg(long)]
    max_vus: Option<u32>,
    /// Ramp stage `DURATION:TARGET`, repeatable (`--stage 30s:50 --stage 1m:50`).
    #[arg(long = "stage")]
    stages: Vec<String>,
    /// Think time after each journey and between requests: `250ms` or `100ms-1s`.
    #[arg(long)]
    think: Option<String>,
    /// Pass/fail rule, repeatable (`p95<300ms`, `error_rate<1%`, `rps>100`).
    #[arg(long = "threshold")]
    thresholds: Vec<String>,
    /// Stop the run as soon as any `--threshold` fails.
    #[arg(long)]
    abort_on_fail: bool,
    /// Per-user data rows (CSV or JSON).
    #[arg(long)]
    data: Option<PathBuf>,
    /// Seed for faker and think time (reproducible runs).
    #[arg(long)]
    seed: Option<u64>,
    /// Request timeout in milliseconds.
    #[arg(long)]
    timeout_request: Option<u64>,
    /// Worker threads sharing the load (default: one per CPU core).
    #[arg(long)]
    workers: Option<u32>,
    /// Override an environment variable, `KEY=VALUE`, repeatable.
    #[arg(long = "env-var")]
    env_vars: Vec<String>,
    /// Confirm load against non-local hosts.
    #[arg(short = 'y', long)]
    yes: bool,
    /// Trust this collection for this run (scripts run).
    #[arg(long)]
    trust: bool,
    /// Write the JSON report here.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Write the self-contained HTML report here.
    #[arg(long)]
    html: Option<PathBuf>,
    /// Validate and print the plan without sending anything.
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    policy: PolicyOpts,
}

fn find_profile(dir: &Path, sel: &str) -> Result<LoadProfile> {
    let as_path = Path::new(sel);
    if as_path.is_file() {
        return Ok(rigel_model::load::load_profile(as_path)?);
    }
    // A file named after the selector is loaded directly so a parse error surfaces.
    let file = format!("{sel}.load.toml");
    let files = rigel_model::load::profile_files(dir);
    if let Some(p) = files
        .iter()
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy() == file))
    {
        return Ok(rigel_model::load::load_profile(p)?);
    }
    let mut broken = Vec::new();
    for p in &files {
        match rigel_model::load::load_profile(p) {
            Ok(c) if c.name == sel || c.slug() == sel => return Ok(c),
            Ok(_) => {}
            Err(e) => broken.push(e.to_string()),
        }
    }
    let mut msg = format!("no load profile {sel:?} in {}/load", dir.display());
    for b in broken {
        msg.push_str(&format!("\n  unreadable profile: {b}"));
    }
    bail!(msg)
}

fn apply_flags(p: &mut LoadProfile, a: &LoadArgs) -> Result<()> {
    if let Some(t) = a.request.as_ref().or(a.folder.as_ref()) {
        p.target.path = t.clone();
    }
    if let Some(e) = &a.environment {
        p.environment = Some(e.clone());
    }
    if let Some(v) = a.vus {
        p.vus = v;
    }
    if let Some(d) = &a.duration {
        p.duration = d.clone();
    }
    if let Some(n) = a.iterations {
        p.iterations = n;
        p.executor = Executor::Iterations;
        if a.vus.is_none() && p.vus == LoadProfile::default().vus {
            p.vus = 1;
        }
    }
    if let Some(r) = &a.rate {
        let n = r.trim().trim_end_matches("/s").trim();
        p.rate = n
            .parse()
            .with_context(|| format!("bad --rate {r:?} (use 200 or 200/s)"))?;
        p.executor = Executor::ArrivalRate;
    }
    if let Some(m) = a.max_vus {
        p.max_vus = m;
    }
    if !a.stages.is_empty() {
        p.stages = a
            .stages
            .iter()
            .map(|s| {
                let (d, t) = s
                    .rsplit_once(':')
                    .with_context(|| format!("bad --stage {s:?} (use 30s:50)"))?;
                Ok(Stage {
                    duration: d.to_owned(),
                    target: t
                        .trim()
                        .parse()
                        .with_context(|| format!("bad --stage target in {s:?}"))?,
                })
            })
            .collect::<Result<_>>()?;
    }
    if let Some(t) = &a.think {
        p.think = t.clone();
    }
    for t in &a.thresholds {
        p.thresholds.push(ThresholdSpec {
            expr: t.clone(),
            abort: a.abort_on_fail,
        });
    }
    if a.abort_on_fail {
        p.thresholds.iter_mut().for_each(|t| t.abort = true);
    }
    if let Some(d) = &a.data {
        p.data_file = Some(d.display().to_string());
    }
    if let Some(s) = a.seed {
        p.seed = Some(s.min(rigel_engine::runner::MAX_SEED));
    }
    if let Some(t) = a.timeout_request {
        p.timeout_ms = t;
    }
    if let Some(w) = a.workers {
        p.workers = w;
    }
    Ok(())
}

/// Run `rigel load`; the result is whether every threshold held.
pub async fn run(args: LoadArgs, json: bool) -> Result<bool> {
    let dir = args.collection.clone();
    let collection = load_collection(&dir)?;
    let mut profile = match &args.profile {
        Some(sel) => find_profile(&dir, sel)?,
        None => LoadProfile::default(),
    };
    apply_flags(&mut profile, &args)?;
    // Unnamed (ad-hoc) runs are labelled by the collection; output already
    // says "load test", so the name must not repeat it.
    if profile.name.is_empty() {
        profile.name = collection.meta.name.clone();
    }

    let environment = match &profile.environment {
        None => None,
        Some(sel) => {
            let p = Path::new(sel);
            if p.is_file() {
                Some(load_environment(p)?)
            } else {
                match collection.environment(sel).cloned() {
                    Some(e) => Some(e),
                    None => bail!("no environment named {sel:?}"),
                }
            }
        }
    };

    // Secrets come from RIGEL_SECRET_<KEY>, never from files.
    let mut overrides = VarMap::new();
    if let Some(env) = &environment {
        for v in env
            .variables
            .iter()
            .filter(|v| v.secret && v.value.is_empty())
        {
            if let Ok(val) = std::env::var(crate::secret_env_name(&v.key)) {
                overrides.insert(v.key.clone(), val);
            }
        }
    }
    overrides.extend(crate::parse_kv(&args.env_vars)?);

    let data = match &profile.data_file {
        Some(f) => {
            let p = Path::new(f);
            let p = if p.is_absolute() || p.is_file() {
                p.to_path_buf()
            } else {
                dir.join(p)
            };
            crate::load_data(&p)?
        }
        None => vec![],
    };

    let trust = crate::cmd_trust::decide(&dir, args.trust);
    if trust == rigel_engine::Trust::Restricted && !json {
        eprintln!("warning: {}", crate::cmd_trust::notice(&dir));
    }
    let secret_resolver = crate::cmd_secrets::resolver_for(environment.as_ref())?;

    // Workspace policy: the same guard `rigel run` uses, on every send.
    let env_name = environment.as_ref().map(|e| e.name.clone());
    let policy = crate::cmd_policy::load(&args.policy, &dir)?.map(Arc::new);
    let mut guard = None;
    let mut limits = rigel_policy::Limits::default();
    if let Some(p) = &policy {
        limits = p.limits(env_name.as_deref(), Some(&collection.meta.name));
        guard = Some(crate::cmd_policy::guard(
            p,
            env_name.as_deref(),
            &collection.meta.name,
            args.policy.policy_approve,
        ) as Arc<dyn rigel_engine::single::SendGuard>);
    }

    let options = RunOptions {
        environment,
        environment_overrides: overrides,
        base_dir: dir.clone(),
        script_limits: Limits {
            timeout: Duration::from_secs(10),
            ..Default::default()
        },
        guard,
        trust,
        secret_resolver: secret_resolver.map(|r| r as Arc<dyn rigel_engine::SecretResolver>),
        protocols: Some(Arc::new(rigel_assure::protocols::Protocols)),
        ..RunOptions::default()
    };

    let pre = load::preflight(&collection, &options, &profile).map_err(anyhow::Error::msg)?;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let workers = profile.effective_workers(cores);
    if args.dry_run {
        println!(
            "plan: {} request(s), executor {:?}, peak {}, {} worker thread(s) against {}",
            pre.requests,
            profile.executor,
            pre.peak,
            workers,
            pre.hosts.join(", ")
        );
        if !pre.needs_confirmation.is_empty() {
            println!(
                "non-local host(s) need --yes: {}",
                pre.needs_confirmation.join(", ")
            );
        }
        return Ok(true);
    }
    if !pre.needs_confirmation.is_empty() && !args.yes {
        bail!(
            "refusing to load test non-local host(s): {}\n  peak {} {}; pass --yes to confirm, or add the host to `allow_hosts` in the profile",
            pre.needs_confirmation.join(", "),
            pre.peak,
            if profile.executor == Executor::ArrivalRate {
                "iterations/s"
            } else {
                "virtual users"
            }
        );
    }

    let timeout = match limits.max_timeout_ms {
        Some(m) => profile.timeout_ms.min(m),
        None => profile.timeout_ms,
    };
    let http = HttpClient::new(Some(Duration::from_millis(timeout)));
    if let Some(b) = limits.max_response_bytes {
        http.set_max_response_bytes(b);
    }
    let runner = Runner::new(http, Engines::default());

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let c = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                c.store(true, Ordering::SeqCst);
            }
        });
    }

    let tty = std::io::stderr().is_terminal();
    let mut last_line = std::time::Instant::now() - Duration::from_secs(10);
    let spec = LoadSpec {
        collection: Arc::new(collection),
        runner,
        options,
        profile: profile.clone(),
        data,
        confirmed: args.yes,
        cancel,
    };
    if !json {
        eprintln!(
            "load test: {} against {} ({:?}, peak {}, {} worker thread(s))",
            profile.name,
            pre.hosts.join(", "),
            profile.executor,
            pre.peak,
            workers
        );
    }
    let rep = load::run(spec, |s| {
        if json {
            return;
        }
        // The first tick comes before any request finished: all zeros.
        if s.requests == 0 && s.iterations == 0 {
            return;
        }
        if tty {
            eprint!("\r\x1b[2K{}", report::progress_line(s));
        } else if last_line.elapsed() >= Duration::from_secs(5) {
            last_line = std::time::Instant::now();
            eprintln!("{}", report::progress_line(s));
        }
    })
    .await
    .map_err(anyhow::Error::msg)?;
    if tty && !json {
        eprintln!();
    }

    if let Some(p) = &args.out {
        std::fs::write(p, rep.to_json()).with_context(|| format!("writing {}", p.display()))?;
    }
    if let Some(p) = &args.html {
        std::fs::write(p, report::to_html(&rep))
            .with_context(|| format!("writing {}", p.display()))?;
    }
    if json {
        println!("{}", rep.to_json());
    } else {
        println!("{}", report::summary_text(&rep));
    }
    Ok(rep.passed)
}
