//! `rigel mock`: serve a collection's saved examples (or an OpenAPI spec's
//! examples) over HTTP; `rigel mock record` fills a collection with examples
//! recorded from the real API.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_model::fs::{load_collection, load_environment, save_request};
use rigel_model::{Collection, Environment};

/// Arguments of `rigel mock`.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct MockArgs {
    #[command(subcommand)]
    command: Option<MockCommand>,
    /// Collection directory (omit it to serve `--spec` or `--from` directly).
    #[arg(required_unless_present_any = ["spec", "from"], conflicts_with = "from")]
    collection: Option<PathBuf>,
    /// Mock straight from a file, format detected: OpenAPI (YAML/JSON), Postman v2.0/v2.1,
    /// HAR, any other importable format, or a Rigel collection directory. Requests without
    /// a saved response answer a generated 200 (listed on start).
    #[arg(long, value_name = "FILE|DIR", conflicts_with = "spec")]
    from: Option<PathBuf>,
    /// OpenAPI 3.x / Swagger 2.0 file. Without a collection, serve its response examples
    /// (or bodies generated from the schemas) at the spec's paths.
    #[arg(long, value_name = "FILE")]
    spec: Option<PathBuf>,
    /// Check every request against `--spec` (or an OpenAPI `--from`): parameters,
    /// required body, JSON body schema; mismatches get `400 application/problem+json`.
    #[arg(long)]
    validate: bool,
    /// Port to listen on (0 picks a free one).
    #[arg(long, default_value_t = 3000)]
    port: u16,
    /// Address to bind; loopback by default, pass 0.0.0.0 to expose it.
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,
    /// Misbehave on matching requests: `[METHOD ]PATH=KIND[:ARG][@N]` with KIND one of
    /// `latency:MS`, `status:CODE`, `drop`, `slow:MS`, `garbage`; `@N` limits it to the
    /// first N matching requests (repeatable).
    #[arg(long, value_name = "RULE")]
    fault: Vec<String>,
    /// Print every request as it arrives, with the route it matched and any fault.
    #[arg(long)]
    log: bool,
}

/// Parse `--fault` rules.
pub fn parse_faults(specs: &[String]) -> Result<Vec<rigel_mock::FaultRule>> {
    specs
        .iter()
        .map(|s| rigel_mock::FaultRule::parse(s).map_err(anyhow::Error::msg))
        .collect()
}

