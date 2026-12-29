//! `rigel` — run API collections from the terminal and CI.

mod cmd_assure;
mod cmd_bug_report;
mod cmd_capture;
mod cmd_check;
mod cmd_codegen;
mod cmd_db;
mod cmd_env;
mod cmd_export;
mod cmd_git;
mod cmd_grpc;
mod cmd_har;
mod cmd_k8s;
mod cmd_kafka;
mod cmd_load;
mod cmd_mcp;
mod cmd_messaging;
mod cmd_mock;
mod cmd_new;
mod cmd_plugin;
mod cmd_policy;
mod cmd_protocol;
mod cmd_queues;
mod cmd_record;
mod cmd_remote;
mod cmd_runs;
mod cmd_scan;
mod cmd_secrets;
mod cmd_send;
mod cmd_services;
mod cmd_spec;
mod cmd_test;
mod cmd_trust;
mod cmd_update;
mod cmd_validate;
mod cmd_ws;
mod e2e_db;
#[cfg(test)]
mod e2e_publish_tests;
#[cfg(test)]
mod e2e_tests;
mod json_out;
mod matrix;
mod report;
mod report_html;
mod report_md;
mod vcs;

use std::collections::HashSet;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use rigel_engine::{HttpClient, RunOptions, Runner};
use rigel_model::fs::{load_collection, load_environment, save_environment};
use rigel_model::{Environment, Variable};
use rigel_script::{Engines, Limits, VarMap};

