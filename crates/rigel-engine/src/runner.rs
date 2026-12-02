//! Collection runner: executes requests in order with scripts, variables,
//! iterations and flow control. Used by the CLI, the desktop app and
//! server-side runner agents alike.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rigel_model::{Collection, Environment, Folder, NetworkSettings, RequestItem};
use rigel_script::{
    ConsoleLine, Engines, Limits, TestResult, TestStatus, VarMap, VariableScopes, Visualizer,
};
use serde::Serialize;

use crate::auth::TokenCache;
use crate::http::HttpClient;
use crate::single::{
    ExecParams, Flow, RunRuntime, RuntimeLog, SendGuard, execute_request, initial_scopes,
    secret_keys,
};

/// Hard cap on executed requests per iteration, so `setNextRequest`
/// loops cannot run forever.
const MAX_STEPS_PER_ITERATION: usize = 10_000;

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub environment: Option<Environment>,
    /// Extra environment values that override the environment file
    /// (CLI `--env-var`, resolved secrets).
    pub environment_overrides: VarMap,
    pub globals: VarMap,
    /// Number of iterations. `0` means one per data row (or 1 without data).
    pub iterations: u32,
    /// Iteration data rows (CSV/JSON). Cycled if `iterations` exceeds them.
    pub data: Vec<VarMap>,
    /// Run only this folder or request (matched by path or name).
    pub only: Option<String>,
    /// Stop at the first failed request or test.
    pub bail: bool,
    /// Pause between requests.
    pub delay: Option<Duration>,
    pub script_limits: Limits,
    /// Collection root, for resolving file uploads.
    pub base_dir: PathBuf,
    /// Allow upload paths that are absolute or resolve outside `base_dir`.
    pub allow_outside_files: bool,
    /// Collection variable values that override the collection file
    /// (resolved secrets).
    pub collection_overrides: VarMap,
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
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            environment: None,
            environment_overrides: VarMap::new(),
            globals: VarMap::new(),
            iterations: 0,
            data: vec![],
            only: None,
            bail: false,
            delay: None,
            script_limits: Limits::default(),
            base_dir: PathBuf::from("."),
            allow_outside_files: false,
            collection_overrides: VarMap::new(),
            max_steps_per_iteration: MAX_STEPS_PER_ITERATION,
            interactive: false,
            network: None,
            guard: None,
            capture: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestResult {
    pub iteration: u32,
    pub path: String,
    pub name: String,
    /// Folder names from the collection root (exclusive) to the request.
    pub folders: Vec<String>,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub status_text: String,
    pub time_ms: u64,
    pub size: u64,
    pub tests: Vec<TestResult>,
    pub console: Vec<ConsoleLine>,
    pub error: Option<String>,
    pub skipped: bool,
    /// `pm.visualizer.set` output, if a script set one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visualizer: Option<Visualizer>,
}

impl RequestResult {
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.tests.iter().any(|t| t.status == TestStatus::Failed)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunStats {
    pub iterations: u32,
    pub requests: usize,
    pub requests_failed: usize,
    pub requests_skipped: usize,
    pub tests_passed: usize,
    pub tests_failed: usize,
    pub tests_skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    pub collection: String,
    pub environment: Option<String>,
    pub results: Vec<RequestResult>,
    pub stats: RunStats,
    pub duration_ms: u64,
    /// Variable state at the end of the run (for `--export-environment`).
    #[serde(skip)]
    pub variables: VariableScopes,
}

impl RunSummary {
    pub fn success(&self) -> bool {
        self.stats.requests_failed == 0 && self.stats.tests_failed == 0
    }
}

#[derive(Clone)]
pub struct Runner {
    http: HttpClient,
    engines: Arc<Engines>,
    tokens: Arc<TokenCache>,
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
        mut on_result: impl FnMut(&RequestResult),
    ) -> (RunSummary, RunRuntime) {
        let log = Arc::new(RuntimeLog::default());
        let keys = Arc::new(secret_keys(collection, opts.environment.as_ref()));
        let started = Instant::now();
        let flat: Vec<(Vec<&Folder>, &RequestItem)> = collection
            .flatten()
            .into_iter()
            .filter(|(anc, item)| match &opts.only {
                None => true,
                Some(sel) => {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                }
            })
            .collect();

        self.http.set_base_dir(opts.base_dir.clone());
        if let Some(n) = &opts.network {
            self.http.set_network(n.clone());
        }
        let mut vars = initial_scopes(
            collection,
            opts.environment.as_ref(),
            &opts.globals,
            &opts.environment_overrides,
            &opts.collection_overrides,
        );

        let iterations = match (opts.iterations, opts.data.len()) {
            (0, 0) => 1,
            (0, rows) => rows as u32,
            (n, _) => n,
        };

        let mut results = Vec::new();
        let mut stats = RunStats {
            iterations,
            ..Default::default()
        };
        'outer: for iteration in 0..iterations {
            vars.data = if opts.data.is_empty() {
                VarMap::new()
            } else {
                opts.data[iteration as usize % opts.data.len()].clone()
            };

            let mut idx = 0;
            let mut steps = 0;
            while idx < flat.len() {
                steps += 1;
                if steps > opts.max_steps_per_iteration {
                    let (ancestors, item) = &flat[idx];
                    let result = RequestResult {
                        iteration,
                        path: item.path.clone(),
                        name: item.request.name.clone(),
                        folders: ancestors.iter().skip(1).map(|f| f.name.clone()).collect(),
                        method: item.request.method.to_uppercase(),
                        url: item.request.url.clone(),
                        status: None,
                        status_text: String::new(),
                        time_ms: 0,
                        size: 0,
                        tests: vec![],
                        console: vec![],
                        error: Some(format!(
                            "setNextRequest loop exceeded {} steps",
                            opts.max_steps_per_iteration
                        )),
                        skipped: false,
                        visualizer: None,
                    };
                    stats.requests += 1;
                    stats.requests_failed += 1;
                    on_result(&result);
                    results.push(result);
                    if opts.bail {
                        break 'outer;
                    }
                    break;
                }
                if (idx > 0 || iteration > 0)
                    && let Some(d) = opts.delay
                {
                    tokio::time::sleep(d).await;
                }
                let (ancestors, item) = &flat[idx];
                let exec = execute_request(
                    &self.http,
                    &self.engines,
                    &self.tokens,
                    ancestors,
                    &item.path,
                    &item.request,
                    &mut vars,
                    &ExecParams {
                        script_limits: opts.script_limits,
                        base_dir: &opts.base_dir,
                        allow_outside_files: opts.allow_outside_files,
                        interactive: opts.interactive,
                        run_scripts: true,
                        environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
                        iteration,
                        iteration_count: iterations,
                        guard: opts.guard.clone(),
                        capture: opts.capture.clone(),
                        log: log.clone(),
                        secret_keys: keys.clone(),
                    },
                )
                .await;
                let (result, flow) = (exec.result, exec.flow);

                stats.requests += 1;
                stats.requests_failed += usize::from(result.error.is_some());
                stats.requests_skipped += usize::from(result.skipped);
                for t in &result.tests {
                    match t.status {
                        TestStatus::Passed => stats.tests_passed += 1,
                        TestStatus::Failed => stats.tests_failed += 1,
                        TestStatus::Skipped => stats.tests_skipped += 1,
                    }
                }
                on_result(&result);
                let failed = result.failed();
                results.push(result);
                if opts.bail && failed {
                    break 'outer;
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
        }

        let summary = RunSummary {
            collection: collection.meta.name.clone(),
            environment: opts.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            variables: vars,
        };
        (summary, log.finish())
    }
}
