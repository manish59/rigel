//! Single-request execution: the per-request pipeline shared by the
//! collection [`Runner`](crate::Runner) and one-off sends (the desktop app).
//!
//! Pipeline: pre-request scripts (collection, folders, request), prepare,
//! auth, send with 401 challenge retry, test scripts.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rigel_model::{
    Collection, Environment, Folder, Item, NetworkSettings, Request, RequestSettings, Script,
};
use rigel_script::{
    CookieEntry, Engines, Header, HostRequest, Limits, NextRequest, Phase, ScriptError, ScriptHost,
    ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest, ScriptResponse, VarMap, VariableScopes,
    Visualizer,
};

use crate::auth::{self, AuthContext, TokenCache};
use crate::http::{
    HttpClient, HttpResponse, PreparedBody, PreparedRequest, Timing, prepare, script_view,
};
use crate::runner::RequestResult;

/// Options for sending one request outside a collection run.
#[derive(Debug, Clone)]
pub struct SendOptions {
    /// Selected environment (its enabled variables seed the environment scope).
    pub environment: Option<Environment>,
    /// Environment values that override the environment file (resolved secrets).
    pub environment_overrides: VarMap,
    /// Global variables.
    pub globals: VarMap,
    /// Collection variable values that override the collection file.
    pub collection_overrides: VarMap,
    /// Collection root, for resolving file uploads.
    pub base_dir: PathBuf,
    /// Allow upload paths that are absolute or resolve outside `base_dir`.
    pub allow_outside_files: bool,
    /// Limits applied to every script.
    pub script_limits: Limits,
    /// Allow auth flows that need a human (browser login, device code).
    pub interactive: bool,
    /// Run pre-request and test scripts.
    pub run_scripts: bool,
    /// Default proxy/TLS/protocol settings for the client.
    pub network: Option<NetworkSettings>,
    /// Shared OAuth token cache; a fresh one is used when `None`.
    pub tokens: Option<Arc<TokenCache>>,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            environment: None,
            environment_overrides: VarMap::new(),
            globals: VarMap::new(),
            collection_overrides: VarMap::new(),
            base_dir: PathBuf::from("."),
            allow_outside_files: false,
            script_limits: Limits::default(),
            interactive: false,
            run_scripts: true,
            network: None,
            tokens: None,
        }
    }
}

/// A complete response: head, body (shared, never copied) and timings.
#[derive(Debug, Clone)]
pub struct FullResponse {
    /// HTTP status code.
    pub status: u16,
    /// Reason phrase.
    pub status_text: String,
    /// Protocol version (`HTTP/1.1`, `HTTP/2`).
    pub http_version: String,
    /// URL after redirects.
    pub final_url: String,
    /// Response headers in wire order.
    pub headers: Vec<Header>,
    /// Response body.
    pub body: Bytes,
    /// Total time in milliseconds.
    pub time_ms: u64,
    /// Body size in bytes.
    pub size: u64,
    /// Per-phase timings.
    pub timings: Timing,
}

impl From<HttpResponse> for FullResponse {
    fn from(r: HttpResponse) -> Self {
        Self {
            status: r.status,
            status_text: r.status_text,
            http_version: r.http_version,
            final_url: r.final_url,
            headers: r.headers,
            time_ms: r.timing.total_ms,
            size: r.body.len() as u64,
            body: r.body,
            timings: r.timing,
        }
    }
}

/// Everything one send produced.
#[derive(Debug, Clone)]
pub struct SendOutcome {
    /// The response, when the request got that far.
    pub response: Option<FullResponse>,
    /// Status, tests, console and error, as the runner reports them.
    pub result: RequestResult,
    /// `pm.visualizer.set` output, if any.
    pub visualizer: Option<Visualizer>,
    /// Variable scopes after scripts ran.
    pub variables: VariableScopes,
}

/// What happens after a request, per `pm.execution.setNextRequest`.
pub(crate) enum Flow {
    Next,
    Goto(String),
    Stop,
}