#[derive(Parser)]
#[command(
    name = "rigel",
    version,
    about = "Fast, git-friendly API client — command-line runner"
)]
struct Cli {
    /// Print one stable JSON document and use documented exit codes
    /// (0 ok, 1 test failures, 2 usage, 3 network/IO, 4 config). Accepted
    /// anywhere on the command line; `ws`/`sse` keep their own NDJSON `--json`.
    #[arg(long = "json")]
    #[allow(dead_code)] // consumed before parsing by `json_out::take_json_flag`
    json_output: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a collection (or one folder/request of it).
    Run(Box<RunArgs>),
    /// Load-test a request, folder or collection (virtual users, ramps, arrival rate, thresholds).
    Load(Box<cmd_load::LoadArgs>),
    /// List, show, compare and prune stored runs (`.rigel/runs/`).
    Runs(cmd_runs::RunsArgs),
    /// Trust a collection directory so its scripts and network settings are honored.
    Trust(cmd_trust::TrustArgs),
    /// Import a Postman collection, cURL command, … into a new collection directory (into
    /// a project root: its `collections/`), or a Postman data export (many collections)
    /// with `--into <dir>`.
    Import {
        /// File to import (`-` for stdin), or a Bruno collection directory; with
        /// `--into`, a Postman export folder or dump file.
        input: PathBuf,
        /// Directory to write the collection to (not with `--into`).
        #[arg(required_unless_present = "into", conflicts_with = "into")]
        out: Option<PathBuf>,
        /// Bulk import: write one collection folder per collection inside this folder
        /// (a workspace); environments go to the collections that use them.
        #[arg(long, value_name = "DIR")]
        into: Option<PathBuf>,
        /// Input format; auto-detected when omitted.
        #[arg(long)]
        format: Option<String>,
    },
    /// Export a collection as Postman v2.1, HAR or a Postman environment.
    Export(cmd_export::ExportArgs),
    /// Environments: list, copy (keys only by default), check for missing values, select.
    Env(cmd_env::EnvArgs),
    /// Create a new collection: the quick example, empty, or a starter template for one
    /// kind of testing (`--template api-checks`; `--list-templates`).
    New(cmd_new::NewArgs),
    /// Clone a git repo (URL or `owner/repo`) and list the collections in it.
    Clone(vcs::CloneArgs),
    /// Pull upstream changes and show which requests changed.
    Pull(vcs::PullArgs),
    /// Show local changes grouped by collection.
    Status(vcs::StatusArgs),
    /// Commit local changes and push (optionally on a new branch).
    Push(vcs::PushArgs),
    /// gRPC client: list, describe and call methods (reflection or .proto).
    Grpc(cmd_grpc::GrpcArgs),
    /// Kubernetes: profiles, pods, logs, exec, shell, port-forward.
    K8s(cmd_k8s::K8sArgs),
    /// List your GitHub repositories.
    Repos(vcs::ReposArgs),
    /// Connect to a WebSocket (also Socket.IO and GraphQL subscriptions).
    Ws(cmd_ws::WsArgs),
    /// Stream Server-Sent Events.
    Sse(cmd_ws::SseArgs),
    /// Generate a code snippet (curl, Python, Go, …) for a request.
    Codegen(cmd_codegen::CodegenArgs),
    /// Serve collections to AI agents over MCP (stdio, or --http).
    Mcp(cmd_mcp::McpArgs),
    /// Validate governance policy files and explain what they would block.
    Policy(cmd_policy::PolicyArgs),
    /// Run a validation protocol and write its evidence folder (`run`, `sign-step`, `verify`).
    Protocol(cmd_protocol::ProtocolArgs),
    /// Scan a directory for committed secrets (`rigel scan secrets <dir>`).
    Scan(cmd_scan::ScanArgs),
    /// Check a project, collection or file: TOML, unknown keys, connections, SQL params,
    /// variables, script languages and literal secrets, each with file:line and a fix hint.
    Validate(cmd_validate::ValidateArgs),
    /// What a folder, item or collection tests, in plain English (one line per check;
    /// steps that check nothing are flagged).
    Summary(cmd_assure::SummaryArgs),
    /// Check that tests can fail: re-run with deliberate faults (altered response, changed
    /// expected value, skipped step) and report every fault no test noticed.
    Prove(cmd_assure::ProveArgs),
    /// Coverage by service: endpoints (OpenAPI), tables, topics and keys checked, only
    /// called, or never touched by a test.
    Coverage(cmd_assure::CoverageArgs),
    /// Serve a collection's saved examples (or an OpenAPI spec) as a mock HTTP server;
    /// `rigel mock record` saves real responses as examples.
    Mock(cmd_mock::MockArgs),
    /// Lint an OpenAPI/Swagger spec (human, --json or SARIF output).
    Lint(cmd_spec::LintArgs),
    /// Generate a static documentation site from a spec or collection.
    Docs(cmd_spec::DocsArgs),
    /// OpenAPI tooling: `diff` (breaking changes) and `gen-tests`.
    Spec(cmd_spec::SpecArgs),
    /// Kafka: topics, groups, consume, produce, Schema Registry.
    Kafka(Box<cmd_kafka::KafkaArgs>),
    /// Capture mail, webhooks and SMS locally for end-to-end tests.
    Capture(cmd_capture::CaptureArgs),
    /// Record HTTP traffic through a local proxy into a numbered Rigel flow folder.
    Record(cmd_record::RecordArgs),
    /// Test services (mail, SMS, webhooks, fake OIDC provider, mocks): up, down, status.
    Services(cmd_services::ServicesArgs),
    /// MQTT: publish and subscribe.
    Mqtt(Box<cmd_messaging::MqttArgs>),
    /// AMQP 0-9-1 (RabbitMQ): publish and consume.
    Amqp(Box<cmd_messaging::AmqpArgs>),
    /// NATS and JetStream: publish, subscribe, request.
    Nats(Box<cmd_messaging::NatsArgs>),
    /// Redis: pub/sub, streams and arbitrary commands.
    Redis(Box<cmd_queues::RedisArgs>),
    /// Amazon SQS: send, receive, purge.
    Sqs(Box<cmd_queues::SqsArgs>),
    /// Amazon SNS: publish.
    Sns(Box<cmd_queues::SnsArgs>),
    /// Google Cloud Pub/Sub: publish, pull.
    Pubsub(Box<cmd_queues::PubsubArgs>),
    /// Azure Service Bus: send, receive.
    Servicebus(Box<cmd_queues::ServicebusArgs>),
    /// Resolve and verify external secret references (Vault, AWS, Azure, GCP, keychain).
    Secrets(cmd_secrets::SecretsArgs),
    /// Infrastructure checks: DNS, TCP, TLS certificates, HTTP health.
    Check(cmd_check::CheckArgs),
    /// Send one request (curl-like, with collection variables, auth and assertions).
    Send(Box<cmd_send::SendArgs>),
    /// Run code-first test files (`rigel test tests/`) or generated tests (`rigel test auth`).
    Test(cmd_check::TestArgs),
    /// Databases: list connections, run SQL, show the schema.
    Db(cmd_db::DbArgs),
    /// WASM plugins: install, list, grant capabilities, remove.
    Plugin(cmd_plugin::PluginArgs),
    /// Git: request-level diff, merge with per-field conflicts, pull request review.
    Git(cmd_git::GitArgs),
    /// Check for and install signed updates of this binary (`check`, `apply`).
    Update(cmd_update::UpdateArgs),
    /// Print scrubbed diagnostics and a prefilled GitHub issue link (`--open` opens it).
    BugReport(cmd_bug_report::BugReportArgs),
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Reporter {
    Cli,
    Json,
    Junit,
    Markdown,
    Html,
}

#[derive(clap::Args)]
struct RunArgs {
    /// Collection directories (each contains rigel.toml). With several, report
    /// files get the directory name appended (`rigel-report-api.xml`).
    #[arg(default_value = ".")]
    collection: Vec<PathBuf>,
    /// Environment name (from `environments/`) or path to an environment file.
    #[arg(short, long)]
    environment: Option<String>,
    /// Set an environment variable: KEY=VALUE (repeatable).
    #[arg(long = "env-var", value_name = "KEY=VALUE")]
    env_vars: Vec<String>,
    /// Run the collection once per listed value: `NAME=a,b`. Repeat for a matrix
    /// over several variables; results are grouped per combination.
    #[arg(long = "var", value_name = "NAME=A,B")]
    matrix_vars: Vec<String>,
    /// Iteration data file (CSV with a header row, or a JSON array of objects).
    #[arg(short = 'd', long = "iteration-data")]
    data: Option<PathBuf>,
    /// Number of iterations (default: one per data row, or 1).
    #[arg(short = 'n', long = "iteration-count", default_value_t = 0)]
    iterations: u32,
    /// Run only this folder or request (path or name).
    #[arg(long)]
    folder: Option<String>,
    /// Stop on the first failure.
    #[arg(long)]
    bail: bool,
    /// Delay between requests, in milliseconds.
    #[arg(long = "delay-request", value_name = "MS")]
    delay: Option<u64>,
    /// Request timeout, in milliseconds, for requests that set none (default 300000,
    /// five minutes, so a stalled server cannot hang CI; 0 for no timeout).
    #[arg(long = "timeout-request", value_name = "MS")]
    timeout_request: Option<u64>,
    /// Script timeout, in milliseconds.
    #[arg(long = "timeout-script", value_name = "MS", default_value_t = 5000)]
    timeout_script: u64,
    /// Reporters to use (repeatable).
    #[arg(short, long, value_enum, default_values_t = [Reporter::Cli])]
    reporters: Vec<Reporter>,
    /// Where to write the JSON report.
    #[arg(long, value_name = "PATH", default_value = "rigel-report.json")]
    report_json: PathBuf,
    /// Where to write the JUnit XML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-report.xml")]
    report_junit: PathBuf,
    /// Where to write the markdown report (GitHub step summary / PR comment).
    #[arg(long, value_name = "PATH", default_value = "rigel-report.md")]
    report_markdown: PathBuf,
    /// Write the final environment (secrets blanked) to this directory's environments/.
    #[arg(long, value_name = "COLLECTION_DIR")]
    export_environment: Option<PathBuf>,
    /// Allow file uploads from paths outside the collection directory
    /// (absolute paths, `..`). Off by default: a shared collection could
    /// otherwise upload files such as ~/.ssh/id_rsa.
    #[arg(long = "allow-files-outside-collection")]
    allow_files_outside_collection: bool,
    /// Trust this collection for this run only (also: RIGEL_TRUST=1). Untrusted
    /// collections run without scripts, request-level proxy/TLS overrides or file reads.
    #[arg(long)]
    trust: bool,
    /// Allow auth flows that need a person (OAuth 2.0 browser login,
    /// device code). Default: on when stdin is a terminal.
    #[arg(long, overrides_with = "no_interactive")]
    interactive: bool,
    /// Never start browser or device-code logins (CI).
    #[arg(long = "no-interactive")]
    no_interactive: bool,
    /// Where to write the HTML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-report.html")]
    report_html: PathBuf,
    /// Write every request and response of the run to this HAR 1.2 file
    /// (secrets masked, bodies cut to 1 MiB).
    #[arg(long, value_name = "FILE")]
    har: Option<PathBuf>,
    /// Send every request over HTTP/3 (QUIC only: an error if the server does not speak
    /// h3 or UDP is blocked; no fallback to HTTP/1.1 or HTTP/2). Requests with their own
    /// network settings keep them.
    #[arg(long)]
    http3: bool,
    /// Show console output from scripts.
    #[arg(short, long)]
    verbose: bool,
    /// Start the capture servers (SMTP, webhooks, fake Twilio/SNS/FCM) for the duration
    /// of the run and enable `rigel.mail` / `rigel.webhook` / `rigel.sms`. Sets the run values
    /// `rigel_run_id`, `rigel_smtp_host`, `rigel_smtp_port` and `rigel_http_base`.
    #[arg(long)]
    capture: bool,
    #[command(flatten)]
    capture_server: cmd_capture::ServerArgs,
    /// Serve the saved examples of the collection in DIR on loopback for the duration of
    /// the run and enable `rigel.mock.verify` / `rigel.mock.calls` / `rigel.mock.fault`. Sets the
    /// global `rigel_mock_base`.
    #[arg(long, value_name = "DIR")]
    mock: Option<PathBuf>,
    /// Port for `--mock` (0 picks a free one).
    #[arg(long, value_name = "PORT", default_value_t = 0, requires = "mock")]
    mock_port: u16,
    /// Fault rule for `--mock`: `[METHOD ]PATH=KIND[:ARG][@N]` (repeatable); see `rigel mock --help`.
    #[arg(long, value_name = "RULE", requires = "mock")]
    mock_fault: Vec<String>,
    #[command(flatten)]
    e2e: e2e_db::E2eArgs,
    /// Seed for `rigel.faker`, `random.*`, `faker.*` and `{{$guid}}`; rerun with
    /// the seed a report printed to reproduce its data (0..2^53).
    #[arg(long, value_name = "N")]
    seed: Option<u64>,
    /// Retry failed requests up to N times (requests, folders and the
    /// collection can set their own `retry`).
    #[arg(long, value_name = "N")]
    retries: Option<u32>,
    /// Pause between retries, in milliseconds.
    #[arg(long = "retry-delay", value_name = "MS")]
    retry_delay: Option<u64>,
    /// Count failures of `quarantine`-tagged requests like any other.
    #[arg(long = "no-quarantine")]
    no_quarantine: bool,
    /// JS file run once before everything else (run-level setup).
    #[arg(long = "before-all", value_name = "FILE")]
    before_all: Option<PathBuf>,
    /// JS file run once at the very end, even after failures.
    #[arg(long = "after-all", value_name = "FILE")]
    after_all: Option<PathBuf>,
    /// Record timings in `.rigel/history/` to flag slow and flaky requests
    /// (automatic once that directory exists).
    #[arg(long)]
    history: bool,
    /// Run up to N requests at once in folders that opt in (`parallel = true`
    /// in folder.toml; see --parallel-scope), and up to N collections at once
    /// when several are given.
    #[arg(long, value_name = "N")]
    parallel: Option<usize>,
    /// Which folders `--parallel` applies to: only opted-in ones (folder, the
    /// default) or every folder (collection).
    #[arg(long, value_enum, default_value_t = ParallelScope::Folder)]
    parallel_scope: ParallelScope,
    /// Run only shard I of N (1-based) of the requests, split by a stable hash
    /// of the request path, for CI matrices: `--shard 2/4`.
    #[arg(long, value_name = "I/N")]
    shard: Option<String>,
    /// Check every request and response against an OpenAPI/Swagger spec; each
    /// exchange adds a `contract: METHOD /path` test that fails with the JSON
    /// path of every violation.
    #[arg(long, value_name = "SPEC")]
    contract: Option<PathBuf>,
    #[command(flatten)]
    policy: cmd_policy::PolicyOpts,
    #[command(flatten)]
    remote: cmd_remote::RemoteOpts,
    /// Run a saved configuration (`runs/<name>.run.toml`): selection, environment,
    /// data, pacing, overrides, matrix and reporters. Explicit flags win. Implies
    /// `--save-results`.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Store this run under `.rigel/runs/` (summary, JUnit, HTML, snapshot) so it
    /// shows in the desktop app and `rigel runs`.
    #[arg(long)]
    save_results: bool,
    /// With `--config`, do not store the run.
    #[arg(long, conflicts_with_all = ["save_results", "against_baseline"])]
    no_save_results: bool,
    /// Which responses a stored run keeps (status, headers, masked bodies):
    /// off, failures or all. Default: the collection's setting (all).
    #[arg(long, value_name = "MODE", value_parser = parse_response_mode)]
    save_responses: Option<rigel_engine::run_store::responses::ResponseMode>,
    /// Diff this run's responses against the pinned baseline of its
    /// configuration (`rigel runs baseline <run>`) and exit 1 when they differ
    /// beyond the ignore rules in `runs/diff.toml`. Implies --save-results.
    #[arg(long)]
    against_baseline: bool,
    /// From the saved configuration: ordered folder/request selection.
    #[arg(skip)]
    selection: Vec<String>,
    /// From the saved configuration: matrix rows.
    #[arg(skip)]
    matrix: Vec<Vec<(String, String)>>,
    /// From the saved configuration: its name and file, for the record.
    #[arg(skip)]
    saved: Option<(rigel_model::RunConfig, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ParallelScope {
    Folder,
    Collection,
}

fn load_hook(path: &Option<PathBuf>) -> Result<Option<rigel_model::Script>> {
    path.as_ref()
        .map(|p| {
            let code =
                std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
            Ok(rigel_model::Script {
                lang: rigel_model::ScriptLang::Js,
                code,
            })
        })
        .transpose()
}

fn parse_response_mode(
    s: &str,
) -> Result<rigel_engine::run_store::responses::ResponseMode, String> {
    rigel_engine::run_store::responses::ResponseMode::parse(s)
        .ok_or_else(|| format!("{s:?} is not off, failures or all"))
}

fn parse_kv(items: &[String]) -> Result<VarMap> {
    items
        .iter()
        .map(|s| {
            let (k, v) = s
                .split_once('=')
                .with_context(|| format!("expected KEY=VALUE, got {s:?}"))?;
            Ok((k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// Fail when `--folder` names nothing in the collection, listing close matches.
fn check_folder_exists(collection: &rigel_model::Collection, only: Option<&str>) -> Result<()> {
    let Some(sel) = only else { return Ok(()) };
    let flat = collection.flatten();
    let hit = flat.iter().any(|(anc, item)| {
        item.path == sel
            || item.request.name == sel
            || anc.iter().skip(1).any(|f| f.path == sel || f.name == sel)
    });
    if hit {
        return Ok(());
    }
    let low = sel.to_ascii_lowercase();
    let mut near: Vec<String> = flat
        .iter()
        .flat_map(|(anc, _)| anc.iter().skip(1).map(|f| f.path.clone()))
        .filter(|p| {
            let l = p.to_ascii_lowercase();
            l.contains(&low) || low.contains(&l)
        })
        .collect();
    near.sort();
    near.dedup();
    near.truncate(5);
    if near.is_empty() {
        bail!("--folder {sel:?} matches no folder or request in the collection");
    }
    bail!(
        "--folder {sel:?} matches no folder or request in the collection (similar: {})",
        near.join(", ")
    )
}

fn load_data(path: &Path) -> Result<Vec<VarMap>> {
    let rows = load_data_rows(path)?;
    if rows.is_empty() {
        bail!(
            "data file {} has no rows; nothing would run",
            path.display()
        );
    }
    Ok(rows)
}

fn load_data_rows(path: &Path) -> Result<Vec<VarMap>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        let rows: Vec<serde_json::Map<String, serde_json::Value>> = serde_json::from_str(&text)
            .context("iteration data must be a JSON array of objects")?;
        Ok(rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            if let serde_json::Value::String(s) = v {
                                s
                            } else {
                                v.to_string()
                            },
                        )
                    })
                    .collect()
            })
            .collect())
    } else {
        let mut rdr = csv::Reader::from_reader(text.as_bytes());
        let headers = rdr.headers()?.clone();
        rdr.records()
            .map(|r| {
                Ok(headers
                    .iter()
                    .zip(r?.iter())
                    .map(|(h, v)| (h.to_owned(), v.to_owned()))
                    .collect())
            })
            .collect()
    }
}

fn secret_env_name(key: &str) -> String {
    let k: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("RIGEL_SECRET_{k}")
}

/// Report path for one collection: unchanged for a single collection, else
/// `<stem>-<collection dir>.<ext>`.
fn report_path(base: &Path, dir: &Path, multi: bool, suffix: &str) -> PathBuf {
    if !multi && suffix.is_empty() {
        return base.to_owned();
    }
    if !multi {
        let stem = base
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file = match base.extension() {
            Some(e) => format!("{stem}{suffix}.{}", e.to_string_lossy()),
            None => format!("{stem}{suffix}"),
        };
        return base.with_file_name(file);
    }
    let name = std::fs::canonicalize(dir)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "collection".into());
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let file = match base.extension() {
        Some(e) => format!("{stem}-{name}{suffix}.{}", e.to_string_lossy()),
        None => format!("{stem}-{name}{suffix}"),
    };
    base.with_file_name(file)
}