/// A mock running for the length of a `rigel run`; dropping it stops the server.
pub struct RunMock {
    /// Where it listens.
    pub addr: SocketAddr,
    /// Script backend for `pm.mock.*`.
    pub handler: std::sync::Arc<rigel_mock::MockHandler>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RunMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve the examples of the collection in `dir` on loopback `port` (0 picks one).
pub async fn start_for_run(dir: &std::path::Path, port: u16, faults: &[String]) -> Result<RunMock> {
    let collection = load_collection(dir)?;
    let mock = rigel_mock::Mock::new(&collection, dir);
    if mock.is_empty() {
        eprintln!(
            "warning: --mock {}: no saved examples; every request will 404",
            dir.display()
        );
    }
    let traffic = mock.traffic();
    for rule in parse_faults(faults)? {
        traffic.add_fault(rule);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let addr = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let task = tokio::spawn(async move {
        let _ = rigel_mock::serve(mock, addr, |a| {
            let _ = tx.send(a);
        })
        .await;
    });
    let addr = rx.await.context("mock server failed to start")?;
    Ok(RunMock {
        addr,
        handler: std::sync::Arc::new(rigel_mock::MockHandler::new(traffic)),
        task,
    })
}

/// Routes `pm.mock` calls to the mock and everything else to the capture servers.
#[derive(Debug)]
pub struct Composite {
    /// The run's mock, if `--mock` was given.
    pub mock: Option<std::sync::Arc<rigel_mock::MockHandler>>,
    /// The capture servers, if `--capture` was given.
    pub capture: Option<std::sync::Arc<dyn rigel_script::CaptureService>>,
}

impl rigel_script::CaptureService for Composite {
    fn call(
        &self,
        arg: serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        if rigel_mock::MockHandler::is_mock_call(&arg) {
            return match &self.mock {
                Some(m) => m.call(arg, timeout),
                None => Err("pm.mock is not enabled (use `rigel run --mock <dir>`)".into()),
            };
        }
        match &self.capture {
            Some(c) => c.call(arg, timeout),
            None => Err("capture servers are not enabled (use `rigel run --capture`)".into()),
        }
    }
}

/// `rigel mock` subcommands.
#[derive(Subcommand)]
enum MockCommand {
    /// Send a collection once against the real API and save each response as an
    /// example on its request (credentials and detected secrets are redacted).
    Record(RecordArgs),
}

/// Arguments of `rigel mock record`.
#[derive(Args)]
struct RecordArgs {
    /// Collection directory.
    collection: PathBuf,
    /// Environment name or file. Secret values come from `RIGEL_SECRET_<KEY>`.
    #[arg(short = 'e', long = "environment")]
    environment: Option<String>,
    /// Override an environment variable (`KEY=VALUE`, repeatable).
    #[arg(long = "env-var", value_name = "KEY=VALUE")]
    env_vars: Vec<String>,
    /// Record only this folder or request.
    #[arg(long)]
    folder: Option<String>,
    /// Show what would be recorded without writing any file.
    #[arg(long)]
    dry_run: bool,
    /// Trust this collection for this recording only (also: RIGEL_TRUST=1).
    /// Untrusted collections record without scripts, request-level proxy/TLS
    /// overrides or file reads.
    #[arg(long)]
    trust: bool,
    #[command(flatten)]
    policy: crate::cmd_policy::PolicyOpts,
}

/// Load what `rigel mock` serves, and the spec to validate against (if any).
fn load_source(args: &MockArgs) -> Result<(Collection, PathBuf, Option<PathBuf>)> {
    if let Some(from) = &args.from {
        let src = rigel_mock::source::load(from).map_err(anyhow::Error::msg)?;
        eprintln!("{}: {}", src.kind.label(), from.display());
        for w in &src.warnings {
            eprintln!("warning: {w}");
        }
        for g in &src.generated {
            eprintln!("no saved response, generated 200: {g}");
        }
        let spec = (src.kind == rigel_mock::source::Kind::OpenApi).then(|| from.clone());
        return Ok((src.collection, src.root, spec));
    }
    if let Some(dir) = &args.collection {
        return Ok((load_collection(dir)?, dir.clone(), args.spec.clone()));
    }
    let Some(spec) = &args.spec else {
        bail!("give a collection directory, --spec <file> or --from <file>");
    };
    let imported = rigel_import::openapi::OpenApiImporter
        .import_file(spec)
        .with_context(|| format!("reading {}", spec.display()))?;
    for w in &imported.warnings {
        eprintln!("warning: {w}");
    }
    let root = spec.parent().unwrap_or(Path::new(".")).to_path_buf();
    Ok((imported.collection, root, Some(spec.clone())))
}

/// The route table, one line per example.
fn print_routes(routes: &[rigel_mock::RouteInfo]) {
    let w = routes
        .iter()
        .map(|r| r.path.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let e = routes
        .iter()
        .map(|r| r.example.len())
        .max()
        .unwrap_or(7)
        .max(7);
    println!("{:<7} {:<w$} {:<e$} STATUS", "METHOD", "PATH", "EXAMPLE");
    for r in routes {
        println!(
            "{:<7} {:<w$} {:<e$} {}",
            r.method, r.path, r.example, r.status
        );
    }
}

/// Run the mock server until interrupted, or record examples.
pub async fn run(args: MockArgs, json: bool) -> Result<bool> {
    if let Some(MockCommand::Record(r)) = args.command {
        return record(r, json).await;
    }
    let (collection, root, spec) = load_source(&args)?;
    let mut mock = rigel_mock::Mock::new(&collection, &root);
    if mock.is_empty() {
        eprintln!("warning: no saved examples to serve; every request will 404");
    }
    if args.validate {
        let Some(spec) = &spec else {
            bail!("--validate needs an OpenAPI spec: --spec <file> or --from <openapi file>");
        };
        let checker = crate::cmd_spec::load_contract(spec)?;
        mock = mock.with_validator(rigel_mock::RequestValidator::new(checker));
        eprintln!("validating requests against {}", spec.display());
    }
    if !json {
        print_routes(&mock.routes());
    }
    let n = mock.len();
    let traffic = mock.traffic();
    for rule in parse_faults(&args.fault)? {
        eprintln!("fault: {}", rule.describe());
        traffic.add_fault(rule);
    }
    if args.log {
        tokio::spawn(async move {
            let mut seen = 0;
            loop {
                for c in traffic.calls_after(seen) {
                    seen = c.seq;
                    let fault = c
                        .fault
                        .as_deref()
                        .map_or(String::new(), |f| format!("  [{f}]"));
                    let route = c.matched.as_deref().unwrap_or("no match");
                    eprintln!("{} -> {} ({route}){fault}", c.label(), c.status);
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });
    }
    rigel_mock::serve(mock, SocketAddr::new(args.host, args.port), |addr| {
        eprintln!("mocking {n} example(s) on http://{addr}");
    })
    .await
    .context("mock server failed")?;
    Ok(true)
}

/// The environment named `sel` in `collection`, or the file at `sel`.
fn pick_environment(collection: &Collection, sel: &str) -> Result<Environment> {
    let as_path = Path::new(sel);
    if as_path.is_file() {
        return Ok(load_environment(as_path)?);
    }
    match collection.environment(sel) {
        Some(e) => Ok(e.clone()),
        None => {
            let names: Vec<&str> = collection
                .environments
                .iter()
                .map(|e| e.name.as_str())
                .collect();
            bail!(
                "no environment named {sel:?} (available: {})",
                names.join(", ")
            )
        }
    }
}

/// `rigel mock record`: run once, save the responses as examples.
async fn record(args: RecordArgs, json: bool) -> Result<bool> {
    let dir = &args.collection;
    let mut collection = load_collection(dir)?;
    crate::check_folder_exists(&collection, args.folder.as_deref())?;
    let environment = args
        .environment
        .as_deref()
        .map(|sel| pick_environment(&collection, sel))
        .transpose()?;
    // Secrets never live in files: take them from RIGEL_SECRET_<KEY>, as `rigel run` does.
    let mut overrides = rigel_script::VarMap::new();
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
    let mut collection_overrides = rigel_script::VarMap::new();
    for v in collection
        .meta
        .variables
        .iter()
        .filter(|v| v.secret && v.value.is_empty())
    {
        if let Ok(val) = std::env::var(crate::secret_env_name(&v.key)) {
            collection_overrides.insert(v.key.clone(), val);
        }
    }
    overrides.extend(crate::parse_kv(&args.env_vars)?);
    let secret_resolver = crate::cmd_secrets::resolver_for(&collection, environment.as_ref())?;
    let trust = crate::cmd_trust::decide(dir, args.trust);
    if trust == rigel_engine::Trust::Restricted && !json {
        eprintln!("warning: {}", crate::cmd_trust::notice(dir));
    }
    let policy = crate::cmd_policy::load(&args.policy, dir)?.map(Arc::new);
    let guard = policy.as_ref().map(|p| {
        crate::cmd_policy::guard(
            p,
            environment.as_ref().map(|e| e.name.as_str()),
            &collection.meta.name,
            args.policy.policy_approve,
        ) as Arc<dyn rigel_engine::single::SendGuard>
    });
    let opts = rigel_engine::RunOptions {
        environment,
        environment_overrides: overrides,
        collection_overrides,
        only: args.folder.clone(),
        base_dir: dir.clone(),
        secret_resolver: secret_resolver.map(|r| r as Arc<dyn rigel_engine::SecretResolver>),
        trust,
        guard,
        ..Default::default()
    };
    let runner = rigel_engine::Runner::default();
    let out = rigel_mock::record::record(&runner, &collection, opts).await;
    let changed = rigel_mock::record::apply(&mut collection, &out.recorded);
    if !args.dry_run {
        for (_, item) in collection.flatten() {
            if changed.contains(&item.path) {
                save_request(&dir.join(&item.path), &item.request)?;
            }
        }
    }
    let complete = out.warnings.is_empty() && !out.recorded.is_empty();
    if json {
        let v = serde_json::json!({
            "recorded": out.recorded.iter().map(|r| serde_json::json!({
                "path": r.path,
                "request": r.request,
                "example": r.example.name,
                "status": r.example.status,
            })).collect::<Vec<_>>(),
            "warnings": out.warnings,
            "written": !args.dry_run,
        });
        println!("{v}");
        return Ok(complete);
    }
    for r in &out.recorded {
        println!("recorded  {} -> {}", r.request, r.example.status);
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    let verb = if args.dry_run { "would save" } else { "saved" };
    println!(
        "{verb} {} example(s) in {} request file(s); serve them with `rigel mock {}`",
        out.recorded.len(),
        changed.len(),
        dir.display()
    );
    Ok(complete)
}
