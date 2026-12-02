//! The MCP server: tools, guardrails, masking and audit wired together.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::RegexBuilder;
use rigel_engine::auth::{self, AuthContext, TokenCache};
use rigel_engine::http::{prepare, script_view};
use rigel_engine::{HttpClient, HttpResponse, PreparedBody, RunOptions, Runner, interpolate};
use rigel_model::fs::load_collection;
use rigel_model::{Auth, Body, Collection, Environment, Folder, Item, Request};
use rigel_script::{Engines, TestStatus, VarMap, VariableScopes};
use rigel_workspace::{ResponseCache, ResponseMeta, ResponseRef};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::service::ElicitationError;
use rmcp::{Peer, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{Audit, AuditEntry, now_ms};
use crate::policy::{Decision, EffectivePolicy, RateLimiter, default_advisory};
use crate::redact::{Redactor, is_sensitive_header};
use crate::shape;

/// Default cap on bytes of content returned by `get_response`.
const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024;
/// Bodies at most this large are returned inline instead of summarised.
const INLINE_BODY_BYTES: usize = 1024;
/// Response handles kept per server.
const MAX_HANDLES: usize = 512;

/// Server configuration.
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// Collection directories the agent may use.
    pub collections: Vec<PathBuf>,
    /// Directory for the response cache.
    pub cache_dir: PathBuf,
    /// Directory holding `agent-history.jsonl`.
    pub data_dir: PathBuf,
    /// User-level policy file (`~/.config/rigel/agent-policy.toml`).
    pub user_policy: Option<PathBuf>,
    /// Default request timeout.
    pub request_timeout: Duration,
    /// Response cache size bound.
    pub max_cache_bytes: u64,
}

impl McpConfig {
    /// Defaults from the OS app directories.
    pub fn with_defaults(collections: Vec<PathBuf>) -> Self {
        let dirs = directories::ProjectDirs::from("dev", "rigel", "Rigel");
        Self {
            collections,
            cache_dir: dirs
                .as_ref()
                .map_or_else(
                    || std::env::temp_dir().join("rigel"),
                    |d| d.cache_dir().to_owned(),
                )
                .join("agent-responses"),
            data_dir: dirs.as_ref().map_or_else(
                || std::env::temp_dir().join("rigel"),
                |d| d.data_dir().to_owned(),
            ),
            user_policy: directories::BaseDirs::new()
                .map(|b| b.home_dir().join(".config/rigel/agent-policy.toml")),
            request_timeout: Duration::from_secs(30),
            max_cache_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Clone)]
struct Entry {
    r: ResponseRef,
    redactor: Redactor,
}

#[derive(Default)]
struct Store {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
    counter: u64,
}

struct Inner {
    cfg: McpConfig,
    http: HttpClient,
    tokens: TokenCache,
    cache: ResponseCache,
    store: Mutex<Store>,
    limiter: Mutex<RateLimiter>,
    audit: Audit,
}

/// The Rigel MCP server (cheap to clone; one per session).
#[derive(Clone)]
pub struct RigelMcp {
    inner: Arc<Inner>,
    tool_router: ToolRouter<Self>,
}

// ---------------------------------------------------------------------------
// Tool arguments
// ---------------------------------------------------------------------------

/// Arguments for tools that only need a collection.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CollectionArgs {
    /// Collection name or path (optional when only one is served).
    pub collection: Option<String>,
}

/// Arguments for `describe_request`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DescribeArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Request path from `list_requests` (preferred).
    pub path: Option<String>,
    /// Request name (when the path is not known).
    pub name: Option<String>,
    /// Environment to preview the policy decision for.
    pub env: Option<String>,
}

/// Arguments for `run_request`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunRequestArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Request path from `list_requests` (preferred).
    pub path: Option<String>,
    /// Request name (when the path is not known).
    pub name: Option<String>,
    /// Environment name.
    pub env: Option<String>,
    /// Variable overrides, e.g. {"user_id": "42"}.
    pub vars: Option<BTreeMap<String, String>>,
    /// Timeout in milliseconds.
    pub timeout: Option<u64>,
}

/// Arguments for `get_response`. Give exactly one of the selectors.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetResponseArgs {
    /// Handle returned by `run_request`.
    pub response_id: String,
    /// JSONPath subset: `$.a.b[0]`, `$.items[*].id`, `$..name`, `$.xs[-1]`, `$.xs[0:5]`.
    pub jsonpath: Option<String>,
    /// Byte range of the body: `START-END` (inclusive) or `START+LENGTH`.
    pub range: Option<String>,
    /// Return all response headers (secrets masked).
    pub headers: Option<bool>,
    /// Regex; returns matching lines with line numbers.
    pub grep: Option<String>,
}

/// Arguments for `run_collection`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunCollectionArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Folder (path or name) or a single request to run; whole collection if omitted.
    pub folder: Option<String>,
    /// Environment name.
    pub env: Option<String>,
    /// Iterations (default 1).
    pub iterations: Option<u32>,
    /// Variable overrides.
    pub vars: Option<BTreeMap<String, String>>,
}