/// Fold a saved configuration into `args`; explicit flags win.
fn apply_run_config(args: &mut RunArgs, path: &Path) -> Result<()> {
    let cfg = rigel_model::run_config::load_run_config(path)?;
    // `<root>/runs/<name>.run.toml`: the collection is two levels up.
    let root = path
        .canonicalize()
        .ok()
        .and_then(|p| p.parent()?.parent().map(Path::to_path_buf))
        .filter(|r| r.join(rigel_model::fs::COLLECTION_FILE).is_file());
    if let Some(root) = root
        && args.collection.len() == 1
        && args.collection[0] == Path::new(".")
    {
        args.collection[0] = root;
    }
    let dir = args.collection[0].clone();
    if args.environment.is_none() {
        args.environment = cfg.environment.clone();
    }
    if args.iterations == 0 {
        args.iterations = cfg.iterations;
    }
    if args.data.is_none() {
        args.data = cfg.data_file.as_ref().map(|f| dir.join(f));
    }
    if args.folder.is_none() {
        args.selection = cfg.selection.clone();
    }
    if args.delay.is_none() && cfg.delay_ms > 0 {
        args.delay = Some(cfg.delay_ms);
    }
    args.bail |= cfg.bail;
    if args.retries.is_none() {
        args.retries = cfg.retries;
    }
    if args.timeout_request.is_none() {
        args.timeout_request = cfg.timeout_ms;
    }
    if args.parallel.is_none() {
        args.parallel = cfg.parallel;
    }
    // Config variables first so `--env-var` wins.
    let mut vars: Vec<String> = cfg
        .variables
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    vars.append(&mut args.env_vars);
    args.env_vars = vars;
    for r in &cfg.reporters {
        let rep = match r.as_str() {
            "json" => Reporter::Json,
            "junit" => Reporter::Junit,
            "html" => Reporter::Html,
            "markdown" | "md" => Reporter::Markdown,
            other => bail!("unknown reporter {other:?} in {}", path.display()),
        };
        if !args.reporters.contains(&rep) {
            args.reporters.push(rep);
        }
    }
    args.matrix = cfg.matrix_combinations();
    args.saved = Some((cfg, rel_to(&dir, path)));
    if !args.no_save_results {
        args.save_results = true;
    }
    Ok(())
}