/// Per-request knobs shared by the runner and `send_one`.
pub(crate) struct ExecParams<'a> {
    pub script_limits: Limits,
    pub base_dir: &'a std::path::Path,
    pub allow_outside_files: bool,
    pub interactive: bool,
    pub run_scripts: bool,
    pub environment_name: Option<String>,
    pub iteration: u32,
    pub iteration_count: u32,
}

/// Output of the shared pipeline.
pub(crate) struct Exec {
    pub result: RequestResult,
    pub flow: Flow,
    pub response: Option<HttpResponse>,
}

/// Build the variable scopes a run or send starts from.
pub(crate) fn initial_scopes(
    collection: &Collection,
    environment: Option<&Environment>,
    globals: &VarMap,
    environment_overrides: &VarMap,
    collection_overrides: &VarMap,
) -> VariableScopes {
    let mut vars = VariableScopes {
        globals: globals.clone(),
        collection: collection
            .meta
            .variables
            .iter()
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        environment: environment
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        data: VarMap::new(),
        local: VarMap::new(),
    };
    vars.collection.extend(collection_overrides.clone());
    vars.environment.extend(environment_overrides.clone());
    vars
}

/// Folders from the collection root down to the one holding `path`. Stops at
/// the first folder that does not exist (an unsaved draft may sit anywhere).
pub(crate) fn ancestors_of<'a>(collection: &'a Collection, path: &str) -> Vec<&'a Folder> {
    let mut out = vec![&collection.root];
    let segs: Vec<&str> = path.split('/').collect();
    let dirs = &segs[..segs.len().saturating_sub(1)];
    let mut prefix = String::new();
    let mut cur = &collection.root;
    for seg in dirs {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        let next = cur.items.iter().find_map(|i| match i {
            Item::Folder(f) if f.path == prefix => Some(f),
            _ => None,
        });
        match next {
            Some(f) => {
                out.push(f);
                cur = f;
            }
            None => break,
        }
    }
    out
}