/// Arguments for `history`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct HistoryArgs {
    /// How many calls to return (default 10, max 100).
    pub limit: Option<usize>,
    /// Include calls from other agents (default: only this agent).
    pub all_agents: Option<bool>,
}

/// Human confirmation prompt shape.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Approval {
    /// Approve sending this request.
    pub approve: bool,
}
rmcp::elicit_safe!(Approval);

// ---------------------------------------------------------------------------
// Call bookkeeping
// ---------------------------------------------------------------------------

struct Call {
    tool: &'static str,
    request: Option<String>,
    env: Option<String>,
    status: Option<u16>,
    decision: String,
    redactor: Redactor,
}

impl Call {
    fn new(tool: &'static str) -> Self {
        Self {
            tool,
            request: None,
            env: None,
            status: None,
            decision: "allow".into(),
            redactor: Redactor::new(),
        }
    }
}

fn agent_name(peer: &Peer<RoleServer>) -> String {
    peer.peer_info()
        .map_or_else(|| "unknown".into(), |i| i.client_info.name.clone())
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
}

fn is_secret_field(ty: &str, field: &str) -> bool {
    if field.ends_with("_url") || field.ends_with("_uri") {
        return false;
    }
    if ty == "api_key" {
        return field == "value";
    }
    field == "key"
        || field == "access_key"
        || ["secret", "password", "token", "private_key"]
            .iter()
            .any(|k| field.contains(k))
}

/// Literal secret strings in an auth configuration.
fn auth_secrets(auth: &Auth) -> Vec<String> {
    let Ok(Value::Object(o)) = serde_json::to_value(auth) else {
        return vec![];
    };
    let ty = o
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    o.iter()
        .filter(|(k, _)| is_secret_field(&ty, k))
        .filter_map(|(_, v)| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty() && !s.contains("{{"))
        .collect()
}