fn rel_to(root: &Path, path: &Path) -> String {
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // `/`-separated on every OS, like every other collection-relative path.
    abs.strip_prefix(&root)
        .unwrap_or(&abs)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Request timeout for `rigel run` when neither the request nor `--timeout-request` sets one.
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 300_000;

/// Set by the first Ctrl-C during `rigel run`.
fn run_cancel() -> &'static Arc<AtomicBool> {
    static CANCEL: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    CANCEL.get_or_init(Arc::default)
}

/// First Ctrl-C: stop after the current request, still run teardown and write the
/// reports. Second Ctrl-C: exit at once with 130.
fn watch_ctrl_c() {
    // The handler is registered here, before anything else runs (`ctrl_c()` would only
    // register on its first poll, leaving a window where Ctrl-C kills the process).
    #[cfg(unix)]
    let mut sig = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
        Ok(s) => s,
        Err(_) => return,
    };
    #[cfg(windows)]
    let mut sig = match tokio::signal::windows::ctrl_c() {
        Ok(s) => s,
        Err(_) => return,
    };
    tokio::spawn(async move {
        if sig.recv().await.is_none() {
            return;
        }
        run_cancel().store(true, Ordering::SeqCst);
        eprintln!(
            "\nstopping after the current request (teardown and reports still run); \
             press Ctrl-C again to quit now"
        );
        if sig.recv().await.is_some() {
            std::process::exit(130);
        }
    });
}

/// The run-wide network settings for `--http3`: the collection's own `[network]` block only
/// when the collection is trusted (an untrusted one must not bring its CA, client
/// certificates or proxy), with the HTTP version forced to 3.
fn http3_network(
    collection: Option<&rigel_model::NetworkSettings>,
    trust: rigel_engine::Trust,
) -> rigel_model::NetworkSettings {
    let base = match trust {
        rigel_engine::Trust::Full => collection.cloned().unwrap_or_default(),
        rigel_engine::Trust::Restricted => Default::default(),
    };
    rigel_model::NetworkSettings {
        http_version: rigel_model::HttpVersion::Http3,
        ..base
    }
}

async fn run(mut args: RunArgs, json: bool) -> Result<bool> {
    watch_ctrl_c();
    if let Some(path) = args.config.clone() {
        apply_run_config(&mut args, &path)?;
    }
    if args.remote.remote.is_some() {
        return cmd_remote::run(&args, json).await;
    }
    if args.against_baseline {
        if args.save_responses == Some(rigel_engine::run_store::responses::ResponseMode::Off) {
            bail!("--against-baseline needs stored responses; drop --save-responses off");
        }
        args.save_results = true;
    }
    let multi = args.collection.len() > 1;
    if multi && (args.capture || args.export_environment.is_some()) {
        bail!("--capture and --export-environment take a single collection");
    }
    if args.parallel == Some(0) {
        bail!("--parallel must be at least 1");
    }
    if let Some(s) = &args.shard {
        rigel_engine::Shard::parse(s).map_err(|e| anyhow::anyhow!(e))?;
    }
    let workers = if multi { args.parallel.unwrap_or(1) } else { 1 };
    let jobs: Vec<rigel_engine::runner::BoxFut<'_, Result<Outcome>>> = args
        .collection
        .iter()
        .map(|dir| {
            Box::pin(run_collection(&args, dir, json, multi)) as rigel_engine::runner::BoxFut<'_, _>
        })
        .collect();
    let outcomes = rigel_engine::runner::join_bounded(workers, jobs).await;
    let mut done = Vec::new();
    for o in outcomes {
        done.push(o?);
    }
    let ok = done.iter().all(|o| o.ok);
    if json {
        let notices: Vec<String> = done.iter().flat_map(|o| o.notices.clone()).collect();
        match done.as_slice() {
            [one] => json_out::emit("run", ok, &one.json, &notices),
            many => {
                let all: Vec<&serde_json::Value> = many.iter().map(|o| &o.json).collect();
                json_out::emit(
                    "run",
                    ok,
                    &serde_json::json!({ "collections": all }),
                    &notices,
                )
            }
        }
    }
    Ok(ok)
}

/// One collection's finished run.
struct Outcome {
    /// The summary plus `trust` and `incomplete`, as `--json` and the JSON report show it.
    json: serde_json::Value,
    ok: bool,
    notices: Vec<String>,
}

async fn run_collection(args: &RunArgs, dir: &Path, json: bool, multi: bool) -> Result<Outcome> {
    if args.matrix_vars.is_empty() {
        return run_collection_once(args, dir, json, multi, &[]).await;
    }
    matrix::run(args, dir, json, multi).await
}

