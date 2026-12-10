//! Collection runner: executes requests in order with scripts, variables,
//! iterations and flow control. Used by the CLI, the desktop app and
//! server-side runner agents alike.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rigel_model::{Collection, Environment, Folder, NetworkSettings, RequestItem, Script};
use rigel_script::{
    ConsoleLine, Engines, Limits, TestResult, TestStatus, VarMap, VariableScopes, Visualizer,
};
use serde::{Deserialize, Serialize};

use crate::auth::TokenCache;
use crate::fixtures::Fixtures;
use crate::hooks::{HookKind, HookResult, run_hook};
use crate::http::HttpClient;
use crate::single::{
    ExecParams, Flow, RunRuntime, RunScope, RuntimeLog, SendGuard, Trust, execute_request,
    initial_scopes, secret_keys,
};
use crate::template::{RunContext, TemplateCtx, scope_run};

/// Largest accepted seed (exactly representable in a JS number).
pub const MAX_SEED: u64 = (1 << 53) - 1;

/// Hard cap on executed requests per iteration, so `setNextRequest`
/// loops cannot run forever.
const MAX_STEPS_PER_ITERATION: usize = 10_000;

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub environment: Option<Environment>,
    /// Extra environment values that override the environment file
    /// (CLI `--env-var`, resolved secrets).
    pub environment_overrides: VarMap,
    /// Run values the run starts with (highest layer; capture and mock addresses, values
    /// set by hand). Never written to a file.
    pub run_values: VarMap,
    /// Number of iterations. `0` means one per data row (or 1 without data).
    pub iterations: u32,
    /// Iteration data rows (CSV/JSON). Cycled if `iterations` exceeds them.
    pub data: Vec<VarMap>,
    /// Run only this folder or request (matched by path or name).
    pub only: Option<String>,
    /// Run exactly these folders/requests (paths or names), in this order.
    /// Used together with `only`, both must match; empty means no restriction.
    pub selection: Vec<String>,
    /// Stop at the first failed request or test.
    pub bail: bool,
    /// Pause between requests.
    pub delay: Option<Duration>,
    pub script_limits: Limits,
    /// Collection root, for resolving file uploads.
    pub base_dir: PathBuf,
    /// Allow upload paths that are absolute or resolve outside `base_dir`.
    pub allow_outside_files: bool,
    /// Files outside `base_dir` the user allowed one by one (canonical paths).
    pub allowed_outside_files: crate::http::AllowedFiles,
    /// Cap on executed requests per iteration (guards `setNextRequest` loops).
    pub max_steps_per_iteration: usize,
    /// Allow auth flows that need a human (browser login, device code).
    pub interactive: bool,
    /// Default proxy/TLS/protocol settings for the client (a request's own
    /// `settings.network` still wins).
    pub network: Option<NetworkSettings>,
    /// Policy hook called before every network send (see [`SendGuard`]).
    pub guard: Option<Arc<dyn SendGuard>>,
    /// Capture servers behind `pm.mail` / `pm.webhook` / `pm.sms`.
    pub capture: Option<Arc<dyn rigel_script::CaptureService>>,
    /// Seed for `pm.faker`, `random.*`, `faker.*` and `{{$guid}}`. `None`
    /// picks a random one; the seed used is reported in [`RunSummary::seed`].
    pub seed: Option<u64>,
    /// Override the generated run id (`pm.run.id`, `{{$runId}}`).
    pub run_id: Option<String>,
    /// Retries for requests whose folder/collection/request sets no policy.
    pub retries: Option<u32>,
    /// Pause between retries when the policy sets none.
    pub retry_delay: Option<Duration>,
    /// Treat `quarantine`-tagged requests as non-failing (default on).
    pub quarantine: bool,
    /// Run-level script before everything else.
    pub before_all: Option<Script>,
    /// Run-level script after everything else; always runs.
    pub after_all: Option<Script>,
    /// Per-run fixtures served by `pm.fixtures.get`, over `fixtures/` files.
    pub fixture_data: BTreeMap<String, serde_json::Value>,
    /// Fixtures built once and shared by many runs (load tests); replaces
    /// `fixture_data` and the per-run look at the `fixtures/` directory.
    pub fixtures: Option<Arc<Fixtures>>,
    /// Set to stop the run after the current request; teardown still runs.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Resolves external secret references in secret variables, once per run.
    pub secret_resolver: Option<Arc<dyn crate::secret_refs::SecretResolver>>,
    /// Trust level of the collection (default [`Trust::Full`]).
    pub trust: Trust,
    /// Databases behind `pm.db` (the embedder implements it over `rigel-db`).
    pub db: Option<Arc<dyn rigel_script::DbService>>,
    /// Message sources behind `pm.messages`.
    pub messages: Option<Arc<dyn rigel_script::MessageService>>,
    /// Backend for `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
    pub integrations: Option<Arc<dyn rigel_script::IntegrationService>>,
    /// Add a W3C `traceparent` and an `x-rigel-run-id` header to every request, so
    /// `pm.logs` / `pm.traces` checks can correlate what the app emitted.
    pub correlate: bool,
    /// WebSocket / gRPC / ... backend for non-HTTP items (see [`crate::protocol`]).
    pub protocols: Option<Arc<dyn crate::protocol::ProtocolService>>,
    /// Concurrent requests per parallel folder (`0`/`1`: sequential unless a
    /// folder opts in with `parallel = true`, which then uses
    /// [`DEFAULT_PARALLEL`] workers). See [`Runner`] for the merge rule.
    pub parallel: usize,
    /// With `parallel > 1`, treat every folder as opted in (`--parallel-scope collection`).
    pub parallel_all: bool,
    /// Run only this slice of the requests (CI sharding).
    pub shard: Option<Shard>,
    /// Checks every exchange against an API contract (OpenAPI).
    pub contract: Option<Arc<dyn crate::contract::ContractChecker>>,
    /// Keeps each request's response (status, headers, body) for run history;
    /// see [`crate::run_store::RunWriter::response_sink`].
    pub responses: Option<Arc<dyn crate::run_store::responses::ResponseSink>>,
    /// Attach a [`crate::load::sample::FailureSample`] to the first failures of each
    /// distinct error (load tests); `None` never copies a response.
    pub failure_sampling: Option<Arc<crate::load::sample::FailureSampling>>,
    /// Changes what test scripts see of a response (fault injection for `rigel prove`).
    pub response_fault: Option<Arc<dyn ResponseFault>>,
}