/// `auth` with every secret field that is a literal replaced by a mask;
/// `{{refs}}` are kept.
fn auth_view(auth: &Auth) -> Value {
    let Ok(Value::Object(mut o)) = serde_json::to_value(auth) else {
        return json!({"type": "unknown"});
    };
    let ty = o
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    for (k, v) in o.iter_mut() {
        if is_secret_field(&ty, k)
            && let Value::String(s) = v
            && !s.is_empty()
            && !s.contains("{{")
        {
            *v = json!("[REDACTED]");
        }
    }
    Value::Object(o)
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

struct Scopes {
    vars: VariableScopes,
    env: Option<Environment>,
    env_overrides: VarMap,
    collection_overrides: VarMap,
    redactor: Redactor,
}

fn build_scopes(
    c: &Collection,
    env_name: Option<&str>,
    agent_vars: &BTreeMap<String, String>,
) -> Result<Scopes, String> {
    let env = match env_name {
        None => None,
        Some(n) => Some(c.environment(n).cloned().ok_or_else(|| {
            let names: Vec<_> = c.environments.iter().map(|e| e.name.as_str()).collect();
            format!(
                "no environment named {n:?} (available: {})",
                names.join(", ")
            )
        })?),
    };
    let mut redactor = Redactor::new();
    let mut env_overrides = VarMap::new();
    let mut collection_overrides = VarMap::new();
    if let Some(e) = &env {
        for v in e.variables.iter().filter(|v| v.secret && v.enabled) {
            if v.value.is_empty()
                && let Ok(val) = std::env::var(secret_env_name(&v.key))
            {
                env_overrides.insert(v.key.clone(), val);
            }
        }
    }
    for v in c.meta.variables.iter().filter(|v| v.secret && v.enabled) {
        if v.value.is_empty()
            && let Ok(val) = std::env::var(secret_env_name(&v.key))
        {
            collection_overrides.insert(v.key.clone(), val);
        }
    }
    for (k, v) in agent_vars {
        env_overrides.insert(k.clone(), v.clone());
    }
    let mut vars = VariableScopes {
        collection: c
            .meta
            .variables
            .iter()
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        environment: env
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        ..Default::default()
    };
    vars.collection.extend(collection_overrides.clone());
    vars.environment.extend(env_overrides.clone());
    // Every secret variable's *effective* value is masked everywhere.
    for v in c.meta.variables.iter().filter(|v| v.secret) {
        if let Some(val) = vars.collection.get(&v.key) {
            redactor.add(val);
        }
    }
    for v in env.iter().flat_map(|e| &e.variables).filter(|v| v.secret) {
        if let Some(val) = vars.environment.get(&v.key) {
            redactor.add(val);
        }
    }
    // Literal credentials written into request/folder auth are secret too.
    fn walk(f: &Folder, vars: &VariableScopes, r: &mut Redactor) {
        r.extend(
            auth_secrets(&auth::resolve(&f.auth, vars))
                .iter()
                .map(String::as_str),
        );
        for it in &f.items {
            match it {
                Item::Folder(sub) => walk(sub, vars, r),
                Item::Request(ri) => r.extend(
                    auth_secrets(&auth::resolve(&ri.request.auth, vars))
                        .iter()
                        .map(String::as_str),
                ),
            }
        }
    }
    walk(&c.root, &vars, &mut redactor);
    Ok(Scopes {
        vars,
        env,
        env_overrides,
        collection_overrides,
        redactor,
    })
}

/// Run a (possibly non-`Send`) future on a blocking-pool thread.
async fn off_thread<T, F, Fut>(make: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + 'static,
{
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(make()))
        .await
        .map_err(|e| e.to_string())
}

fn json_text(v: &Value) -> String {
    v.to_string()
}

fn important_headers(h: &[rigel_script::Header]) -> Value {
    const KEEP: &[&str] = &[
        "content-type",
        "content-length",
        "content-encoding",
        "location",
        "retry-after",
        "etag",
        "last-modified",
        "cache-control",
        "link",
        "www-authenticate",
        "x-request-id",
        "request-id",
        "x-correlation-id",
    ];
    let mut m = serde_json::Map::new();
    for x in h {
        let k = x.key.to_ascii_lowercase();
        if KEEP.contains(&k.as_str()) || k.starts_with("x-ratelimit") || k == "ratelimit" {
            m.insert(k, json!(x.value));
        }
    }
    let cookies: Vec<String> = h
        .iter()
        .filter(|x| x.key.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|x| x.value.split('=').next().map(str::to_owned))
        .collect();
    if !cookies.is_empty() {
        m.insert("set-cookie-names".into(), json!(cookies));
    }
    Value::Object(m)
}

fn text_of(r: Result<Value, String>) -> (String, bool) {
    match r {
        Ok(v) => (json_text(&v), false),
        Err(e) => (json_text(&json!({"error": e})), true),
    }
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

impl RigelMcp {
    /// Build a server.
    pub fn new(cfg: McpConfig) -> Self {
        let inner = Inner {
            http: HttpClient::new(Some(cfg.request_timeout)),
            tokens: TokenCache::default(),
            cache: ResponseCache::new(cfg.cache_dir.clone(), cfg.max_cache_bytes),
            store: Mutex::new(Store::default()),
            limiter: Mutex::new(RateLimiter::default()),
            audit: Audit::new(&cfg.data_dir),
            cfg,
        };
        Self {
            inner: Arc::new(inner),
            tool_router: Self::tool_router(),
        }
    }

    /// Where the audit log is written.
    pub fn history_path(&self) -> &Path {
        self.inner.audit.path()
    }

    fn resolve_root(&self, name: Option<&str>) -> Result<PathBuf, String> {
        let cols = &self.inner.cfg.collections;
        match (name, cols.len()) {
            (_, 0) => Err("no collections configured".into()),
            (None, 1) => Ok(cols[0].clone()),
            (None, _) => Err(format!(
                "several collections are served; pass `collection` (one of: {})",
                self.collection_labels().join(", ")
            )),
            (Some(n), _) => cols
                .iter()
                .find(|p| {
                    p.to_string_lossy() == n
                        || p.file_name().is_some_and(|f| f.to_string_lossy() == n)
                        || collection_name(p).as_deref() == Some(n)
                })
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "unknown collection {n:?} (available: {})",
                        self.collection_labels().join(", ")
                    )
                }),
        }
    }

    fn collection_labels(&self) -> Vec<String> {
        self.inner
            .cfg
            .collections
            .iter()
            .map(|p| collection_name(p).unwrap_or_else(|| p.display().to_string()))
            .collect()
    }

    async fn load(&self, root: &Path) -> Result<Collection, String> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || load_collection(&root).map_err(|e| e.to_string()))
            .await
            .map_err(|e| e.to_string())?
    }

    async fn policy(&self, root: &Path) -> Result<EffectivePolicy, String> {
        let mut paths = vec![root.join(".rigel/agent-policy.toml")];
        paths.extend(self.inner.cfg.user_policy.clone());
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
            EffectivePolicy::load(&refs)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn take_rate(&self, policy: &EffectivePolicy, n: usize) -> Result<(), String> {
        if let Some(limit) = policy.rate_limit_per_minute {
            let mut l = self.inner.limiter.lock().unwrap_or_else(|e| e.into_inner());
            l.take(limit, n).map_err(|wait| {
                format!("rate limit of {limit} requests/minute exceeded; retry in ~{wait}s")
            })?;
        }
        Ok(())
    }

    /// Turn a policy decision into proceed/refuse, asking the human on `Confirm`.
    async fn enforce(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        decision: Decision,
    ) -> Result<(), String> {
        match decision {
            Decision::Allow => Ok(()),
            Decision::Deny(r) => {
                call.decision = format!("deny: {r}");
                Err(format!("blocked by agent policy: {r}"))
            }
            Decision::Confirm(prompt) => match peer.elicit::<Approval>(prompt).await {
                Ok(Some(a)) if a.approve => {
                    call.decision = "confirm: approved".into();
                    Ok(())
                }
                Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                    call.decision = "confirm: declined".into();
                    Err("the human declined this request".into())
                }
                Err(_) => {
                    call.decision = "confirm: unavailable".into();
                    Err(
                        "this request needs human confirmation, but the client does not \
                         support elicitation; refused"
                            .into(),
                    )
                }
            },
        }
    }

    /// Mask, size, audit and wrap a tool result.
    async fn finish(
        &self,
        peer: &Peer<RoleServer>,
        started: Instant,
        call: Call,
        result: Result<Value, String>,
    ) -> CallToolResult {
        let (text, is_err) = text_of(result);
        let text = call.redactor.mask(&text).into_owned();
        let error = is_err.then(|| text.chars().take(300).collect::<String>());
        self.inner
            .audit
            .append(&AuditEntry {
                ts_ms: now_ms(),
                agent: agent_name(peer),
                tool: call.tool.into(),
                request: call.request,
                env: call.env,
                status: call.status,
                duration_ms: started.elapsed().as_millis() as u64,
                bytes_returned: text.len(),
                decision: call.decision,
                error,
            })
            .await;
        if is_err {
            CallToolResult::error(vec![ContentBlock::text(text)])
        } else {
            CallToolResult::success(vec![ContentBlock::text(text)])
        }
    }

    fn find_request<'a>(
        c: &'a Collection,
        path: Option<&str>,
        name: Option<&str>,
    ) -> Result<(Vec<&'a Folder>, &'a rigel_model::RequestItem), String> {
        let flat = c.flatten();
        let matches: Vec<_> = flat
            .into_iter()
            .filter(|(_, it)| match (path, name) {
                (Some(p), _) => it.path == p,
                (None, Some(n)) => it.request.name == n,
                _ => false,
            })
            .collect();
        match matches.len() {
            1 => Ok(matches.into_iter().next().ok_or("unreachable")?),
            0 if path.is_none() && name.is_none() => Err("pass `path` or `name`".into()),
            0 => Err("no such request; call list_requests".into()),
            _ => Err(format!(
                "name is ambiguous; use one of these paths: {}",
                matches
                    .iter()
                    .map(|(_, i)| i.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

fn collection_name(root: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct M {
        name: String,
    }
    let text = std::fs::read_to_string(root.join(rigel_model::fs::COLLECTION_FILE)).ok()?;
    toml::from_str::<M>(&text).ok().map(|m| m.name)
}

fn tree(f: &Folder) -> Value {
    let items: Vec<Value> = f
        .items
        .iter()
        .map(|i| match i {
            Item::Folder(sub) => tree(sub),
            Item::Request(r) => json!({
                "name": r.request.name,
                "method": r.request.method.to_uppercase(),
                "url": r.request.url,
                "path": r.path,
            }),
        })
        .collect();
    json!({"folder": f.name, "items": items})
}

fn describe(req: &Request, auth: &Auth, path: &str) -> Value {
    let headers: Vec<Value> = req
        .headers
        .iter()
        .map(|h| {
            let v = if is_sensitive_header(&h.key) && !h.value.contains("{{") && !h.value.is_empty()
            {
                "[REDACTED]".to_owned()
            } else {
                h.value.clone()
            };
            json!({"key": h.key, "value": v, "enabled": h.enabled})
        })
        .collect();
    let body = match &req.body {
        Body::None => json!({"type": "none"}),
        Body::Raw { text, .. } => json!({"type": "raw", "text": shape::head(text, 2000)}),
        Body::Json { text } => json!({"type": "json", "text": shape::head(text, 2000)}),
        other => {
            json!({"type": format!("{other:?}").split(['{', '(', ' ']).next().unwrap_or("other").to_lowercase()})
        }
    };
    json!({
        "path": path,
        "name": req.name,
        "method": req.method.to_uppercase(),
        "url": req.url,
        "params": req.params.iter().map(|p| json!({"key": p.key, "value": p.value, "enabled": p.enabled})).collect::<Vec<_>>(),
        "path_vars": req.path_vars.iter().map(|p| json!({"key": p.key, "value": p.value})).collect::<Vec<_>>(),
        "headers": headers,
        "body": body,
        "auth": auth_view(auth),
        "has_pre_request_script": req.scripts.pre_request.is_some(),
        "has_tests": req.scripts.tests.is_some(),
        "docs": req.docs.as_deref().map(|d| shape::head(d, 500)),
    })
}

#[tool_router]
impl RigelMcp {
    /// List the collections this server exposes.
    #[tool(
        description = "List the API collections available (name, path, request and environment counts)."
    )]
    async fn list_collections(&self, peer: Peer<RoleServer>) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("list_collections");
        let mut out = vec![];
        for root in self.inner.cfg.collections.clone() {
            match self.load(&root).await {
                Ok(c) => out.push(json!({
                    "name": c.meta.name,
                    "path": root.display().to_string(),
                    "requests": c.flatten().len(),
                    "environments": c.environments.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
                })),
                Err(e) => out.push(json!({"path": root.display().to_string(), "error": e})),
            }
        }
        self.finish(&peer, started, call, Ok(json!({"collections": out})))
            .await
    }

    /// Tree of saved requests.
    #[tool(
        description = "List the saved requests of a collection as a tree (name, method, URL, path). Use `path` with run_request."
    )]
    async fn list_requests(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("list_requests");
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            call.redactor = build_scopes(&c, None, &BTreeMap::new())?.redactor;
            Ok(tree(&c.root))
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Request details with secrets masked.
    #[tool(
        description = "Describe one request: method, URL, params, headers, body and auth with {{variable}} references (never secret values). Also previews the agent policy decision."
    )]
    async fn describe_request(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<DescribeArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("describe_request");
        call.request = a.path.clone().or(a.name.clone());
        call.env = a.env.clone();
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            let scopes = build_scopes(&c, a.env.as_deref(), &BTreeMap::new())?;
            call.redactor = scopes.redactor;
            let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
            let auth = Collection::effective_auth(&anc, &item.request);
            let mut v = describe(&item.request, auth, &item.path);
            let policy = self.policy(&root).await?;
            let method = item.request.method.to_uppercase();
            let host = host_of(&interpolate(&item.request.url, &scopes.vars));
            let decision = policy.decide(a.env.as_deref(), &method, host.as_deref());
            v["policy"] = json!({
                "decision": match &decision {
                    Decision::Allow => "allow".to_owned(),
                    Decision::Deny(r) => format!("deny: {r}"),
                    Decision::Confirm(_) => "needs human confirmation".to_owned(),
                },
                "advisory": if policy.sources.is_empty() { default_advisory(a.env.as_deref(), &method) } else { None },
            });
            Ok(v)
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Environment names and variable keys.
    #[tool(
        description = "List environments of a collection with their variable names. Secret variables are marked; values are never shown."
    )]
    async fn list_environments(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("list_environments");
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            call.redactor = build_scopes(&c, None, &BTreeMap::new())?.redactor;
            let envs: Vec<Value> = c
                .environments
                .iter()
                .map(|e| {
                    json!({
                        "name": e.name,
                        "variables": e.variables.iter().map(|v| {
                            if v.secret { json!({"key": v.key, "secret": true}) }
                            else { json!({"key": v.key, "value": v.value}) }
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!({"environments": envs}))
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Send one saved request.
    #[tool(
        description = "Run one saved request (by `path` or `name`) and return a COMPACT result: status, timing, size, key headers, a shape summary of the body (or the body itself if tiny) and a `response_id`. Use get_response to pull only the fields you need. Auth is applied by Rigel; you never see credentials."
    )]
    async fn run_request(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunRequestArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run_request");
        call.request = a.path.clone().or(a.name.clone());
        call.env = a.env.clone();
        let r = self.do_run_request(&peer, &mut call, &a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Slice a stored response.
    #[tool(
        description = "Fetch part of a stored response by `response_id`: a `jsonpath`, a byte `range` (START-END or START+LEN), `headers`, or a `grep` regex. Only the selected content is returned."
    )]
    async fn get_response(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<GetResponseArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("get_response");
        call.request = Some(a.response_id.clone());
        let entry = self
            .inner
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .get(&a.response_id)
            .cloned();
        let r = match entry {
            None => Err("unknown or expired response_id; run the request again".into()),
            Some(e) => {
                call.redactor = e.redactor.clone();
                let cap = self.cap_for(&e).await;
                let cache = self.inner.cache.clone();
                tokio::task::spawn_blocking(move || slice_response(&cache, &e, &a, cap))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|x| x)
            }
        };
        self.finish(&peer, started, call, r).await
    }

    /// Run a folder or the whole collection.
    #[tool(
        description = "Run a folder (or whole collection) with its test scripts and return only a summary: counts, and details for failures. Bodies are not returned."
    )]
    async fn run_collection(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunCollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run_collection");
        call.request = a.folder.clone();
        call.env = a.env.clone();
        let r = self.do_run_collection(&peer, &mut call, &a).await;
        self.finish(&peer, started, call, r).await
    }

    /// The agent's recent calls.
    #[tool(
        description = "Show your last N tool calls (tool, request, status, duration, bytes returned, policy decision)."
    )]
    async fn history(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<HistoryArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("history");
        let me = agent_name(&peer);
        let n = a.limit.unwrap_or(10).clamp(1, 100);
        let agent = (!a.all_agents.unwrap_or(false)).then_some(me.as_str());
        let entries = self.inner.audit.tail(n, agent).await;
        self.finish(&peer, started, call, Ok(json!({"calls": entries})))
            .await
    }
}