async fn run_collection_once(
    args: &RunArgs,
    dir: &Path,
    json: bool,
    multi: bool,
    pairs: &[(String, String)],
) -> Result<Outcome> {
    let collection = load_collection(dir)?;
    let suffix = matrix::suffix(pairs);

    // `-e`, else the environment selected in the project (ADR 0030).
    let selected = cmd_env::selected(dir, args.environment.as_deref());
    let environment = match &selected {
        None => None,
        Some(sel) => {
            let as_path = Path::new(sel);
            if as_path.is_file() {
                Some(load_environment(as_path)?)
            } else {
                let found = match collection.environment(sel) {
                    Some(e) => Some(cmd_env::with_overlay(dir, e.clone())?),
                    None => None,
                };
                if found.is_none() {
                    let names: Vec<_> = collection
                        .environments
                        .iter()
                        .map(|e| e.name.as_str())
                        .collect();
                    bail!(
                        "no environment named {sel:?} (available: {})",
                        names.join(", ")
                    );
                }
                found
            }
        }
    };

    // Secrets are never stored in files: take them from RIGEL_SECRET_<KEY>.
    let mut overrides = VarMap::new();
    // Keys whose values must be blanked on `--export-environment`.
    let mut secret_keys: HashSet<String> = HashSet::new();
    if let Some(env) = &environment {
        for v in env
            .variables
            .iter()
            .filter(|v| v.secret && v.value.is_empty())
        {
            if let Ok(val) = std::env::var(secret_env_name(&v.key)) {
                overrides.insert(v.key.clone(), val);
                secret_keys.insert(v.key.clone());
            }
        }
    }
    // Values of secret variables known before the run: masked in streamed output.
    let known_secrets: Vec<String> = overrides.values().cloned().collect();
    let mut env_vars = parse_kv(&args.env_vars)?;
    env_vars.extend(pairs.iter().cloned());
    secret_keys.extend(env_vars.keys().cloned());
    overrides.extend(env_vars);

    // The capture and mock addresses are run values (ADR 0030).
    let mut globals = VarMap::new();
    // One run id for the whole run: capture store, `{{rigel_run_id}}`, `{{$runId}}`,
    // `pm.run.id` and `pm.run.email()` all use it, so `runOnly` filters match.
    let run_id = rigel_capture::new_run_id();
    // Held until the run ends; dropping it stops the capture servers.
    // A running `rigel services up` for this project: share its servers and inbox.
    let attached = if args.capture {
        cmd_services::attach(dir)
    } else {
        None
    };
    let capture = if args.capture && attached.is_none() {
        let cap = cmd_capture::start(&args.capture_server).await?;
        let smtp = cap.smtp_addr.unwrap_or(rigel_capture::DEFAULT_SMTP);
        let http = cap.http_addr.unwrap_or(rigel_capture::DEFAULT_HTTP);
        globals.insert("rigel_run_id".into(), run_id.clone());
        globals.insert("rigel_smtp_host".into(), smtp.ip().to_string());
        globals.insert("rigel_smtp_port".into(), smtp.port().to_string());
        globals.insert("rigel_http_base".into(), format!("http://{http}"));
        if let Some(o) = cap.oidc_addr {
            globals.insert("rigel_oidc_base".into(), format!("http://{o}"));
        }
        eprintln!("capture: SMTP {smtp}, HTTP {http}, run id {run_id}");
        let handler = cap.handler(Some(run_id.clone()));
        Some((cap, handler))
    } else {
        None
    };

    let run_mock = match &args.mock {
        Some(dir) => {
            let m = cmd_mock::start_for_run(dir, args.mock_port, &args.mock_fault).await?;
            globals.insert("rigel_mock_base".into(), format!("http://{}", m.addr));
            eprintln!("mock: http://{}", m.addr);
            Some(m)
        }
        None => None,
    };
    let capture_service: Option<std::sync::Arc<dyn rigel_script::CaptureService>> = match &attached
    {
        Some(st) => {
            globals.extend(cmd_services::run_values(st, &run_id));
            eprintln!(
                "capture: attached to `rigel services up` (pid {}), run id {run_id}",
                st.pid
            );
            Some(std::sync::Arc::new(
                rigel_capture::services::RemoteCapture::new(st.clone(), Some(run_id.clone())),
            ))
        }
        None => capture
            .as_ref()
            .map(|(_, h)| h.clone() as std::sync::Arc<dyn rigel_script::CaptureService>),
    };
    let script_capture: Option<std::sync::Arc<dyn rigel_script::CaptureService>> =
        if run_mock.is_some() {
            Some(std::sync::Arc::new(cmd_mock::Composite {
                mock: run_mock.as_ref().map(|m| m.handler.clone()),
                capture: capture_service,
            }))
        } else {
            capture_service
        };

    // Secret variables holding vault://, aws-sm://, ... references resolve once per run.
    let secret_resolver = cmd_secrets::resolver_for(environment.as_ref())?;
    let trust = cmd_trust::decide(dir, args.trust);
    let mut notices: Vec<String> = Vec::new();
    if trust == rigel_engine::Trust::Restricted {
        let n = cmd_trust::notice(dir);
        if !json {
            eprintln!("warning: {n}");
        }
        notices.push(n);
    }
    // Folder fixtures (ADR 0048): Rigel's own mock/services for the folders this run
    // touches, started fresh now and stopped when the run ends (dropped at return).
    let (run_fixtures, fixture_note) =
        rigel_assure::fixtures::start_for_run(dir, args.folder.as_deref(), trust)
            .await
            .map_err(anyhow::Error::msg)?;
    if let Some(n) = fixture_note {
        if !json {
            eprintln!("warning: {n}");
        }
        notices.push(n);
    }
    if !json {
        for f in run_fixtures.describe() {
            eprintln!("{}", f.line());
        }
    }
    for (k, v) in run_fixtures.run_values() {
        globals.entry(k).or_insert(v);
    }
    let script_capture =
        script_capture.or_else(|| run_fixtures.capture_service(Some(run_id.clone())));
    // Governance: refuse the whole run up front when a policy forbids it, then
    // enforce the policy on every send (redirect hops included).
    let collection_name = collection.meta.name.clone();
    let env_name = environment.as_ref().map(|e| e.name.clone());
    let policy = cmd_policy::load(&args.policy, dir)?.map(std::sync::Arc::new);
    let mut policy_guard = None;
    let mut limits = rigel_policy::Limits::default();
    if let Some(p) = &policy {
        let mut known: std::collections::BTreeMap<String, String> = globals
            .iter()
            .chain(overrides.iter())
            .filter(|(k, _)| !secret_keys.contains(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        known.retain(|k, _| !secret_keys.contains(k));
        let ctx = rigel_policy::RunContext {
            environment: env_name.as_deref(),
            collection: Some(&collection_name),
            location: rigel_policy::Location::Local,
            requests: cmd_policy::run_facts(&collection, environment.as_ref(), &known),
        };
        cmd_policy::preflight(p, &ctx, args.policy.policy_approve)?;
        limits = p.limits(env_name.as_deref(), Some(&collection_name));
        policy_guard = Some(cmd_policy::guard(
            p,
            env_name.as_deref(),
            &collection_name,
            args.policy.policy_approve,
        ));
    }

    // `pm.db` and `pm.messages`: only when the collection has connections/profiles.
    let (db_hub, msg_hub) = e2e_db::build_hubs(&e2e_db::HubInputs {
        dir,
        environment: environment.as_ref(),
        overrides: &overrides,
        run_values: &globals,
        e2e: &args.e2e,
        guard: policy_guard
            .clone()
            .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
    });

    let integ_hub = e2e_db::build_integrations(
        &e2e_db::HubInputs {
            dir,
            environment: environment.as_ref(),
            overrides: &overrides,
            run_values: &globals,
            e2e: &args.e2e,
            guard: policy_guard
                .clone()
                .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
        },
        &run_id,
    );

    check_folder_exists(&collection, args.folder.as_deref())?;
    let config_name = args.saved.as_ref().map(|(c, _)| c.name.clone());
    if args.against_baseline
        && rigel_engine::run_store::baseline::baseline_for(dir, config_name.as_deref()).is_none()
    {
        bail!(
            "no baseline pinned for {} in {}; pin a good run with `rigel runs baseline <run>`",
            rigel_engine::run_store::baseline::config_key(config_name.as_deref()),
            dir.display()
        );
    }
    let mut opts = RunOptions {
        integrations: integ_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::IntegrationService>),
        correlate: args.e2e.correlate,
        run_id: Some(run_id),
        db: db_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::DbService>),
        messages: msg_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::MessageService>),
        protocols: Some(std::sync::Arc::new(rigel_assure::protocols::Protocols)),
        secret_resolver: secret_resolver
            .clone()
            .map(|r| r as std::sync::Arc<dyn rigel_engine::SecretResolver>),
        capture: script_capture,
        environment: environment.clone(),
        environment_overrides: overrides,
        run_values: globals,
        iterations: args.iterations,
        data: match &args.data {
            Some(p) => load_data(p)?,
            None => vec![],
        },
        only: args.folder.clone(),
        selection: args.selection.clone(),
        bail: args.bail,
        delay: args.delay.map(Duration::from_millis),
        script_limits: Limits {
            timeout: Duration::from_millis(args.timeout_script),
            ..Default::default()
        },
        base_dir: dir.to_path_buf(),
        allow_outside_files: args.allow_files_outside_collection,
        interactive: args.interactive
            || (!args.no_interactive && std::io::IsTerminal::is_terminal(&std::io::stdin())),
        max_steps_per_iteration: 10_000,
        network: args
            .http3
            .then(|| http3_network(collection.meta.network.as_ref(), trust)),
        guard: policy_guard
            .clone()
            .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
        seed: match args.seed {
            Some(n) if n > rigel_engine::runner::MAX_SEED => {
                bail!("--seed must be at most {}", rigel_engine::runner::MAX_SEED)
            }
            other => other,
        },
        retries: args.retries,
        retry_delay: args.retry_delay.map(Duration::from_millis),
        quarantine: !args.no_quarantine,
        before_all: load_hook(&args.before_all)?,
        after_all: load_hook(&args.after_all)?,
        parallel: args.parallel.unwrap_or(0),
        parallel_all: args.parallel_scope == ParallelScope::Collection,
        shard: args
            .shard
            .as_deref()
            .map(rigel_engine::Shard::parse)
            .transpose()
            .map_err(|e| anyhow::anyhow!(e))?,
        trust,
        contract: args
            .contract
            .as_deref()
            .map(cmd_spec::load_contract)
            .transpose()?,
        cancel: Some(run_cancel().clone()),
        ..RunOptions::default()
    };

    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let printer = report::CliPrinter {
        color,
        verbose: args.verbose,
    };
    let show_cli = !json && args.reporters.contains(&Reporter::Cli);
    // With several collections, output is printed whole once each finishes.
    let stream = show_cli && !multi;
    if !pairs.is_empty() && !json {
        eprintln!("== matrix: {} ==", matrix::label(pairs));
    }
    if stream {
        printer.header(
            &collection.meta.name,
            dir,
            environment.as_ref().map(|e| e.name.as_str()),
        );
    }

    let timeout = match (
        args.timeout_request.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS),
        limits.max_timeout_ms,
    ) {
        // 0 asks for no timeout, unless a limits file caps it.
        (0, m) => m,
        (t, Some(m)) => Some(t.min(m)),
        (t, None) => Some(t),
    };
    let http = HttpClient::new(timeout.map(Duration::from_millis));
    if let Some(b) = limits.max_response_bytes {
        http.set_max_response_bytes(b);
    }
    let runner = Runner::new(http, Engines::default());
    let mut writer = if args.save_results {
        let secrets: Vec<String> = opts
            .environment_overrides
            .iter()
            .filter(|(k, _)| secret_keys.contains(*k))
            .map(|(_, v)| v.clone())
            .collect();
        match rigel_engine::run_store::RunWriter::begin(
            dir,
            args.saved.as_ref().map(|(c, _)| c.name.as_str()),
            secrets,
        ) {
            Ok(w) => Some(w),
            Err(e) => {
                eprintln!("warning: cannot store the run: {e}");
                None
            }
        }
    } else {
        None
    };
    if let Some(w) = writer.as_mut() {
        let mut settings = rigel_engine::run_store::responses::load_settings(dir);
        if let Some(mode) = args.save_responses {
            settings.mode = mode;
        }
        opts.responses = w.response_sink(settings);
    }
    let combos = if args.matrix.is_empty() {
        vec![vec![]]
    } else {
        args.matrix.clone()
    };
    let har = cmd_har::HarRecorder::new(args.har.as_deref());
    let (mut summary, runtime) = har
        .scope(rigel_engine::run_store::run_matrix(
            &runner,
            &collection,
            &opts,
            &combos,
            |r| {
                if let Some(w) = writer.as_mut() {
                    w.push(r);
                }
                if stream {
                    printer.result(&cmd_secrets::mask_result(
                        r,
                        &cmd_secrets::redactor(secret_resolver.as_deref(), &known_secrets),
                    ));
                }
            },
        ))
        .await;
    har.write(args.har.as_deref(), &runtime.secrets)?;
    // Secret values (keychain, RIGEL_SECRET_*, vault references, ones scripts set) must not
    // reach the console summary, reports or history.
    {
        let mut extra = runtime.secrets.clone();
        extra.extend(known_secrets.iter().cloned());
        cmd_secrets::mask_summary(
            &mut summary,
            &cmd_secrets::redactor(secret_resolver.as_deref(), &extra),
        );
    }
    // `<project> / <environment>` and "what this tests" for the reports (ADR 0030).
    summary.project = Some(rigel_engine::scope::project_name(dir));
    let wants_plain = json
        || args.reporters.contains(&Reporter::Json)
        || args.reporters.contains(&Reporter::Html);
    if wants_plain {
        summary.plain_summary = rigel_assure::summary::summarize(&collection, "")
            .map(|p| p.lines())
            .unwrap_or_default();
    }
    if show_cli && multi {
        printer.header(
            &collection.meta.name,
            dir,
            environment.as_ref().map(|e| e.name.as_str()),
        );
        for r in &summary.results {
            printer.result(r);
        }
    }

    if let Some(h) = &db_hub {
        h.close_all().await;
    }
    if let Some(h) = &msg_hub {
        h.close_all().await;
    }
    if let Some(h) = &integ_hub {
        h.close_all().await;
    }

    // Scripts that never ran mean the results are partial, not clean.
    let incomplete = runtime
        .warnings
        .iter()
        .any(|w| w == rigel_engine::SCRIPTS_SKIPPED);
    for w in &runtime.warnings {
        if !json {
            eprintln!("warning: {w}");
        }
        notices.push(w.clone());
    }
    // A JSON tree of every result is as large again as the summary: build it
    // only for `--json` or the JSON reporter (100k results: ~250 MB).
    let mut summary_json = if json || args.reporters.contains(&Reporter::Json) {
        serde_json::to_value(&summary)?
    } else {
        serde_json::Value::Null
    };
    if let Some(o) = summary_json.as_object_mut() {
        o.insert(
            "trust".into(),
            if trust == rigel_engine::Trust::Full {
                "full"
            } else {
                "restricted"
            }
            .into(),
        );
        o.insert("incomplete".into(), incomplete.into());
        o.insert("scope".into(), summary.scope_label().into());
    }

    let mut record: Option<String> = None;
    let mut baseline_ok = true;
    if let Some(w) = writer.take() {
        let info = rigel_engine::run_store::RunInfo {
            config: args.saved.as_ref().map(|(c, _)| c.clone()),
            config_file: args.saved.as_ref().map(|(_, f)| f.clone()),
            environment: environment.clone(),
            source: "cli".into(),
            rerun_of: None,
            overrides: opts
                .environment_overrides
                .iter()
                .filter(|(k, _)| !secret_keys.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            secrets: runtime
                .secrets
                .iter()
                .cloned()
                .chain(
                    opts.environment_overrides
                        .iter()
                        .filter(|(k, _)| secret_keys.contains(*k))
                        .map(|(_, v)| v.clone()),
                )
                .collect(),
        };
        match w.finish_full(&summary, &info) {
            Ok((meta, check)) => {
                if !json {
                    eprintln!("saved run {} (rigel runs show {})", meta.id, meta.id);
                }
                match check {
                    Some(Ok(d)) => {
                        let differing = d.differing();
                        if !json {
                            cmd_runs::print_baseline(&d);
                        }
                        if args.against_baseline && differing > 0 {
                            baseline_ok = false;
                        }
                        if let Some(o) = summary_json.as_object_mut() {
                            o.insert(
                                "baseline".into(),
                                serde_json::json!({
                                    "run": d.baseline,
                                    "differing": differing,
                                    "changes": d.diff.change_count(),
                                    "requests": d.diff.changed().collect::<Vec<_>>(),
                                }),
                            );
                        }
                    }
                    Some(Err(e)) if args.against_baseline => {
                        return Err(anyhow::anyhow!(e).context("diff against the baseline"));
                    }
                    Some(Err(e)) => eprintln!("warning: could not diff against the baseline: {e}"),
                    None if args.against_baseline => {
                        bail!("this run kept no responses to diff against the baseline");
                    }
                    None => {}
                }
                record = Some(meta.id);
            }
            Err(e) if args.against_baseline => {
                return Err(anyhow::anyhow!(e).context("storing the run"));
            }
            Err(e) => eprintln!("warning: could not store the run: {e}"),
        }
    }

    if let (Some(id), Some(o)) = (&record, summary_json.as_object_mut()) {
        o.insert("record".into(), id.clone().into());
    }

    let history_dir = dir.join(".rigel").join("history");
    let mut history = (args.history || history_dir.is_dir())
        .then(|| rigel_engine::history::History::load(dir, &summary.collection));
    let insights = history.as_ref().map(|h| h.report(&summary));
    if show_cli {
        printer.summary_with(&summary, baseline_ok);
        if let Some(rep) = &insights {
            printer.history(rep);
        }
    }
    if let Some(h) = history.as_mut() {
        h.record(&summary);
        if let Err(e) = h.save() {
            eprintln!("warning: could not write run history: {e}");
        }
    }
    if args.reporters.contains(&Reporter::Json) {
        // Streamed to the file: no second copy of the report in memory.
        (|| -> Result<()> {
            let f = std::fs::File::create(report_path(&args.report_json, dir, multi, &suffix))?;
            let mut w = std::io::BufWriter::new(f);
            serde_json::to_writer_pretty(&mut w, &summary_json)?;
            std::io::Write::flush(&mut w)?;
            Ok(())
        })()
        .with_context(|| format!("writing {}", args.report_json.display()))?;
    }
    if args.reporters.contains(&Reporter::Junit) {
        std::fs::write(
            report_path(&args.report_junit, dir, multi, &suffix),
            report::junit(&summary)?,
        )
        .with_context(|| format!("writing {}", args.report_junit.display()))?;
    }
    if args.reporters.contains(&Reporter::Markdown) {
        std::fs::write(
            report_path(&args.report_markdown, dir, multi, &suffix),
            report_md::markdown(&summary),
        )
        .with_context(|| format!("writing {}", args.report_markdown.display()))?;
    }
    if args.reporters.contains(&Reporter::Html) {
        std::fs::write(
            report_path(&args.report_html, dir, multi, &suffix),
            report_html::html(&summary),
        )
        .with_context(|| format!("writing {}", args.report_html.display()))?;
    }
    if let Some(dir) = &args.export_environment {
        let template = environment.unwrap_or(Environment {
            color: Default::default(),
            name: "exported".into(),
            variables: vec![],
            hosts: Default::default(),
        });
        let secret = |k: &str| {
            secret_keys.contains(k) || template.variables.iter().any(|v| v.key == k && v.secret)
        };
        let exported = Environment {
            color: Default::default(),
            name: template.name.clone(),
            variables: summary
                .variables
                .environment
                .iter()
                .map(|(k, v)| Variable {
                    description: Default::default(),
                    key: k.clone(),
                    value: v.clone(),
                    secret: secret(k),
                    enabled: true,
                })
                .collect(),
            hosts: Default::default(),
        };
        let path = save_environment(dir, &exported)?;
        eprintln!("environment written to {}", path.display());
    }
    // A run whose scripts were skipped checked nothing: never report it as a pass.
    if incomplete {
        eprintln!(
            "error: no tests ran because the workspace is not trusted; \
             pass --trust (or set RIGEL_TRUST=1) to run its scripts"
        );
    }
    if summary.cancelled {
        eprintln!("error: the run was cancelled before it finished");
    }
    let mut ok = summary.success() && baseline_ok && !incomplete && !summary.cancelled;
    if let Some(g) = &policy_guard {
        // ADR 0047: sends a read_only rule let through as reads despite their method.
        let mut reads: std::collections::BTreeMap<String, usize> = Default::default();
        for e in g.audit() {
            if let Some(r) = e.read_as {
                *reads.entry(r).or_default() += 1;
            }
        }
        if !reads.is_empty() {
            let list: Vec<String> = reads.iter().map(|(r, n)| format!("{r} x{n}")).collect();
            eprintln!(
                "policy: {} send(s) allowed as reads ({})",
                reads.values().sum::<usize>(),
                list.join(", ")
            );
        }
        let denied = g.denials();
        if !denied.is_empty() {
            ok = false;
            eprintln!("policy: {} send(s) refused", denied.len());
            for d in &denied {
                eprintln!(
                    "  {} {}: {}",
                    d.method,
                    d.url,
                    d.reason.as_deref().unwrap_or(&d.decision)
                );
            }
        }
    }
    Ok(Outcome {
        json: summary_json,
        ok,
        notices,
    })
}

