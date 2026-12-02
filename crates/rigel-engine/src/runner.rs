//! Collection runner: executes requests in order with scripts, variables,
//! iterations and flow control. Used by the CLI, the desktop app and
//! server-side runner agents alike.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rigel_model::{Collection, Environment, Folder, RequestItem, RequestSettings, Script};
use rigel_script::{
    ConsoleLine, CookieEntry, Engines, Header, HostRequest, Limits, NextRequest, Phase,
    ScriptError, ScriptHost, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest, ScriptResponse,
    TestResult, TestStatus, VarMap, VariableScopes,
};
use serde::Serialize;

use crate::auth::{self, AuthContext, TokenCache};
use crate::http::{HttpClient, PreparedBody, PreparedRequest, prepare, script_view};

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

enum Flow {
    Next,
    Goto(String),
    Stop,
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
        mut on_result: impl FnMut(&RequestResult),
    ) -> RunSummary {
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

        let mut vars = VariableScopes {
            globals: opts.globals.clone(),
            collection: collection
                .meta
                .variables
                .iter()
                .filter(|v| v.enabled)
                .map(|v| (v.key.clone(), v.value.clone()))
                .collect(),
            environment: opts
                .environment
                .iter()
                .flat_map(|e| &e.variables)
                .filter(|v| v.enabled)
                .map(|v| (v.key.clone(), v.value.clone()))
                .collect(),
            data: VarMap::new(),
            local: VarMap::new(),
        };
        vars.collection.extend(opts.collection_overrides.clone());
        vars.environment.extend(opts.environment_overrides.clone());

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
                let (result, flow) = self
                    .run_one(ancestors, item, &mut vars, iteration, iterations, opts)
                    .await;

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

        RunSummary {
            collection: collection.meta.name.clone(),
            environment: opts.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            variables: vars,
        }
    }

    async fn run_script(
        &self,
        script: &Script,
        input: Arc<ScriptInput>,
        limits: Limits,
        settings: &RequestSettings,
    ) -> Result<ScriptOutput, ScriptError> {
        let engines = self.engines.clone();
        let code = script.code.clone();
        let lang = script.lang;
        // `pm.sendRequest` and `pm.cookies` go through the same client (jar,
        // TLS, proxy) as the request itself.
        let host: Arc<dyn ScriptHost> = Arc::new(RunnerHost {
            http: self.http.clone(),
            settings: settings.clone(),
            handle: tokio::runtime::Handle::current(),
        });
        // Scripts are CPU-bound; keep them off the async worker threads.
        tokio::task::spawn_blocking(move || {
            engines.run_with_host(lang, &code, &input, &limits, Some(host))
        })
        .await
        .unwrap_or_else(|e| Err(ScriptError::Internal(e.to_string())))
    }

    async fn run_one(
        &self,
        ancestors: &[&Folder],
        item: &RequestItem,
        vars: &mut VariableScopes,
        iteration: u32,
        iteration_count: u32,
        opts: &RunOptions,
    ) -> (RequestResult, Flow) {
        let req = &item.request;
        let info = ScriptInfo {
            request_name: req.name.clone(),
            request_path: item.path.clone(),
            iteration,
            iteration_count,
            environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
        };
        let mut result = RequestResult {
            iteration,
            path: item.path.clone(),
            name: req.name.clone(),
            folders: ancestors.iter().skip(1).map(|f| f.name.clone()).collect(),
            method: req.method.to_uppercase(),
            url: req.url.clone(),
            status: None,
            status_text: String::new(),
            time_ms: 0,
            size: 0,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
        };
        let mut next: Option<NextRequest> = None;
        let mut skip = false;

        // ---- pre-request scripts: collection → folders → request
        let mut view = script_view(req);
        let pre: Vec<&Script> = ancestors
            .iter()
            .filter_map(|f| f.scripts.pre_request.as_ref())
            .chain(req.scripts.pre_request.as_ref())
            .collect();
        for script in pre {
            let input = Arc::new(ScriptInput {
                phase: Phase::PreRequest,
                variables: vars.clone(),
                request: view.clone(),
                response: None,
                info: info.clone(),
            });
            match self
                .run_script(script, input, opts.script_limits, &req.settings)
                .await
            {
                Ok(out) => {
                    *vars = out.variables;
                    view = out.request;
                    result.console.extend(out.console);
                    result.tests.extend(out.tests);
                    skip |= out.skip_request;
                    if out.next_request.is_some() {
                        next = out.next_request;
                    }
                    if let Some(e) = out.error {
                        result.error = Some(format!("pre-request script: {e}"));
                        break;
                    }
                }
                Err(e) => {
                    result.error = Some(format!("pre-request script: {e}"));
                    break;
                }
            }
        }
        result.method = view.method.clone();
        result.url = view.url.clone();

        if result.error.is_some() || skip {
            result.skipped = skip && result.error.is_none();
            return (result, flow_of(next));
        }

        // ---- send
        let effective_auth = Collection::effective_auth(ancestors, req);
        let (mut prepared, display_url) = match prepare(
            req,
            &view,
            effective_auth,
            vars,
            &opts.base_dir,
            opts.allow_outside_files,
        )
        .await
        {
            Ok(p) => p,
            Err(e) => {
                result.error = Some(e.to_string());
                return (result, flow_of(next));
            }
        };
        let resolved_auth = auth::resolve(effective_auth, vars);
        let auth_ctx = AuthContext {
            http: &self.http,
            tokens: &self.tokens,
            interactive: opts.interactive,
        };
        if let Err(e) = auth::apply(&resolved_auth, &mut prepared, &auth_ctx).await {
            result.error = Some(e.to_string());
            return (result, flow_of(next));
        }
        result.method = prepared.method.clone();
        // Report the URL as it was before credentials were added to the query.
        result.url = display_url;

        let mut response = match self.http.send(&prepared, &req.settings).await {
            Ok(r) => r,
            Err(e) => {
                result.error = Some(e.to_string());
                return (result, flow_of(next));
            }
        };
        if response.status == 401 {
            match auth::challenge(&resolved_auth, &prepared, &response, &auth_ctx).await {
                Ok(Some(retry)) => match self.http.send(&retry, &req.settings).await {
                    Ok(r) => {
                        response = r;
                        prepared = retry;
                    }
                    Err(e) => {
                        result.error = Some(e.to_string());
                        return (result, flow_of(next));
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    result.error = Some(e.to_string());
                    return (result, flow_of(next));
                }
            }
        }
        result.status = Some(response.status);
        result.status_text = response.status_text.clone();
        result.time_ms = response.timing.total_ms;
        result.size = response.body.len() as u64;

        // ---- test scripts: collection → folders → request
        let tests: Vec<&Script> = ancestors
            .iter()
            .filter_map(|f| f.scripts.tests.as_ref())
            .chain(req.scripts.tests.as_ref())
            .collect();
        if !tests.is_empty() {
            let response_view = ScriptResponse {
                code: response.status,
                status: response.status_text.clone(),
                headers: response.headers.clone(),
                body: String::from_utf8_lossy(&response.body).into_owned(),
                response_time_ms: response.timing.total_ms,
                size: response.body.len() as u64,
            };
            // Built once; only `variables` changes between scripts.
            let mut input = Arc::new(ScriptInput {
                phase: Phase::Test,
                variables: vars.clone(),
                request: request_view(&prepared),
                response: Some(response_view),
                info: info.clone(),
            });
            for script in tests {
                // The previous script's Arc clone is gone, so this never copies.
                Arc::make_mut(&mut input).variables = vars.clone();
                match self
                    .run_script(script, input.clone(), opts.script_limits, &req.settings)
                    .await
                {
                    Ok(out) => {
                        *vars = out.variables;
                        result.console.extend(out.console);
                        result.tests.extend(out.tests);
                        if out.next_request.is_some() {
                            next = out.next_request;
                        }
                        if let Some(e) = out.error {
                            result.error = Some(format!("test script: {e}"));
                            break;
                        }
                    }
                    Err(e) => {
                        result.error = Some(format!("test script: {e}"));
                        break;
                    }
                }
            }
        }

        (result, flow_of(next))
    }
}