impl RigelMcp {
    async fn cap_for(&self, e: &Entry) -> usize {
        let _ = e;
        let mut cap = DEFAULT_MAX_RESPONSE_BYTES;
        for root in &self.inner.cfg.collections {
            if let Ok(p) = self.policy(root).await
                && let Some(m) = p.max_response_bytes
            {
                cap = cap.min(m);
            }
        }
        cap
    }

    async fn do_run_request(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunRequestArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_root(a.collection.as_deref())?;
        let c = self.load(&root).await?;
        let agent_vars = a.vars.clone().unwrap_or_default();
        let scopes = build_scopes(&c, a.env.as_deref(), &agent_vars)?;
        call.redactor = scopes.redactor.clone();
        let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
        call.request = Some(item.path.clone());
        let req = &item.request;
        let eff_auth = Collection::effective_auth(&anc, req);

        // The engine's request-building futures are not `Send`, so they run on
        // a blocking-pool thread with their own `block_on`.
        let (prepared, display_url) = {
            let (req, auth, vars, root) = (
                req.clone(),
                eff_auth.clone(),
                scopes.vars.clone(),
                root.clone(),
            );
            off_thread(move || async move {
                let view = script_view(&req);
                prepare(&req, &view, &auth, &vars, &root, false)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await??
        };

        // Guardrails run on the fully resolved request, before any network use.
        let policy = self.policy(&root).await?;
        let host = host_of(&prepared.url);
        let decision = policy.decide(a.env.as_deref(), &prepared.method, host.as_deref());
        self.enforce(peer, call, decision).await?;
        self.take_rate(&policy, 1)
            .inspect_err(|e| call.decision = format!("deny: {e}"))?;

        let resolved = auth::resolve(eff_auth, &scopes.vars);
        call.redactor
            .extend(auth_secrets(&resolved).iter().map(String::as_str));
        let mut settings = req.settings.clone();
        if let Some(t) = a.timeout {
            settings.timeout_ms = Some(t);
        }
        let inner = self.inner.clone();
        let (resp, wire) = {
            let (resolved, settings) = (resolved, settings);
            let mut prepared_in = prepared;
            off_thread(move || async move {
                let ctx = AuthContext {
                    http: &inner.http,
                    tokens: &inner.tokens,
                    interactive: false,
                };
                auth::apply(&resolved, &mut prepared_in, &ctx)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut resp = inner
                    .http
                    .send(&prepared_in, &settings)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut wire = vec![prepared_in.clone()];
                if resp.status == 401
                    && let Ok(Some(retry)) =
                        auth::challenge(&resolved, &prepared_in, &resp, &ctx).await
                {
                    resp = inner
                        .http
                        .send(&retry, &settings)
                        .await
                        .map_err(|e| e.to_string())?;
                    wire.push(retry);
                }
                Ok::<_, String>((resp, wire))
            })
            .await??
        };
        // Anything credential-like that auth put on the wire is secret.
        for w in &wire {
            collect_wire_secrets(w, &display_url, &mut call.redactor);
        }
        let method = wire.first().map(|w| w.method.clone()).unwrap_or_default();
        call.status = Some(resp.status);

        let policy_cap = policy.max_response_bytes;
        let out = self
            .compact(&resp, &display_url, &call.redactor, policy_cap, req)
            .await?;
        let mut out = out;
        if let Some(adv) = policy
            .sources
            .is_empty()
            .then(|| default_advisory(a.env.as_deref(), &method))
            .flatten()
        {
            out["advisory"] = json!(adv);
        }
        Ok(out)
    }

    async fn compact(
        &self,
        resp: &HttpResponse,
        display_url: &str,
        redactor: &Redactor,
        policy_cap: Option<usize>,
        req: &Request,
    ) -> Result<Value, String> {
        let meta = ResponseMeta {
            status: resp.status,
            headers: resp
                .headers
                .iter()
                .map(|h| (h.key.clone(), h.value.clone()))
                .collect(),
            elapsed_us: resp.timing.total_ms * 1000,
            size: resp.body.len() as u64,
        };
        let cache = self.inner.cache.clone();
        let body = resp.body.clone();
        let (r, summary) = {
            let redactor = redactor.clone();
            let ct = resp.header("content-type").map(str::to_owned);
            let cap = policy_cap.unwrap_or(usize::MAX).min(INLINE_BODY_BYTES);
            let meta2 = meta.clone();
            tokio::task::spawn_blocking(move || {
                let r = cache.put(&meta2, &body).map_err(|e| e.to_string())?;
                let masked = redactor.mask_bytes(&body);
                Ok::<_, String>((r, summarize(&masked, ct.as_deref(), cap)))
            })
            .await
            .map_err(|e| e.to_string())??
        };
        let id = {
            let mut s = self.inner.store.lock().unwrap_or_else(|e| e.into_inner());
            s.counter += 1;
            let id = format!("r{}", s.counter);
            s.map.insert(
                id.clone(),
                Entry {
                    r,
                    redactor: redactor.clone(),
                },
            );
            s.order.push_back(id.clone());
            while s.order.len() > MAX_HANDLES {
                if let Some(old) = s.order.pop_front() {
                    s.map.remove(&old);
                }
            }
            id
        };
        let mut out = json!({
            "response_id": id,
            "status": resp.status,
            "status_text": resp.status_text,
            "time_ms": resp.timing.total_ms,
            "size": resp.body.len(),
            "url": display_url,
            "headers": important_headers(&resp.headers),
        });
        if let Value::Object(m) = summary
            && let Value::Object(o) = &mut out
        {
            o.extend(m);
        }
        if req.scripts.pre_request.is_some() || req.scripts.tests.is_some() {
            out["note"] = json!(
                "this request has scripts; run_request does not execute them (run_collection does)"
            );
        }
        Ok(out)
    }

    async fn do_run_collection(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunCollectionArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_root(a.collection.as_deref())?;
        let c = self.load(&root).await?;
        let agent_vars = a.vars.clone().unwrap_or_default();
        let scopes = build_scopes(&c, a.env.as_deref(), &agent_vars)?;
        call.redactor = scopes.redactor.clone();
        let policy = self.policy(&root).await?;
        let iterations = a.iterations.unwrap_or(1).clamp(1, 1000);

        let selected: Vec<_> = c
            .flatten()
            .into_iter()
            .filter(|(anc, item)| match &a.folder {
                None => true,
                Some(sel) => {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                }
            })
            .collect();
        if selected.is_empty() {
            return Err("nothing matches `folder`".into());
        }
        // Pre-flight every request the run would send.
        let mut confirm: Option<String> = None;
        for (anc, item) in &selected {
            let has_script = item.request.scripts.pre_request.is_some()
                || anc.iter().any(|f| f.scripts.pre_request.is_some());
            if has_script && policy.restricts_hosts() {
                let r = format!(
                    "request {:?} has a pre-request script that could change its host; \
                     run_collection is refused while allowed_hosts is set",
                    item.path
                );
                call.decision = format!("deny: {r}");
                return Err(format!("blocked by agent policy: {r}"));
            }
            let url = interpolate(&script_view(&item.request).url, &scopes.vars);
            let host = host_of(&url);
            let method = item.request.method.to_uppercase();
            match policy.decide(a.env.as_deref(), &method, host.as_deref()) {
                Decision::Allow => {}
                d @ Decision::Deny(_) => {
                    return self.enforce(peer, call, d).await.map(|()| Value::Null);
                }
                Decision::Confirm(p) => confirm = Some(p),
            }
        }
        if let Some(p) = confirm {
            let n = selected.len();
            self.enforce(
                peer,
                call,
                Decision::Confirm(format!("{p} (run of {n} request(s) x {iterations})")),
            )
            .await?;
        }
        self.take_rate(&policy, selected.len() * iterations as usize)
            .inspect_err(|e| call.decision = format!("deny: {e}"))?;

        let opts = RunOptions {
            environment: scopes.env.clone(),
            environment_overrides: scopes.env_overrides.clone(),
            collection_overrides: scopes.collection_overrides.clone(),
            iterations,
            only: a.folder.clone(),
            base_dir: root.clone(),
            interactive: false,
            ..Default::default()
        };
        let runner = Runner::new(self.inner.http.clone(), Engines::default());
        let c2 = c.clone();
        let summary =
            off_thread(move || async move { runner.run(&c2, &opts, |_| {}).await }).await?;
        let failures: Vec<Value> = summary
            .results
            .iter()
            .filter(|r| r.failed())
            .map(|r| {
                json!({
                    "iteration": r.iteration,
                    "path": r.path,
                    "method": r.method,
                    "url": r.url,
                    "status": r.status,
                    "error": r.error,
                    "failed_tests": r.tests.iter().filter(|t| t.status == TestStatus::Failed)
                        .map(|t| json!({"name": t.name, "error": t.error})).collect::<Vec<_>>(),
                })
            })
            .collect();
        let s = &summary.stats;
        Ok(json!({
            "collection": summary.collection,
            "environment": summary.environment,
            "ok": summary.success(),
            "requests": s.requests,
            "requests_failed": s.requests_failed,
            "requests_skipped": s.requests_skipped,
            "tests": {"passed": s.tests_passed, "failed": s.tests_failed, "skipped": s.tests_skipped},
            "duration_ms": summary.duration_ms,
            "failures": failures,
        }))
    }
}

/// Register secrets that auth added to the wire request.
fn collect_wire_secrets(p: &rigel_engine::PreparedRequest, display_url: &str, r: &mut Redactor) {
    for h in &p.headers {
        if is_sensitive_header(&h.key) {
            r.add(&h.value);
            if let Some((_, rest)) = h.value.split_once(' ') {
                r.add(rest);
            }
        }
    }
    if let (Ok(orig), Ok(now)) = (url::Url::parse(display_url), url::Url::parse(&p.url)) {
        let before: Vec<(String, String)> = orig
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        for (k, v) in now.query_pairs() {
            if !before.iter().any(|(bk, bv)| *bk == *k && *bv == *v) {
                r.add(&v);
            }
        }
    }
    if let PreparedBody::Bytes(b) = &p.body {
        // Signed/OAuth bodies may embed credentials; only the secret vars are
        // known to us, and those are already registered.
        let _ = b;
    }
}

/// Summary fields (`type` + shape/head/body) of a masked body.
fn summarize(body: &[u8], content_type: Option<&str>, inline_max: usize) -> Value {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    if body.is_empty() {
        return json!({"body": ""});
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return json!({"type": "binary", "note": "binary body; use get_response range"});
    };
    if body.len() <= inline_max {
        return json!({"body": text});
    }
    if (ct.contains("json") || text.trim_start().starts_with(['{', '[']))
        && let Ok(v) = serde_json::from_str::<Value>(text)
    {
        return json!({"type": "json", "shape": shape::json_shape(&v)});
    }
    if ct.contains("html")
        || text
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("<!doctype html")
    {
        let (title, head) = shape::html_summary(text, 300);
        return json!({"type": "html", "title": title, "text_head": head});
    }
    json!({"type": "text", "chars": text.chars().count(), "head": shape::head(text, 300)})
}

fn cap_array(items: Vec<Value>, cap: usize) -> (Vec<Value>, bool) {
    let mut used = 2;
    let mut out = vec![];
    for v in items {
        let n = v.to_string().len() + 1;
        if used + n > cap && !out.is_empty() {
            return (out, true);
        }
        used += n;
        out.push(v);
    }
    (out, false)
}

fn slice_response(
    cache: &ResponseCache,
    e: &Entry,
    a: &GetResponseArgs,
    cap: usize,
) -> Result<Value, String> {
    let cached = cache
        .get(&e.r)
        .ok_or("response was evicted from the cache; run the request again")?;
    let given = [
        a.jsonpath.is_some(),
        a.range.is_some(),
        a.headers.unwrap_or(false),
        a.grep.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if given != 1 {
        return Err("give exactly one of: jsonpath, range, headers, grep".into());
    }
    if a.headers.unwrap_or(false) {
        let hs: Vec<Value> = cached
            .meta()
            .headers
            .iter()
            .map(|(k, v)| {
                json!({"key": k, "value": if is_sensitive_header(k) { "[REDACTED]" } else { v.as_str() }})
            })
            .collect();
        return Ok(json!({"status": cached.meta().status, "headers": hs}));
    }
    let masked = e.redactor.mask_bytes(cached.body());
    let total = masked.len();
    if let Some(path) = &a.jsonpath {
        let v: Value =
            serde_json::from_slice(&masked).map_err(|e| format!("body is not valid JSON: {e}"))?;
        let (matches, n) = shape::jsonpath(&v, path, 10_000)?;
        let (shown, truncated) = cap_array(matches.into_iter().cloned().collect(), cap);
        return Ok(json!({
            "matches": shown,
            "total_matches": n,
            "truncated": truncated || shown.len() < n,
        }));
    }
    if let Some(range) = &a.range {
        let (start, end) = parse_range(range, total)?;
        let end = end.min(start + cap);
        let text = String::from_utf8_lossy(&masked[start..end]).into_owned();
        return Ok(json!({"range": [start, end], "total_size": total, "text": text}));
    }
    if let Some(pat) = &a.grep {
        let re = RegexBuilder::new(pat)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("bad regex: {e}"))?;
        let text = String::from_utf8_lossy(&masked);
        let mut hits = vec![];
        let mut total_hits = 0;
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                total_hits += 1;
                hits.push(json!({"line": i + 1, "text": shape::head(line, 300)}));
            }
        }
        let (shown, truncated) = cap_array(hits.into_iter().take(50).collect(), cap);
        return Ok(json!({
            "matches": shown,
            "total_matching_lines": total_hits,
            "truncated": truncated || total_hits > shown.len(),
        }));
    }
    Err("unreachable".into())
}

fn parse_range(s: &str, total: usize) -> Result<(usize, usize), String> {
    let bad = || format!("bad range {s:?}; use START-END or START+LENGTH");
    let (start, end) = if let Some((a, b)) = s.split_once('+') {
        let a: usize = a.trim().parse().map_err(|_| bad())?;
        let b: usize = b.trim().parse().map_err(|_| bad())?;
        (a, a.saturating_add(b))
    } else if let Some((a, b)) = s.split_once('-') {
        let a: usize = a.trim().parse().map_err(|_| bad())?;
        let b: usize = b.trim().parse().map_err(|_| bad())?;
        (a, b.saturating_add(1))
    } else {
        return Err(bad());
    };
    if start >= total {
        return Err(format!(
            "range starts at {start} but the body has {total} bytes"
        ));
    }
    Ok((start, end.min(total)))
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RigelMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Rigel API client. Workflow: list_requests -> run_request (compact result + response_id) \
             -> get_response with a jsonpath/grep/range to fetch only the fields you need. \
             Credentials are applied inside Rigel and never shown; refer to variables as {{name}}. \
             Calls are subject to the user's agent policy and are logged.",
        )
    }
}