/// Read `input` (a file, a Bruno directory, or `-` for stdin) and import it.
/// OpenAPI files are imported from disk so relative `$ref`s resolve.
fn load_import(input: &Path, format: Option<&str>) -> Result<rigel_import::Imported> {
    if input == Path::new("-") {
        let text = std::io::read_to_string(std::io::stdin())?;
        return Ok(rigel_import::import(&text, format)?);
    }
    let text = if input.is_dir() {
        String::new()
    } else {
        std::fs::read_to_string(input).with_context(|| format!("reading {}", input.display()))?
    };
    Ok(rigel_import::import_path(input, &text, format)?)
}

fn import(input: &Path, out: &Path, format: Option<&str>, json: bool) -> Result<()> {
    let into_project = out.join(rigel_model::project::PROJECT_FILE).is_file();
    if !into_project && out.join(rigel_model::fs::COLLECTION_FILE).exists() {
        bail!("{} already contains a collection", out.display());
    }
    let imported = load_import(input, format)?;
    // A project root: the import lands in its `collections/` folder (ADR 0033). Otherwise the
    // folder is the collection, and becomes a project too unless it is inside one already.
    let count = imported.collection.flatten().len();
    let root = if into_project {
        let name = rigel_model::project::load_project(out)?.name;
        rigel_model::project::import_into_project(out, &name, imported.collection)?
    } else {
        rigel_model::project::save_collection_in_project(out, &imported.collection)?;
        out.to_owned()
    };
    if json {
        json_out::emit(
            "import",
            true,
            &serde_json::json!({ "out": root.display().to_string(), "requests": count }),
            &imported.warnings,
        );
        return Ok(());
    }
    println!("Imported {count} request(s) into {}", root.display());
    for w in &imported.warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}