/// The script sandbox's window to the outside: requests and cookies, served
/// by the runner's own [`HttpClient`]. It is called from a blocking thread,
/// so `block_on` never stalls an async worker.
struct RunnerHost {
    http: HttpClient,
    settings: RequestSettings,
    handle: tokio::runtime::Handle,
}

impl RunnerHost {
    fn parse(url: &str) -> Result<reqwest::Url, String> {
        reqwest::Url::parse(url).map_err(|e| format!("invalid URL {url:?}: {e}"))
    }
}

impl ScriptHost for RunnerHost {
    fn send(&self, req: HostRequest, timeout: Duration) -> Result<ScriptResponse, String> {
        let prepared = PreparedRequest {
            method: req.method.to_uppercase(),
            url: req.url,
            headers: req.headers,
            body: match req.body {
                Some(b) => PreparedBody::Bytes(b.into()),
                None => PreparedBody::None,
            },
        };
        let settings = RequestSettings {
            timeout_ms: Some(timeout.as_millis().max(1) as u64),
            ..self.settings.clone()
        };
        let res = self
            .handle
            .block_on(self.http.send(&prepared, &settings))
            .map_err(|e| e.to_string())?;
        Ok(ScriptResponse {
            code: res.status,
            status: res.status_text,
            headers: res.headers,
            body: String::from_utf8_lossy(&res.body).into_owned(),
            response_time_ms: res.timing.total_ms,
            size: res.body.len() as u64,
        })
    }