/// Alters the response view handed to an item's test scripts. `rigel prove` uses it to
/// check that tests fail when the system returns something else; the real response (and
/// what is reported as sent and received) is unchanged.
pub trait ResponseFault: Send + Sync + std::fmt::Debug {
    /// Change `response` as the test scripts of the item at `path` will see it.
    fn alter(&self, path: &str, response: &mut rigel_script::ScriptResponse);
}

/// Workers used by a folder that opts in when no worker count is given.
pub const DEFAULT_PARALLEL: usize = 4;

/// One CI shard: `index` of `count`, 1-based (`--shard 2/4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shard {
    /// 1-based shard number.
    pub index: u32,
    /// Total shards.
    pub count: u32,
}

impl Shard {
    /// Parse `i/n` (1 <= i <= n).
    pub fn parse(s: &str) -> Result<Self, String> {
        let bad = || format!("expected --shard i/n with 1 <= i <= n, got {s:?}");
        let (i, n) = s.split_once('/').ok_or_else(bad)?;
        let (index, count): (u32, u32) = (
            i.trim().parse().map_err(|_| bad())?,
            n.trim().parse().map_err(|_| bad())?,
        );
        if index == 0 || index > count {
            return Err(bad());
        }
        Ok(Self { index, count })
    }

    /// Whether the request at `path` belongs to this shard.
    pub fn contains(&self, path: &str) -> bool {
        shard_of(path, self.count) == self.index - 1
    }
}