/// `rigel import <export> --into <dir>`: one collection folder per collection.
fn import_bulk(input: &Path, into: &Path, json: bool) -> Result<()> {
    let src = rigel_import::postman_bulk::load(&[input.to_owned()])?;
    let plan = rigel_import::postman_bulk::plan(src);
    let roots = rigel_import::postman_bulk::write(into, &plan).map_err(anyhow::Error::msg)?;
    let mut warnings = plan.warnings.clone();
    for c in &plan.collections {
        warnings.extend(
            c.warnings
                .iter()
                .map(|w| format!("{}: {w}", c.collection.meta.name)),
        );
    }
    if json {
        let colls: Vec<serde_json::Value> = plan
            .collections
            .iter()
            .zip(&roots)
            .map(|(c, r)| {
                serde_json::json!({
                    "name": c.collection.meta.name,
                    "dir": r.display().to_string(),
                    "requests": c.requests,
                    "environments": c.environments,
                })
            })
            .collect();
        json_out::emit(
            "import",
            true,
            &serde_json::json!({
                "into": into.display().to_string(),
                "collections": colls,
                "requests": plan.requests(),
                "summary": plan.summary(),
            }),
            &warnings,
        );
        return Ok(());
    }
    println!(
        "Imported {} collection(s), {} request(s) into {}",
        roots.len(),
        plan.requests(),
        into.display()
    );
    for (c, r) in plan.collections.iter().zip(&roots) {
        println!(
            "  {} ({} requests) -> {}",
            c.collection.meta.name,
            c.requests,
            r.display()
        );
    }
    for l in plan.summary() {
        println!("  {l}");
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}

/// `rigel run … | head`: the reader closed the pipe. Exit quietly like other command-line
/// tools (status 141 = 128 + SIGPIPE) instead of panicking in `println!` and writing a
/// crash report.
fn quiet_broken_pipe() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_broken_pipe(&panic_message(info)) {
            std::process::exit(141);
        }
        prev(info);
    }));
}

fn panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let p = info.payload();
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// The panic `println!` raises when stdout's reader has gone away.
fn is_broken_pipe(msg: &str) -> bool {
    msg.starts_with("failed printing to std") && msg.contains("Broken pipe")
}