/// Send `request` (may be an unsaved draft) at `path` inside `collection`,
/// running inherited auth and collection/folder/request scripts exactly as
/// the runner does.
///
/// `engines` is an `Arc` because scripts run on blocking threads.
pub async fn send_one(
    http: &HttpClient,
    engines: &Arc<Engines>,
    collection: &Collection,
    path: &str,
    request: &Request,
    opts: &SendOptions,
) -> anyhow::Result<SendOutcome> {
    if let Some(n) = &opts.network {
        http.set_network(n.clone());
    }
    let ancestors = ancestors_of(collection, path);
    let mut vars = initial_scopes(
        collection,
        opts.environment.as_ref(),
        &opts.globals,
        &opts.environment_overrides,
        &opts.collection_overrides,
    );
    let local_tokens;
    let tokens: &TokenCache = match &opts.tokens {
        Some(t) => t,
        None => {
            local_tokens = TokenCache::default();
            &local_tokens
        }
    };
    let params = ExecParams {
        script_limits: opts.script_limits,
        base_dir: &opts.base_dir,
        allow_outside_files: opts.allow_outside_files,
        interactive: opts.interactive,
        run_scripts: opts.run_scripts,
        environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
        iteration: 0,
        iteration_count: 1,
    };
    let exec = execute_request(
        http, engines, tokens, &ancestors, path, request, &mut vars, &params,
    )
    .await;
    Ok(SendOutcome {
        visualizer: exec.result.visualizer.clone(),
        response: exec.response.map(FullResponse::from),
        result: exec.result,
        variables: vars,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_request(
    http: &HttpClient,
    engines: &Arc<Engines>,
    tokens: &TokenCache,
    ancestors: &[&Folder],
    path: &str,
    req: &Request,
    vars: &mut VariableScopes,
    p: &ExecParams<'_>,
) -> Exec {
    let info = ScriptInfo {
        request_name: req.name.clone(),
        request_path: path.to_owned(),
        iteration: p.iteration,
        iteration_count: p.iteration_count,
        environment_name: p.environment_name.clone(),
    };
    let mut result = RequestResult {
        iteration: p.iteration,
        path: path.to_owned(),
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
        visualizer: None,
    };
    let mut next: Option<NextRequest> = None;
    let mut skip = false;
    let fail = |mut result: RequestResult, next, error: String| {
        result.error = Some(error);
        Exec {
            result,
            flow: flow_of(next),
            response: None,
        }
    };

    // ---- pre-request scripts: collection -> folders -> request
    let mut view = script_view(req);
    if p.run_scripts {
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
            match run_script(http, engines, script, input, p.script_limits, &req.settings).await {
                Ok(out) => {
                    *vars = out.variables;
                    view = out.request;
                    result.console.extend(out.console);
                    result.tests.extend(out.tests);
                    skip |= out.skip_request;
                    if out.next_request.is_some() {
                        next = out.next_request;
                    }
                    if out.visualizer.is_some() {
                        result.visualizer = out.visualizer;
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
    }
    result.method = view.method.clone();
    result.url = view.url.clone();

    if result.error.is_some() || skip {
        result.skipped = skip && result.error.is_none();
        return Exec {
            result,
            flow: flow_of(next),
            response: None,
        };
    }

    // ---- send
    let effective_auth = Collection::effective_auth(ancestors, req);
    let (mut prepared, display_url) = match prepare(
        req,
        &view,
        effective_auth,
        vars,
        p.base_dir,
        p.allow_outside_files,
    )
    .await
    {
        Ok(x) => x,
        Err(e) => return fail(result, next, e.to_string()),
    };
    let resolved_auth = auth::resolve(effective_auth, vars);
    let auth_ctx = AuthContext {
        http,
        tokens,
        interactive: p.interactive,
    };
    if let Err(e) = auth::apply(&resolved_auth, &mut prepared, &auth_ctx).await {
        return fail(result, next, e.to_string());
    }
    result.method = prepared.method.clone();
    // Report the URL as it was before credentials were added to the query.
    result.url = display_url;

    let mut response = match http.send(&prepared, &req.settings).await {
        Ok(r) => r,
        Err(e) => return fail(result, next, e.to_string()),
    };
    if response.status == 401 {
        match auth::challenge(&resolved_auth, &prepared, &response, &auth_ctx).await {
            Ok(Some(retry)) => match http.send(&retry, &req.settings).await {
                Ok(r) => {
                    response = r;
                    prepared = retry;
                }
                Err(e) => return fail(result, next, e.to_string()),
            },
            Ok(None) => {}
            Err(e) => return fail(result, next, e.to_string()),
        }
    }
    result.status = Some(response.status);
    result.status_text = response.status_text.clone();
    result.time_ms = response.timing.total_ms;
    result.size = response.body.len() as u64;

    // ---- test scripts: collection -> folders -> request
    let tests: Vec<&Script> = if p.run_scripts {
        ancestors
            .iter()
            .filter_map(|f| f.scripts.tests.as_ref())
            .chain(req.scripts.tests.as_ref())
            .collect()
    } else {
        vec![]
    };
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
            match run_script(
                http,
                engines,
                script,
                input.clone(),
                p.script_limits,
                &req.settings,
            )
            .await
            {
                Ok(out) => {
                    *vars = out.variables;
                    result.console.extend(out.console);
                    result.tests.extend(out.tests);
                    if out.next_request.is_some() {
                        next = out.next_request;
                    }
                    if out.visualizer.is_some() {
                        result.visualizer = out.visualizer;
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

    Exec {
        result,
        flow: flow_of(next),
        response: Some(response),
    }
}

async fn run_script(
    http: &HttpClient,
    engines: &Arc<Engines>,
    script: &Script,
    input: Arc<ScriptInput>,
    limits: Limits,
    settings: &RequestSettings,
) -> Result<ScriptOutput, ScriptError> {
    let engines = engines.clone();
    let code = script.code.clone();
    let lang = script.lang;
    // `pm.sendRequest` and `pm.cookies` go through the same client (jar,
    // TLS, proxy) as the request itself.
    let host: Arc<dyn ScriptHost> = Arc::new(RunnerHost {
        http: http.clone(),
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