/// Zero-based shard of a request path: FNV-1a 64 of the path, modulo `count`.
/// Stable across machines, platforms and releases.
pub fn shard_of(path: &str, count: u32) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h % u64::from(count.max(1))) as u32
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            environment: None,
            environment_overrides: VarMap::new(),
            run_values: VarMap::new(),
            iterations: 0,
            data: vec![],
            only: None,
            selection: Vec::new(),
            bail: false,
            delay: None,
            script_limits: Limits::default(),
            base_dir: PathBuf::from("."),
            allow_outside_files: false,
            allowed_outside_files: Default::default(),
            max_steps_per_iteration: MAX_STEPS_PER_ITERATION,
            interactive: false,
            network: None,
            guard: None,
            capture: None,
            seed: None,
            run_id: None,
            retries: None,
            retry_delay: None,
            quarantine: true,
            before_all: None,
            after_all: None,
            fixture_data: BTreeMap::new(),
            fixtures: None,
            cancel: None,
            secret_resolver: None,
            parallel: 0,
            parallel_all: false,
            shard: None,
            trust: Trust::Full,
            db: None,
            messages: None,
            integrations: None,
            correlate: false,
            protocols: None,
            contract: None,
            responses: None,
            failure_sampling: None,
            response_fault: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestResult {
    pub iteration: u32,
    pub path: String,
    pub name: String,
    /// Folder names from the collection root (exclusive) to the request.
    #[serde(default)]
    pub folders: Vec<String>,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub status_text: String,
    pub time_ms: u64,
    /// Response time in microseconds (0 when not measured); used by load tests.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub time_us: u64,
    pub size: u64,
    #[serde(default)]
    pub tests: Vec<TestResult>,
    #[serde(default)]
    pub console: Vec<ConsoleLine>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub skipped: bool,
    /// `pm.visualizer.set` output, if a script set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visualizer: Option<Visualizer>,
    /// Times the request was sent (1 unless retried).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub attempts: u32,
    /// Passed, but only after a retry.
    #[serde(default, skip_serializing_if = "is_false")]
    pub flaky: bool,
    /// Failed while quarantined: reported, not counted as a failure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub quarantined: bool,
    /// Database queries, message waits, mail/webhook/SMS waits and probes the
    /// request's scripts performed, in order (the e2e timeline).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<crate::steps::Step>,
    /// Response sample of a failure (load tests with failure sampling only; never set
    /// for a passing request).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::load::sample::arc_opt"
    )]
    pub failure: Option<Arc<crate::load::sample::FailureSample>>,
}

fn one() -> u32 {
    1
}