#[tokio::main]
async fn main() -> ExitCode {
    // Crash reports stay local until the user runs `rigel bug-report`.
    if let Some(dir) = rigel_diag::default_dir() {
        rigel_diag::crash::install(rigel_diag::crash_dir(&dir), "rigel");
    }
    quiet_broken_pipe();
    let (argv, json) = json_out::take_json_flag(std::env::args_os().collect());
    let cli = match Cli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) if json && e.use_stderr() => {
            return json_out::emit_error_kind(
                "rigel",
                json_out::ErrorKind::Usage,
                e.render().to_string(),
            );
        }
        Err(e) => e.exit(),
    };
    let name = command_name(&cli.command);
    let result = match cli.command {
        Command::Run(args) => run(*args, json).await,
        Command::Load(a) => cmd_load::run(*a, json).await,
        Command::Runs(a) => cmd_runs::run(a, json),
        Command::Trust(a) => cmd_trust::run(a, json),
        Command::New(a) => cmd_new::run(a, json),
        Command::Import {
            input,
            out,
            into,
            format,
        } => match (out, into) {
            (_, Some(into)) => import_bulk(&input, &into, json).map(|()| true),
            (Some(out), None) => import(&input, &out, format.as_deref(), json).map(|()| true),
            (None, None) => Err(anyhow::anyhow!("give an output directory or --into <dir>")),
        },
        Command::Export(a) => cmd_export::run(a, json).map(|()| true),
        Command::Env(a) => cmd_env::run(a, json),
        Command::Clone(a) => vcs::clone(a).await.map(|()| true),
        Command::Pull(a) => vcs::pull(a).await,
        Command::Status(a) => vcs::status(a).await.map(|()| true),
        Command::Push(a) => vcs::push(a).await.map(|()| true),
        Command::K8s(a) => return cmd_k8s::run(a, json).await,
        Command::Repos(a) => vcs::repos(a).await.map(|()| true),
        Command::Grpc(a) => cmd_grpc::run(a).await,
        Command::Ws(a) => cmd_ws::ws(a).await,
        Command::Sse(a) => cmd_ws::sse(a).await,
        Command::Codegen(a) => cmd_codegen::run(a).await.map(|()| true),
        Command::Mcp(a) => cmd_mcp::run(a).await,
        Command::Policy(a) => cmd_policy::run(a, json),
        Command::Scan(a) => cmd_scan::run(a, json),
        Command::Protocol(a) => cmd_protocol::run(a, json).await,
        Command::Validate(a) => cmd_validate::run(a, json),
        Command::Summary(a) => cmd_assure::summary(a, json),
        Command::Prove(a) => cmd_assure::prove(a, json).await,
        Command::Coverage(a) => cmd_assure::coverage(a, json),
        Command::Mock(a) => cmd_mock::run(a, json).await,
        Command::Lint(a) => cmd_spec::lint(a, json),
        Command::Docs(a) => cmd_spec::docs(a, json).map(|()| true),
        Command::Spec(a) => cmd_spec::spec(a, json),
        Command::Kafka(a) => cmd_kafka::run(*a).await,
        Command::Capture(a) => cmd_capture::run(a).await,
        Command::Record(a) => cmd_record::run(a, json).await,
        Command::Services(a) => cmd_services::run(a, json).await,
        Command::Mqtt(a) => cmd_messaging::mqtt(*a).await.map(|()| true),
        Command::Amqp(a) => cmd_messaging::amqp(*a).await.map(|()| true),
        Command::Nats(a) => cmd_messaging::nats(*a).await.map(|()| true),
        Command::Redis(a) => cmd_queues::redis(*a, json).await,
        Command::Sqs(a) => cmd_queues::sqs(*a, json).await,
        Command::Sns(a) => cmd_queues::sns(*a, json).await,
        Command::Pubsub(a) => cmd_queues::pubsub(*a, json).await,
        Command::Servicebus(a) => cmd_queues::servicebus(*a, json).await,
        Command::Secrets(a) => cmd_secrets::run(a, json).await,
        Command::Check(a) => cmd_check::run(a, json).await,
        Command::Test(a) => cmd_check::test(a, json).await,
        Command::Send(a) => cmd_send::run(*a, json).await,
        Command::Db(a) => cmd_db::run(a, json).await,
        Command::Plugin(a) => cmd_plugin::run(a, json).await,
        Command::Git(a) => cmd_git::run(a, json).await,
        Command::Update(a) => return cmd_update::run(a, json).await,
        Command::BugReport(a) => cmd_bug_report::run(a, json),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(json_out::exit::TEST_FAILURES),
        Err(e) if json => json_out::emit_error(name, &e),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(json_out::classify(&e).exit_code())
        }
    }
}

/// Subcommand name as typed, for the JSON envelope.
fn command_name(c: &Command) -> &'static str {
    match c {
        Command::Run(_) => "run",
        Command::Load(_) => "load",
        Command::Runs(_) => "runs",
        Command::Trust(_) => "trust",
        Command::Import { .. } => "import",
        Command::Export(_) => "export",
        Command::Env(_) => "env",
        Command::New(_) => "new",
        Command::Clone(_) => "clone",
        Command::Pull(_) => "pull",
        Command::Status(_) => "status",
        Command::Push(_) => "push",
        Command::Grpc(_) => "grpc",
        Command::Repos(_) => "repos",
        Command::K8s(_) => "k8s",
        Command::Ws(_) => "ws",
        Command::Sse(_) => "sse",
        Command::Codegen(_) => "codegen",
        Command::Mcp(_) => "mcp",
        Command::Kafka(_) => "kafka",
        Command::Mock(_) => "mock",
        Command::Policy(_) => "policy",
        Command::Scan(_) => "scan",
        Command::Protocol(_) => "protocol",
        Command::Validate(_) => "validate",
        Command::Summary(_) => "summary",
        Command::Prove(_) => "prove",
        Command::Coverage(_) => "coverage",
        Command::Lint(_) => "lint",
        Command::Docs(_) => "docs",
        Command::Spec(_) => "spec",
        Command::Capture(_) => "capture",
        Command::Record(_) => "record",
        Command::Services(_) => "services",
        Command::Mqtt(_) => "mqtt",
        Command::Amqp(_) => "amqp",
        Command::Nats(_) => "nats",
        Command::Redis(_) => "redis",
        Command::Sqs(_) => "sqs",
        Command::Sns(_) => "sns",
        Command::Pubsub(_) => "pubsub",
        Command::Servicebus(_) => "servicebus",
        Command::Secrets(_) => "secrets",
        Command::Check(_) => "check",
        Command::Test(_) => "test",
        Command::Send(_) => "send",
        Command::Db(_) => "db",
        Command::Plugin(_) => "plugin",
        Command::Git(_) => "git",
        Command::Update(_) => "update",
        Command::BugReport(_) => "bug-report",
    }
}

#[cfg(test)]
mod broken_pipe_tests {
    use super::is_broken_pipe;

    #[test]
    fn only_stdout_broken_pipe_is_quiet() {
        assert!(is_broken_pipe(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(!is_broken_pipe(
            "failed printing to stdout: Permission denied"
        ));
        assert!(!is_broken_pipe("index out of bounds: Broken pipe"));
    }
}

#[cfg(test)]
mod http3_tests {
    use super::http3_network;
    use rigel_engine::Trust;
    use rigel_model::{ClientCert, HttpVersion, NetworkSettings, TlsSettings};

    fn collection_net() -> NetworkSettings {
        NetworkSettings {
            tls: TlsSettings {
                ca_bundles: vec!["evil-ca.pem".into()],
                replace_system_roots: true,
                client_certs: vec![ClientCert {
                    host: "*".into(),
                    cert_path: "id.pem".into(),
                    key_path: Some("id.key".into()),
                    passphrase: None,
                }],
                ..TlsSettings::default()
            },
            ..NetworkSettings::default()
        }
    }

    #[test]
    fn http3_flag_keeps_a_trusted_collections_tls_settings() {
        let n = http3_network(Some(&collection_net()), Trust::Full);
        assert_eq!(n.http_version, HttpVersion::Http3);
        assert_eq!(n.tls.ca_bundles, vec!["evil-ca.pem".to_owned()]);
        assert_eq!(n.tls.client_certs.len(), 1);
    }

    #[test]
    fn http3_flag_ignores_an_untrusted_collections_ca_and_client_cert() {
        let n = http3_network(Some(&collection_net()), Trust::Restricted);
        assert_eq!(n.http_version, HttpVersion::Http3);
        assert!(n.tls.ca_bundles.is_empty());
        assert!(!n.tls.replace_system_roots);
        assert!(n.tls.client_certs.is_empty());
    }
}