    fn cookies(&self, url: &str) -> Result<Vec<CookieEntry>, String> {
        use reqwest::cookie::CookieStore;
        let url = Self::parse(url)?;
        let header = self.http.cookie_jar().cookies(&url);
        let line = header.as_ref().and_then(|h| h.to_str().ok()).unwrap_or("");
        Ok(line
            .split("; ")
            .filter_map(|kv| kv.split_once('='))
            .map(|(n, v)| CookieEntry {
                name: n.to_owned(),
                value: v.to_owned(),
            })
            .collect())
    }

    fn set_cookie(&self, url: &str, set_cookie: &str) -> Result<(), String> {
        self.http
            .cookie_jar()
            .add_cookie_str(set_cookie, &Self::parse(url)?);
        Ok(())
    }

    fn remove_cookie(&self, url: &str, name: &str) -> Result<(), String> {
        // The jar cannot list attributes, so expire the cookie at every path
        // prefix of the URL (a cookie can only apply from one of them).
        let url = Self::parse(url)?;
        let mut path = String::new();
        let mut paths = vec!["/".to_owned()];
        for seg in url.path().split('/').filter(|s| !s.is_empty()) {
            path.push('/');
            path.push_str(seg);
            paths.push(path.clone());
        }
        for p in paths {
            self.http.cookie_jar().add_cookie_str(
                &format!("{name}=; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path={p}"),
                &url,
            );
        }
        Ok(())
    }
}

fn flow_of(next: Option<NextRequest>) -> Flow {
    match next {
        None => Flow::Next,
        Some(NextRequest { name: None }) => Flow::Stop,
        Some(NextRequest { name: Some(n) }) => Flow::Goto(n),
    }
}

fn request_view(p: &PreparedRequest) -> ScriptRequest {
    ScriptRequest {
        method: p.method.clone(),
        url: p.url.clone(),
        headers: p
            .headers
            .iter()
            .map(|h| Header {
                key: h.key.clone(),
                value: h.value.clone(),
            })
            .collect(),
        body: match &p.body {
            PreparedBody::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        },
    }
}