fn is_one(n: &u32) -> bool {
    *n == 1
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl RequestResult {
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.tests.iter().any(|t| t.status == TestStatus::Failed)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunStats {
    pub iterations: u32,
    pub requests: usize,
    pub requests_failed: usize,
    pub requests_skipped: usize,
    pub tests_passed: usize,
    pub tests_failed: usize,
    pub tests_skipped: usize,
    /// Requests that passed only after a retry.
    pub requests_flaky: usize,
    /// Quarantined requests that failed (not in `requests_failed`).
    pub requests_quarantined: usize,
    /// Hooks (setup, teardown, before/after all) that failed.
    pub hooks_failed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub collection: String,
    pub environment: Option<String>,
    pub results: Vec<RequestResult>,
    pub stats: RunStats,
    pub duration_ms: u64,
    /// Seed of the run's random stream; pass it back to reproduce the run.
    pub seed: u64,
    /// Short unique id of the run (`pm.run.id`).
    pub run_id: String,
    /// Every hook that ran, in order.
    #[serde(default)]
    pub hooks: Vec<HookResult>,
    /// The run was stopped through [`RunOptions::cancel`].
    #[serde(default)]
    pub cancelled: bool,
    /// Variable state at the end of the run (for `--export-environment`).
    #[serde(skip)]
    pub variables: VariableScopes,
    /// Name of the project the collection belongs to (set by the caller; ADR 0030).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Plain-English "what this tests" lines (`rigel-assure` summary, set by the caller).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plain_summary: Vec<String>,
}

impl RunSummary {
    /// `<project> / <environment>` for headers (the collection name when no project is set).
    pub fn scope_label(&self) -> String {
        crate::scope::label(
            self.project.as_deref().unwrap_or(&self.collection),
            self.environment.as_deref(),
        )
    }

    pub fn success(&self) -> bool {
        self.stats.requests_failed == 0
            && self.stats.tests_failed == 0
            && self.stats.hooks_failed == 0
    }
}

/// Runs collections.
///
/// **Parallel folders.** A folder with `parallel = true` in `folder.toml` (or
/// every folder, with `RunOptions::parallel_all`) runs its direct requests
/// concurrently, at most `RunOptions::parallel` at a time. Folder and
/// collection hooks still run once, around the whole folder. Each request
/// starts from the variables as they were when the folder began and writes only
/// to its own copy; afterwards the changes are merged in request order, so when
/// two requests set the same variable the later request (file order) wins.
/// Results are reported in request order whatever the completion order.
/// Inside a parallel folder `setNextRequest` is ignored, `--bail` takes effect
/// after the folder and `--delay-request` does not apply.
#[derive(Clone)]
pub struct Runner {
    pub(crate) http: HttpClient,
    pub(crate) engines: Arc<Engines>,
    pub(crate) tokens: Arc<TokenCache>,
}

impl Default for Runner {
    fn default() -> Self {
        Self::new(HttpClient::default(), Engines::default())
    }
}

impl Runner {
    pub fn new(http: HttpClient, engines: Engines) -> Self {
        Self {
            http,
            engines: Arc::new(engines),
            tokens: Arc::new(TokenCache::default()),
        }
    }

    /// A runner with the same settings whose HTTP client has its own
    /// connection pools (see [`HttpClient::fork`]); the cookie jar and the
    /// OAuth token cache stay shared.
    pub fn forked(&self) -> Self {
        Self {
            http: self.http.fork(),
            engines: self.engines.clone(),
            tokens: self.tokens.clone(),
        }
    }

    /// Run a collection. `on_result` is called as each request finishes,
    /// so callers can stream progress.
    pub async fn run(
        &self,
        collection: &Collection,
        opts: &RunOptions,
        on_result: impl FnMut(&RequestResult),
    ) -> RunSummary {
        self.run_full(collection, opts, on_result).await.0
    }

    /// Like [`run`](Self::run), also returning the secrets and wire headers
    /// seen at run time so callers can mask them.
    pub async fn run_full(
        &self,
        collection: &Collection,
        opts: &RunOptions,
        on_result: impl FnMut(&RequestResult),
    ) -> (RunSummary, RunRuntime) {
        let seed = opts
            .seed
            .unwrap_or_else(|| u64::from(uuid::Uuid::new_v4().as_u128() as u32))
            .min(MAX_SEED);
        let run_id = opts
            .run_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()[..8].to_owned());
        let ctx = RunContext {
            template: TemplateCtx::with_seed(Some(seed)),
            run_id: run_id.clone(),
        };
        crate::netlog::scope_source(
            crate::netlog::Source::Runner,
            scope_run(
                ctx,
                self.run_inner(collection, opts, seed, run_id, on_result),
            ),
        )
        .await
    }

    /// Execute one request with its retry policy and quarantine flag.
    async fn exec_item(
        &self,
        opts: &RunOptions,
        ancestors: &[&Folder],
        item: &RequestItem,
        vars: &mut VariableScopes,
        p: &ExecParams<'_>,
    ) -> (RequestResult, Flow) {
        let cancelled = || {
            opts.cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
        };
        let (retries, delay) = retry_policy(ancestors, &item.request.scripts, opts);
        let quarantine = opts.quarantine
            && (item.request.scripts.quarantined()
                || ancestors.iter().any(|f| f.scripts.quarantined()));
        let mut attempt = 1u32;
        let exec = loop {
            let exec = execute_request(
                &self.http,
                &self.engines,
                &self.tokens,
                ancestors,
                &item.path,
                &item.request,
                vars,
                p,
            )
            .await;
            if exec.result.failed() && !exec.result.skipped && attempt <= retries && !cancelled() {
                attempt += 1;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                continue;
            }
            break exec;
        };
        let crate::single::Exec {
            mut result,
            flow,
            response,
        } = exec;
        let failed = result.failed();
        result.attempts = attempt;
        result.flaky = !failed && attempt > 1;
        result.quarantined = quarantine && failed;
        if let Some(sink) = &opts.responses {
            sink.record(&result, response.as_ref(), &p.log.secret_values());
        }
        if let Some(fs) = &opts.failure_sampling {
            fs.sample(&mut result, response.as_ref(), || p.log.secret_values());
        }
        (result, flow)
    }

    async fn run_inner(
        &self,
        collection: &Collection,
        opts: &RunOptions,
        seed: u64,
        run_id: String,
        mut on_result: impl FnMut(&RequestResult),
    ) -> (RunSummary, RunRuntime) {
        let log = Arc::new(RuntimeLog::default());
        let keys = Arc::new(secret_keys(opts.environment.as_ref()));
        let started = Instant::now();
        let mut flat: Vec<(Vec<&Folder>, &RequestItem)> = collection
            .flatten()
            .into_iter()
            .filter(|(_, item)| opts.shard.is_none_or(|sh| sh.contains(&item.path)))
            .filter(|(anc, item)| match &opts.only {
                None => true,
                Some(sel) => {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                }
            })
            .collect();
        if !opts.selection.is_empty() {
            let rank = |anc: &[&Folder], item: &RequestItem| {
                opts.selection.iter().position(|sel| {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                })
            };
            flat.retain(|(anc, item)| rank(anc, item).is_some());
            // Stable: requests of one selection entry keep their file order.
            flat.sort_by_key(|(anc, item)| rank(anc, item));
        }

        self.http.set_base_dir(opts.base_dir.clone());
        self.http.set_host_aliases(crate::single::aliases_for(
            opts.environment.as_ref(),
            opts.trust,
            &log,
        ));
        // Explicit options win; otherwise a trusted collection's `[network]` block applies,
        // per send (never stored on the shared client).
        let default_net =
            crate::single::default_network(opts.network.as_ref(), collection, opts.trust);
        let mut vars = initial_scopes(
            opts.environment.as_ref(),
            &opts.environment_overrides,
            &opts.run_values,
        );

        let iterations = match (opts.iterations, opts.data.len()) {
            (0, 0) => 1,
            (0, rows) => rows as u32,
            (n, _) => n,
        };

        let choices = Arc::new(crate::protocol::choices_of(opts.environment.as_ref()));
        for (name, list) in choices.iter() {
            let Some(value) = vars.resolve(name) else {
                continue;
            };
            let multi = crate::matrix::find_variable(opts.environment.as_ref(), name)
                .is_some_and(|v| v.multi);
            let picked: Vec<&str> = if multi {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect()
            } else {
                vec![value]
            };
            for v in picked.into_iter().filter(|v| !list.iter().any(|c| c == v)) {
                log.warn(&format!(
                    "variable `{name}`: `{v}` is not one of its choices ({})",
                    list.join(", ")
                ));
            }
        }
        let fixtures = opts
            .fixtures
            .clone()
            .unwrap_or_else(|| Arc::new(Fixtures::new(&opts.base_dir, opts.fixture_data.clone())));
        let scope = RunScope {
            run_id: run_id.clone(),
            seed: Some(seed),
            fixtures: Some(fixtures),
            cancel: opts.cancel.clone(),
            stream: Arc::default(),
            correlate: opts.correlate,
        };
        // Teardown and `after_all` ignore cancellation: they are cleanup.
        let cleanup_scope = RunScope {
            cancel: None,
            ..scope.clone()
        };
        let params = |iteration: u32, scope: &RunScope| ExecParams {
            stage: Default::default(),
            script_limits: opts.script_limits,
            base_dir: &opts.base_dir,
            allow_outside_files: opts.allow_outside_files,
            allowed_outside_files: &opts.allowed_outside_files,
            interactive: opts.interactive,
            run_scripts: opts.trust == Trust::Full,
            trust: opts.trust,
            environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
            iteration,
            iteration_count: iterations,
            guard: opts.guard.clone(),
            capture: opts.capture.clone(),
            db: opts.db.clone(),
            messages: opts.messages.clone(),
            integrations: opts.integrations.clone(),
            protocols: opts.protocols.clone(),
            choices: choices.clone(),
            secret_resolver: opts.secret_resolver.clone(),
            steps: Arc::default(),
            log: log.clone(),
            secret_keys: keys.clone(),
            run: scope.clone(),
            contract: opts.contract.clone(),
            default_network: default_net.clone(),
            response_fault: opts.response_fault.clone(),
        };
        let cancelled = || {
            opts.cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
        };

        let mut results = Vec::new();
        let mut hooks: Vec<HookResult> = Vec::new();
        let mut stats = RunStats {
            iterations,
            ..Default::default()
        };
        let mut was_cancelled = false;
        // Set when `before_all` or the collection setup failed: no requests run.
        let mut aborted = false;

        // ---- external secret references resolve once, before anything runs
        if let Some(resolver) = &opts.secret_resolver {
            let sk = secret_keys(opts.environment.as_ref());
            if let Err(e) = crate::secret_refs::resolve_in_scopes(
                &mut vars,
                &sk,
                resolver.as_ref(),
                &log,
                opts.trust,
            )
            .await
            {
                aborted = true;
                hooks.push(HookResult {
                    kind: HookKind::BeforeAll,
                    scope: "secrets".into(),
                    iteration: 0,
                    ok: false,
                    error: Some(e),
                    tests: vec![],
                    console: vec![],
                    steps: vec![],
                });
            }
        }

        // ---- expect-none consumers attach now, before anything is sent
        if !aborted
            && opts.trust == Trust::Full
            && let Some(svc) = &opts.messages
        {
            let reqs: Vec<&rigel_model::Request> =
                flat.iter().map(|(_, item)| &item.request).collect();
            crate::protocol::prelisten(&reqs, &vars, svc.clone()).await;
        }

        // ---- before_all, then collection setup
        if !aborted && let Some(script) = &opts.before_all {
            let p = params(0, &scope);
            let h = run_hook(
                &self.http,
                &self.engines,
                HookKind::BeforeAll,
                "run",
                script,
                &mut vars,
                0,
                &p,
            )
            .await;
            aborted |= !h.ok;
            hooks.push(h);
        }
        if !aborted && let Some(script) = &collection.root.scripts.setup {
            let p = params(0, &scope);
            let h = run_hook(
                &self.http,
                &self.engines,
                HookKind::Setup,
                "collection",
                script,
                &mut vars,
                0,
                &p,
            )
            .await;
            aborted |= !h.ok;
            hooks.push(h);
        }

        for iteration in 0..iterations {
            if aborted {
                break;
            }
            if cancelled() {
                was_cancelled = true;
                break;
            }
            vars.data = if opts.data.is_empty() {
                VarMap::new()
            } else {
                opts.data[iteration as usize % opts.data.len()].clone()
            };

            // Folders (below the root) whose setup ran, outermost first; the
            // flag records a failed setup, which skips the folder's requests.
            let mut entered: Vec<(&Folder, bool)> = Vec::new();
            let mut stop = false;
            let mut idx = 0;
            let mut steps = 0;
            while idx < flat.len() {
                if cancelled() {
                    was_cancelled = true;
                    break;
                }
                steps += 1;
                let (ancestors, item) = &flat[idx];
                if steps > opts.max_steps_per_iteration {
                    let mut result = blank_result(iteration, ancestors, item);
                    result.error = Some(format!(
                        "setNextRequest loop exceeded {} steps",
                        opts.max_steps_per_iteration
                    ));
                    stats.requests += 1;
                    stats.requests_failed += 1;
                    on_result(&result);
                    results.push(result);
                    stop = opts.bail;
                    break;
                }

                // ---- folder transitions: teardown what we left, set up what we entered
                let chain = &ancestors[1.min(ancestors.len())..];
                let common = entered
                    .iter()
                    .zip(chain)
                    .take_while(|((a, _), b)| a.path == b.path)
                    .count();
                while entered.len() > common {
                    if let Some((folder, _)) = entered.pop()
                        && let Some(script) = &folder.scripts.teardown
                    {
                        let p = params(iteration, &cleanup_scope);
                        let h = run_hook(
                            &self.http,
                            &self.engines,
                            HookKind::Teardown,
                            &folder.path,
                            script,
                            &mut vars,
                            iteration,
                            &p,
                        )
                        .await;
                        hooks.push(h);
                    }
                }
                for folder in &chain[common..] {
                    let parent_failed = entered.iter().any(|(_, f)| *f);
                    let mut failed = parent_failed;
                    if !parent_failed && let Some(script) = &folder.scripts.setup {
                        let p = params(iteration, &scope);
                        let h = run_hook(
                            &self.http,
                            &self.engines,
                            HookKind::Setup,
                            &folder.path,
                            script,
                            &mut vars,
                            iteration,
                            &p,
                        )
                        .await;
                        failed = !h.ok;
                        hooks.push(h);
                    }
                    entered.push((folder, failed));
                }
                if entered.iter().any(|(_, f)| *f) {
                    let mut result = blank_result(iteration, ancestors, item);
                    result.skipped = true;
                    result.console.push(rigel_script::ConsoleLine {
                        level: "warn".into(),
                        message: "skipped: folder setup failed".into(),
                        source: None,
                    });
                    stats.requests += 1;
                    stats.requests_skipped += 1;
                    on_result(&result);
                    results.push(result);
                    idx += 1;
                    continue;
                }

                if (idx > 0 || iteration > 0)
                    && let Some(d) = opts.delay
                {
                    tokio::time::sleep(d).await;
                }

                // ---- parallel folder: run its consecutive requests together
                let workers = parallel_workers(opts, ancestors);
                if workers > 1 {
                    let folder_path = ancestors.last().map(|f| f.path.as_str());
                    let end = flat[idx..]
                        .iter()
                        .position(|(a, _)| a.last().map(|f| f.path.as_str()) != folder_path)
                        .map_or(flat.len(), |n| idx + n);
                    if end - idx > 1 {
                        steps += end - idx - 1;
                        let snapshot = vars.clone();
                        let jobs = flat[idx..end].iter().map(|(anc, it)| {
                            let mut v = snapshot.clone();
                            let p = params(iteration, &scope);
                            Box::pin(async move {
                                let (r, _) = self.exec_item(opts, anc, it, &mut v, &p).await;
                                (r, v)
                            })
                                as BoxFut<'_, (RequestResult, VariableScopes)>
                        });
                        let outs = join_bounded(workers, jobs.collect()).await;
                        let mut counts = false;
                        for (result, after) in outs {
                            merge_vars(&snapshot, &after, &mut vars);
                            account(&mut stats, &result);
                            counts |= result.failed() && !result.quarantined;
                            on_result(&result);
                            results.push(result);
                        }
                        if opts.bail && counts {
                            stop = true;
                            break;
                        }
                        idx = end;
                        continue;
                    }
                }

                // ---- execute, retrying failures per policy
                let (result, flow) = self
                    .exec_item(opts, ancestors, item, &mut vars, &params(iteration, &scope))
                    .await;
                let failed = result.failed();
                account(&mut stats, &result);
                on_result(&result);
                let counts = failed && !result.quarantined;
                results.push(result);
                if opts.bail && counts {
                    stop = true;
                    break;
                }

                idx = match flow {
                    Flow::Next => idx + 1,
                    Flow::Stop => break,
                    Flow::Goto(name) => match flat.iter().position(|(_, r)| r.request.name == name)
                    {
                        Some(i) => i,
                        None => break,
                    },
                };
            }

            // ---- leaving the iteration: teardown the folders still open
            while let Some((folder, _)) = entered.pop() {
                if let Some(script) = &folder.scripts.teardown {
                    let p = params(iteration, &cleanup_scope);
                    let h = run_hook(
                        &self.http,
                        &self.engines,
                        HookKind::Teardown,
                        &folder.path,
                        script,
                        &mut vars,
                        iteration,
                        &p,
                    )
                    .await;
                    hooks.push(h);
                }
            }
            if stop || was_cancelled {
                break;
            }
        }

        // ---- collection teardown and after_all: always
        if let Some(script) = &collection.root.scripts.teardown {
            let p = params(0, &cleanup_scope);
            let h = run_hook(
                &self.http,
                &self.engines,
                HookKind::Teardown,
                "collection",
                script,
                &mut vars,
                0,
                &p,
            )
            .await;
            hooks.push(h);
        }
        if let Some(script) = &opts.after_all {
            let p = params(0, &cleanup_scope);
            let h = run_hook(
                &self.http,
                &self.engines,
                HookKind::AfterAll,
                "run",
                script,
                &mut vars,
                0,
                &p,
            )
            .await;
            hooks.push(h);
        }
        stats.hooks_failed = hooks.iter().filter(|h| !h.ok).count();

        let summary = RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: collection.meta.name.clone(),
            environment: opts.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            seed,
            run_id,
            hooks,
            cancelled: was_cancelled,
            variables: vars,
        };
        (summary, log.finish())
    }
}

pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

/// Effective worker count for a request in `ancestors`: the folder must opt
/// in (`parallel = true`) unless the run applies parallelism everywhere.
fn parallel_workers(opts: &RunOptions, ancestors: &[&Folder]) -> usize {
    let opted = ancestors.last().is_some_and(|f| f.scripts.parallel);
    if opted {
        if opts.parallel > 1 {
            opts.parallel
        } else {
            DEFAULT_PARALLEL
        }
    } else if opts.parallel_all && opts.parallel > 1 {
        opts.parallel
    } else {
        1
    }
}

/// Poll `jobs` with at most `limit` in flight; outputs keep the input order.
pub async fn join_bounded<T>(limit: usize, mut jobs: Vec<BoxFut<'_, T>>) -> Vec<T> {
    let total = jobs.len();
    let mut pending: Vec<Option<BoxFut<'_, T>>> = jobs.drain(..).map(Some).collect();
    let mut out: Vec<Option<T>> = (0..total).map(|_| None).collect();
    let mut active: Vec<usize> = Vec::new();
    let mut next = 0;
    std::future::poll_fn(|cx| {
        loop {
            while active.len() < limit && next < total {
                active.push(next);
                next += 1;
            }
            let mut progressed = false;
            let mut i = 0;
            while i < active.len() {
                let k = active[i];
                let done = match pending[k].as_mut() {
                    Some(f) => match f.as_mut().poll(cx) {
                        std::task::Poll::Ready(v) => {
                            out[k] = Some(v);
                            true
                        }
                        std::task::Poll::Pending => false,
                    },
                    None => true,
                };
                if done {
                    pending[k] = None;
                    active.swap_remove(i);
                    progressed = true;
                } else {
                    i += 1;
                }
            }
            if !(progressed && next < total) {
                break;
            }
        }
        if active.is_empty() && next >= total {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.into_iter().flatten().collect()
}

/// Apply what a request changed relative to `base` onto `into`. Applied in
/// request order after a parallel folder, so the later request wins.
fn merge_vars(base: &VariableScopes, after: &VariableScopes, into: &mut VariableScopes) {
    fn scope(base: &VarMap, after: &VarMap, into: &mut VarMap) {
        for (k, v) in after {
            if base.get(k) != Some(v) {
                into.insert(k.clone(), v.clone());
            }
        }
        for k in base.keys() {
            if !after.contains_key(k) {
                into.shift_remove(k);
            }
        }
    }
    scope(&base.environment, &after.environment, &mut into.environment);
    scope(&base.data, &after.data, &mut into.data);
    scope(&base.local, &after.local, &mut into.local);
}

/// Count one finished request in `stats`.
pub(crate) fn account(stats: &mut RunStats, result: &RequestResult) {
    stats.requests += 1;
    stats.requests_skipped += usize::from(result.skipped);
    stats.requests_flaky += usize::from(result.flaky);
    if result.quarantined {
        stats.requests_quarantined += 1;
    } else {
        stats.requests_failed += usize::from(result.error.is_some());
    }
    for t in &result.tests {
        match t.status {
            TestStatus::Passed => stats.tests_passed += 1,
            TestStatus::Failed if !result.quarantined => stats.tests_failed += 1,
            TestStatus::Failed => {}
            TestStatus::Skipped => stats.tests_skipped += 1,
        }
    }
}

/// A result with nothing run yet, for steps that never reach the network.
fn blank_result(iteration: u32, ancestors: &[&Folder], item: &RequestItem) -> RequestResult {
    RequestResult {
        iteration,
        path: item.path.clone(),
        name: item.request.name.clone(),
        folders: ancestors.iter().skip(1).map(|f| f.name.clone()).collect(),
        method: item.request.method.to_uppercase(),
        url: item.request.url.clone(),
        status: None,
        status_text: String::new(),
        time_ms: 0,
        time_us: 0,
        size: 0,
        tests: vec![],
        console: vec![],
        error: None,
        skipped: false,
        visualizer: None,
        attempts: 1,
        flaky: false,
        quarantined: false,
        steps: vec![],
        failure: None,
    }
}

/// Retries and delay for a request: its own policy, else the nearest folder's
/// (collection included), else the run default.
fn retry_policy(
    ancestors: &[&Folder],
    own: &rigel_model::Scripts,
    opts: &RunOptions,
) -> (u32, Duration) {
    let found = own.retry.as_ref().or_else(|| {
        ancestors
            .iter()
            .rev()
            .find_map(|f| f.scripts.retry.as_ref())
    });
    match found {
        Some(p) => (
            p.retries,
            Duration::from_millis(
                p.delay_ms
                    .unwrap_or_else(|| opts.retry_delay.map_or(0, |d| d.as_millis() as u64)),
            ),
        ),
        None => (
            opts.retries.unwrap_or(0),
            opts.retry_delay.unwrap_or_default(),
        ),
    }
}
