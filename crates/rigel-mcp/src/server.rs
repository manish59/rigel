//! The MCP server: tools, guardrails, masking and audit wired together.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::RegexBuilder;
use rigel_engine::auth::{self, AuthContext, TokenCache};
use rigel_engine::http::{prepare, script_view};
use rigel_engine::single::SendGuard;
use rigel_engine::{
    HttpClient, HttpResponse, PreparedBody, PreparedRequest, RunOptions, Runner, Trust, interpolate,
};
use rigel_model::fs::{FsError, load_collection};
use rigel_model::{Auth, Body, Collection, Environment, Folder, Item, Request, RequestSettings};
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
use crate::policy::{Decision, EffectivePolicy, Origin, RateLimiter, default_advisory};
use crate::redact::{Redactor, is_sensitive_header};
use crate::shape;

/// Default cap on bytes of content returned by `get_response`.
const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024;
/// Bodies at most this large are returned inline instead of summarised.
const INLINE_BODY_BYTES: usize = 1024;
/// Response handles kept per server.
const MAX_HANDLES: usize = 512;
/// Hard cap on the text of any tool result when no policy cap applies.
const HARD_RESULT_BYTES: usize = 64 * 1024;
/// Slack added to a policy cap for the envelope around capped content.
const ENVELOPE_SLACK: usize = 8 * 1024;
/// Longest per-request timeout an agent may ask for.
const MAX_AGENT_TIMEOUT_MS: u64 = 120_000;
/// Redirect hops followed (each one is policy-checked).
const MAX_REDIRECTS: usize = 10;
/// Failures listed by `run_collection`.
const MAX_FAILURES: usize = 50;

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
    /// Collection roots (or ancestors) trusted to run scripts, request-level
    /// proxy/TLS overrides and file reads. Anything else runs restricted.
    pub trusted_roots: Vec<PathBuf>,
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
                |d| d.data_local_dir().to_owned(),
            ),
            user_policy: directories::BaseDirs::new()
                .map(|b| b.home_dir().join(".config/rigel/agent-policy.toml")),
            request_timeout: Duration::from_secs(30),
            max_cache_bytes: 512 * 1024 * 1024,
            trusted_roots: Vec::new(),
        }
    }

    /// Trust level for the collection at `root`: `Full` only when it is, or
    /// sits under, a configured trusted root.
    pub fn trust_for(&self, root: &Path) -> Trust {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        let trusted = self.trusted_roots.iter().any(|t| {
            let t = std::fs::canonicalize(t).unwrap_or_else(|_| t.clone());
            root.starts_with(t)
        });
        if trusted {
            Trust::Full
        } else {
            Trust::Restricted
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
    limiter: Arc<Mutex<RateLimiter>>,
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

/// Error text for a collection load. TOML parse errors quote the offending
/// source line, which may be an unquoted secret, so only `path:line:col` is
/// reported.
fn fs_error_text(e: &FsError) -> String {
    match e {
        FsError::Parse { path, source } => {
            let at = source.span().and_then(|sp| {
                let text = std::fs::read_to_string(path).ok()?;
                let before = text.get(..sp.start)?;
                let line = before.matches('\n').count() + 1;
                let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                Some(format!("{line}:{col}"))
            });
            format!(
                "{}:{}: invalid TOML (details withheld: the file may contain secrets)",
                path.display(),
                at.unwrap_or_else(|| "?".into())
            )
        }
        other => other.to_string(),
    }
}

/// Resolve a request URL the way `prepare` does (scheme defaulting included).
fn resolve_url(raw: &str, vars: &VariableScopes) -> String {
    let u = interpolate(raw.trim(), vars);
    if u.contains("://") {
        u
    } else {
        format!("http://{u}")
    }
}

/// Reject agent variables that could be re-expanded into secrets.
fn check_agent_vars(vars: &BTreeMap<String, String>) -> Result<(), String> {
    for (k, v) in vars {
        if k.contains("{{") || v.contains("{{") {
            return Err(format!(
                "variable {k:?}: agent-supplied values are literal and may not contain `{{{{`"
            ));
        }
    }
    Ok(())
}

fn ref_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\{\{\s*([^{}\s]+)\s*\}\}").expect("static regex"))
}

fn strings_of(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings_of(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings_of(x, out)),
        _ => {}
    }
}

/// Variables an auth configuration depends on, transitively through the
/// saved variable values.
fn auth_var_closure(auths: &[&Auth], saved: &VariableScopes) -> BTreeSet<String> {
    let mut strs = vec![];
    for a in auths {
        if let Ok(v) = serde_json::to_value(a) {
            strings_of(&v, &mut strs);
        }
    }
    let mut seen = BTreeSet::new();
    let mut work: Vec<String> = vec![];
    let push_refs = |text: &str, work: &mut Vec<String>| {
        for c in ref_re().captures_iter(text) {
            work.push(c[1].to_owned());
        }
    };
    for t in &strs {
        push_refs(t, &mut work);
    }
    while let Some(name) = work.pop() {
        if seen.len() > 1000 || !seen.insert(name.clone()) {
            continue;
        }
        if let Some(val) = saved.resolve(&name) {
            push_refs(val, &mut work);
        }
    }
    seen
}

/// Agent variables may not steer anything the auth configuration uses
/// (token endpoints, credentials).
fn check_auth_overrides(
    auths: &[&Auth],
    saved: &VariableScopes,
    agent: &BTreeMap<String, String>,
) -> Result<(), String> {
    if agent.is_empty() {
        return Ok(());
    }
    let used = auth_var_closure(auths, saved);
    for k in agent.keys() {
        if used.contains(k) {
            return Err(format!(
                "variable {k:?} is used by the request's auth configuration and cannot be \
                 overridden by the agent"
            ));
        }
    }
    Ok(())
}

/// URLs an auth flow would contact (OAuth 2.0 endpoints).
fn auth_urls(auth: &Auth) -> Vec<String> {
    match auth {
        Auth::OAuth2(o) => {
            let mut v = vec![o.token_url.clone()];
            v.extend(o.auth_url.clone());
            v.extend(o.device_auth_url.clone());
            v.retain(|u| !u.trim().is_empty());
            v
        }
        _ => vec![],
    }
}

/// Does the key name suggest a credential?
fn is_secret_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    [
        "secret",
        "password",
        "passwd",
        "pwd",
        "token",
        "apikey",
        "api_key",
        "api-key",
        "access_key",
        "private",
        "credential",
        "auth",
        "session",
        "signature",
        "bearer",
        "jwt",
        "cookie",
    ]
    .iter()
    .any(|p| l.contains(p))
        || l == "sig"
        || l == "key"
}

fn literal(v: &str) -> bool {
    !v.is_empty() && !v.contains("{{")
}

/// Mask literal credentials in a URL (userinfo password, secret-named query
/// values). `{{refs}}` are kept.
fn redact_url(url: &str) -> String {
    static USERINFO: OnceLock<regex::Regex> = OnceLock::new();
    static QUERY: OnceLock<regex::Regex> = OnceLock::new();
    let ui = USERINFO.get_or_init(|| {
        regex::Regex::new(r"(?P<a>://[^/:@\s]*):(?P<p>[^/@\s]*)@").expect("static regex")
    });
    let q = QUERY.get_or_init(|| {
        regex::Regex::new(r"(?P<a>[?&;])(?P<k>[^=&#\s]+)=(?P<v>[^&#\s]*)").expect("static regex")
    });
    let out = ui.replace_all(url, |c: &regex::Captures| {
        if literal(&c["p"]) {
            format!("{}:[REDACTED]@", &c["a"])
        } else {
            c[0].to_owned()
        }
    });
    q.replace_all(&out, |c: &regex::Captures| {
        if is_secret_key(&c["k"]) && literal(&c["v"]) {
            format!("{}{}=[REDACTED]", &c["a"], &c["k"])
        } else {
            c[0].to_owned()
        }
    })
    .into_owned()
}

/// Mask literal values of secret-named fields in a body text.
fn redact_body_text(text: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(?P<k>"?[\w.\-]*(?:secret|passw(?:or)?d|pwd|token|api[_-]?key|credential|signature|private[_-]?key|auth)[\w.\-]*"?\s*[:=]\s*)(?P<v>"(?:[^"\\]|\\.)*"|[^\s,&}\]]+)"#,
        )
        .expect("static regex")
    });
    re.replace_all(text, |c: &regex::Captures| {
        if c["v"].contains("{{") {
            c[0].to_owned()
        } else {
            format!("{}\"[REDACTED]\"", &c["k"])
        }
    })
    .into_owned()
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
    let mut out: Vec<String> = o
        .iter()
        .filter(|(k, _)| is_secret_field(&ty, k))
        .filter_map(|(_, v)| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty() && !s.contains("{{"))
        .collect();
    // Free-form extra parameters (OAuth 2.0) can carry assertions/secrets.
    if let Some(Value::Array(extra)) = o.get("extra_params") {
        for e in extra {
            if let Some(v) = e.get("value").and_then(Value::as_str)
                && literal(v)
            {
                out.push(v.to_owned());
            }
        }
    }
    out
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
    if let Some(Value::Array(extra)) = o.get_mut("extra_params") {
        for e in extra {
            if let Some(v) = e.get_mut("value")
                && v.as_str().is_some_and(literal)
            {
                *v = json!("[REDACTED]");
            }
        }
    }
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
    /// Scopes without the agent's overrides (what the saved request means).
    saved_vars: VariableScopes,
    env: Option<Environment>,
    env_overrides: VarMap,
    collection_overrides: VarMap,
    redactor: Redactor,
}

/// The environment a tool call uses: the one it names, else the one selected in the
/// collection's project (ADR 0030).
fn env_for(root: &Path, named: Option<&str>) -> Option<String> {
    named.map(str::to_owned).or_else(|| {
        rigel_model::project::context_for(root)
            .selected_environment()
            .map(str::to_owned)
    })
}

fn build_scopes(
    root: &Path,
    c: &Collection,
    env_name: Option<&str>,
    agent_vars: &BTreeMap<String, String>,
) -> Result<Scopes, String> {
    let env = match env_name {
        None => None,
        Some(n) => {
            let e = c.environment(n).ok_or_else(|| {
                let names: Vec<_> = c.environments.iter().map(|e| e.name.as_str()).collect();
                format!(
                    "no environment named {n:?} (available: {})",
                    names.join(", ")
                )
            })?;
            // Personal values (`environments/.local/`) overlay the shared file.
            Some(
                rigel_model::project::context_for(root)
                    .with_overlay(e)
                    .map_err(|e| e.to_string())?,
            )
        }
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
    let saved_vars = vars.clone();
    for (k, v) in agent_vars {
        env_overrides.insert(k.clone(), v.clone());
        vars.environment.insert(k.clone(), v.clone());
    }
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
        saved_vars,
        env,
        env_overrides,
        collection_overrides,
        redactor,
    })
}

/// Resolve external secret references (`vault://...`) held by secret variables, putting
/// the values into the scopes, the run overrides and the redactor. Refused outright for
/// an untrusted collection. Returns the resolver when there was something to resolve.
async fn resolve_refs(
    scopes: &mut Scopes,
    c: &Collection,
    trust: Trust,
) -> Result<Option<Arc<rigel_secrets::SecretsResolver>>, String> {
    let secret_keys = |vars: &[rigel_model::Variable]| -> Vec<String> {
        vars.iter()
            .filter(|v| v.secret && v.enabled)
            .map(|v| v.key.clone())
            .collect()
    };
    let col_keys = secret_keys(&c.meta.variables);
    let env_keys = scopes
        .env
        .as_ref()
        .map(|e| secret_keys(&e.variables))
        .unwrap_or_default();
    // Only the saved value counts: an agent-supplied variable is never a reference.
    let pending = |keys: &[String], saved: &VarMap, now: &VarMap| -> Vec<(String, String)> {
        keys.iter()
            .filter_map(|k| {
                let v = saved.get(k)?;
                (rigel_model::is_reference(v) && now.get(k) == Some(v))
                    .then(|| (k.clone(), v.trim().to_owned()))
            })
            .collect()
    };
    let col = pending(
        &col_keys,
        &scopes.saved_vars.collection,
        &scopes.vars.collection,
    );
    let env = pending(
        &env_keys,
        &scopes.saved_vars.environment,
        &scopes.vars.environment,
    );
    if col.is_empty() && env.is_empty() {
        return Ok(None);
    }
    if trust == Trust::Restricted {
        return Err(
            "external secret references are not resolved: collection root is not trusted".into(),
        );
    }
    let resolver = Arc::new(
        rigel_secrets::SecretsResolver::new(rigel_secrets::Config::from_env())
            .map_err(|e| e.to_string())?,
    );
    for (key, reference) in &col {
        let v = resolver
            .get(reference)
            .await
            .map_err(|e| format!("secret variable `{key}`: cannot resolve `{reference}`: {e}"))?;
        scopes.redactor.add(&v);
        scopes.vars.collection.insert(key.clone(), v.clone());
        scopes.saved_vars.collection.insert(key.clone(), v.clone());
        scopes.collection_overrides.insert(key.clone(), v);
    }
    for (key, reference) in &env {
        let v = resolver
            .get(reference)
            .await
            .map_err(|e| format!("secret variable `{key}`: cannot resolve `{reference}`: {e}"))?;
        scopes.redactor.add(&v);
        scopes.vars.environment.insert(key.clone(), v.clone());
        scopes.saved_vars.environment.insert(key.clone(), v.clone());
        scopes.env_overrides.insert(key.clone(), v);
    }
    Ok(Some(resolver))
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
        Self::with_limiter(cfg, Arc::default())
    }

    /// Build a server sharing a rate limiter (one limiter per process, not
    /// per HTTP session).
    pub fn with_limiter(cfg: McpConfig, limiter: Arc<Mutex<RateLimiter>>) -> Self {
        let inner = Inner {
            http: HttpClient::new(Some(cfg.request_timeout)),
            tokens: TokenCache::default(),
            cache: ResponseCache::new(cfg.cache_dir.clone(), cfg.max_cache_bytes),
            store: Mutex::new(Store::default()),
            limiter,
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
        tokio::task::spawn_blocking(move || load_collection(&root).map_err(|e| fs_error_text(&e)))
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
        let hard = match self.policy_cap().await {
            Some(c) => c.max(512) + ENVELOPE_SLACK,
            None => HARD_RESULT_BYTES,
        };
        let text = if text.len() > hard {
            json_text(&json!({
                "truncated": true,
                "original_bytes": text.len(),
                "note": "result exceeded the size cap; use get_response with jsonpath/grep/range or narrow the request",
                "head": shape::head(&text, hard / 2),
            }))
        } else {
            text
        };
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
                "url": redact_url(&r.request.url),
                "path": r.path,
            }),
        })
        .collect();
    json!({"folder": f.name, "items": items})
}

fn mask_kv(key: &str, value: &str) -> String {
    if is_secret_key(key) && literal(value) {
        "[REDACTED]".to_owned()
    } else {
        value.to_owned()
    }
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
        Body::Raw { text, .. } => {
            json!({"type": "raw", "text": shape::head(&redact_body_text(text), 2000)})
        }
        Body::Json { text } => {
            json!({"type": "json", "text": shape::head(&redact_body_text(text), 2000)})
        }
        other => {
            json!({"type": format!("{other:?}").split(['{', '(', ' ']).next().unwrap_or("other").to_lowercase()})
        }
    };
    json!({
        "path": path,
        "name": req.name,
        "method": req.method.to_uppercase(),
        "url": redact_url(&req.url),
        "params": req.params.iter().map(|p| json!({"key": p.key, "value": mask_kv(&p.key, &p.value), "enabled": p.enabled})).collect::<Vec<_>>(),
        "path_vars": req.path_vars.iter().map(|p| json!({"key": p.key, "value": mask_kv(&p.key, &p.value)})).collect::<Vec<_>>(),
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
            call.redactor = build_scopes(&root, &c, None, &BTreeMap::new())?.redactor;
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
            let scopes = build_scopes(&root, &c, env_for(&root, a.env.as_deref()).as_deref(), &BTreeMap::new())?;
            call.redactor = scopes.redactor;
            let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
            let auth = Collection::effective_auth(&anc, &item.request);
            let mut v = describe(&item.request, auth, &item.path);
            let policy = self.policy(&root).await?;
            let method = item.request.method.to_uppercase();
            let url = resolve_url(&item.request.url, &scopes.vars);
            let decision = policy.decide_url(a.env.as_deref(), &method, &url);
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
            call.redactor = build_scopes(&root, &c, None, &BTreeMap::new())?.redactor;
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
        description = "Run a folder (or whole collection) with its test scripts and return only a summary: counts, and details for failures. Bodies are not returned. Every send, including script and redirect sends, is checked against the agent policy."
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
        description = "Show your last N tool calls (all_agents=true also shows other agents' calls; agent names are self-reported) (tool, request, status, duration, bytes returned, policy decision)."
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
    /// Smallest `max_response_bytes` across the served collections' policies.
    async fn policy_cap(&self) -> Option<usize> {
        let mut cap: Option<usize> = None;
        for root in &self.inner.cfg.collections {
            if let Ok(p) = self.policy(root).await
                && let Some(m) = p.max_response_bytes
            {
                cap = Some(cap.map_or(m, |c| c.min(m)));
            }
        }
        cap
    }

    async fn cap_for(&self, e: &Entry) -> usize {
        let _ = e;
        self.policy_cap()
            .await
            .map_or(DEFAULT_MAX_RESPONSE_BYTES, |m| {
                m.min(DEFAULT_MAX_RESPONSE_BYTES)
            })
    }

    /// Refuse agent overrides that move the request to another origin unless
    /// an `allowed_hosts` policy vouches for the new one.
    fn check_origin_change(
        policy: &EffectivePolicy,
        saved_url: &str,
        new_url: &str,
        has_overrides: bool,
    ) -> Result<(), String> {
        if !has_overrides {
            return Ok(());
        }
        let (Some(old), Some(new)) = (Origin::of_url(saved_url), Origin::of_url(new_url)) else {
            return Ok(());
        };
        if old.same_origin(&new) {
            return Ok(());
        }
        if old.scheme.as_deref() == Some("https") && new.scheme.as_deref() == Some("http") {
            return Err(format!(
                "vars would downgrade the request from https to http ({}); refused",
                new.host
            ));
        }
        if !policy.restricts_hosts() {
            return Err(format!(
                "vars would send this request to {}:{} instead of {}:{}; refused because no \
                 allowed_hosts policy lists the new host (credentials would travel with it)",
                new.host,
                new.port.unwrap_or(0),
                old.host,
                old.port.unwrap_or(0)
            ));
        }
        Ok(())
    }

    /// Send, following redirects by hand so every hop passes the policy and
    /// credentials never cross an origin boundary.
    #[allow(clippy::too_many_arguments)]
    async fn send_following(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        policy: &EffectivePolicy,
        env: Option<&str>,
        first: PreparedRequest,
        settings: &RequestSettings,
        wire: &mut Vec<PreparedRequest>,
    ) -> Result<(HttpResponse, PreparedRequest), String> {
        let follow = settings.follow_redirects;
        let mut st = settings.clone();
        st.follow_redirects = false;
        let mut cur = first;
        let mut hops = 0;
        loop {
            let inner = self.inner.clone();
            let (req, st2) = (cur.clone(), st.clone());
            let resp = off_thread(move || async move {
                inner.http.send(&req, &st2).await.map_err(|e| e.to_string())
            })
            .await??;
            if !follow || !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                return Ok((resp, cur));
            }
            let Some(loc) = resp.header("location") else {
                return Ok((resp, cur));
            };
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err(format!("more than {MAX_REDIRECTS} redirects"));
            }
            let next_url = url::Url::parse(&cur.url)
                .and_then(|b| b.join(loc))
                .map_err(|e| format!("bad redirect location: {e}"))?;
            if !matches!(next_url.scheme(), "http" | "https") {
                return Err(format!(
                    "redirect to unsupported scheme {:?}",
                    next_url.scheme()
                ));
            }
            let to_get = (resp.status == 303 && !cur.method.eq_ignore_ascii_case("HEAD"))
                || (matches!(resp.status, 301 | 302) && cur.method.eq_ignore_ascii_case("POST"));
            let method = if to_get {
                "GET".to_owned()
            } else {
                cur.method.clone()
            };
            let d = policy.decide_url(env, &method, next_url.as_str());
            self.enforce(peer, call, d).await?;
            let mut next = cur.clone();
            let crossing = match (Origin::of_url(&cur.url), Origin::of_url(next_url.as_str())) {
                (Some(a), Some(b)) => !a.same_origin(&b),
                _ => true,
            };
            next.url = next_url.to_string();
            next.method = method;
            if to_get {
                next.body = PreparedBody::None;
                next.headers
                    .retain(|h| !h.key.to_ascii_lowercase().starts_with("content-"));
            }
            if crossing {
                next.headers.retain(|h| {
                    !is_sensitive_header(&h.key) && !h.key.eq_ignore_ascii_case("host")
                });
            }
            wire.push(next.clone());
            cur = next;
        }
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
        check_agent_vars(&agent_vars)?;
        let mut scopes = build_scopes(
            &root,
            &c,
            env_for(&root, a.env.as_deref()).as_deref(),
            &agent_vars,
        )?;
        let _resolver = resolve_refs(&mut scopes, &c, self.inner.cfg.trust_for(&root)).await?;
        call.redactor = scopes.redactor.clone();
        let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
        call.request = Some(item.path.clone());
        let req = &item.request;
        let eff_auth = Collection::effective_auth(&anc, req);
        check_auth_overrides(&[eff_auth], &scopes.saved_vars, &agent_vars)?;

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
        let saved_url = resolve_url(&script_view(req).url, &scopes.saved_vars);
        Self::check_origin_change(&policy, &saved_url, &prepared.url, !agent_vars.is_empty())
            .map_err(|e| {
                call.decision = format!("deny: {e}");
                format!("blocked by agent policy: {e}")
            })?;
        let decision = policy.decide_url(a.env.as_deref(), &prepared.method, &prepared.url);
        self.enforce(peer, call, decision).await?;
        let resolved = auth::resolve(eff_auth, &scopes.vars);
        for u in auth_urls(&resolved) {
            let d = policy.decide_url(a.env.as_deref(), "POST", &u);
            self.enforce(peer, call, d).await?;
        }
        self.take_rate(&policy, 1)
            .inspect_err(|e| call.decision = format!("deny: {e}"))?;

        call.redactor
            .extend(auth_secrets(&resolved).iter().map(String::as_str));
        let mut settings = req.settings.clone();
        if self.inner.cfg.trust_for(&root) == Trust::Restricted {
            // Untrusted collection: its own proxy/TLS overrides do not apply.
            settings.network = None;
            settings.verify_tls = true;
            if let Some(what) = rigel_engine::restricted_file_use(&req.body) {
                return Err(format!("{what} refused: collection root is not trusted"));
            }
        }
        if let Some(t) = a.timeout {
            settings.timeout_ms = Some(t.clamp(1, MAX_AGENT_TIMEOUT_MS));
        }
        let token_scope = auth::token_scope(&root);
        let first_origin = Origin::of_url(&prepared.url);
        let prepared = {
            let (resolved, inner, scope) =
                (resolved.clone(), self.inner.clone(), token_scope.clone());
            let mut p = prepared;
            off_thread(move || async move {
                let ctx = AuthContext {
                    http: &inner.http,
                    tokens: &inner.tokens,
                    interactive: false,
                    scope: &scope,
                };
                auth::apply(&resolved, &mut p, &ctx)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(p)
            })
            .await??
        };
        let mut wire = vec![prepared.clone()];
        let env = a.env.as_deref();
        let (mut resp, last) = self
            .send_following(peer, call, &policy, env, prepared, &settings, &mut wire)
            .await?;
        let same_origin = matches!((&first_origin, Origin::of_url(&last.url)),
            (Some(a), Some(b)) if a.same_origin(&b));
        if resp.status == 401 && same_origin {
            let retry = {
                let scope = token_scope.clone();
                let (resolved, inner, last, resp2) = (
                    resolved.clone(),
                    self.inner.clone(),
                    last.clone(),
                    resp.clone(),
                );
                off_thread(move || async move {
                    let ctx = AuthContext {
                        http: &inner.http,
                        tokens: &inner.tokens,
                        interactive: false,
                        scope: &scope,
                    };
                    auth::challenge(&resolved, &last, &resp2, &ctx).await
                })
                .await?
            };
            if let Ok(Some(retry)) = retry {
                wire.push(retry.clone());
                resp = self
                    .send_following(peer, call, &policy, env, retry, &settings, &mut wire)
                    .await?
                    .0;
            }
        }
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
                .map(|h| {
                    let v = if is_sensitive_header(&h.key) {
                        "[REDACTED]".to_owned()
                    } else {
                        redactor.mask(&h.value).into_owned()
                    };
                    (h.key.clone(), v)
                })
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
                // Only masked bytes touch the disk cache (same length).
                let masked = redactor.mask_bytes(&body);
                let r = cache.put(&meta2, &masked).map_err(|e| e.to_string())?;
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
        check_agent_vars(&agent_vars)?;
        let mut scopes = build_scopes(
            &root,
            &c,
            env_for(&root, a.env.as_deref()).as_deref(),
            &agent_vars,
        )?;
        let resolver = resolve_refs(&mut scopes, &c, self.inner.cfg.trust_for(&root)).await?;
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
        let auths: Vec<&Auth> = selected
            .iter()
            .map(|(anc, item)| Collection::effective_auth(anc, &item.request))
            .collect();
        check_auth_overrides(&auths, &scopes.saved_vars, &agent_vars)?;
        // Pre-flight every request the run would send.
        let mut confirm: Option<String> = None;
        // Confirmation prompts the human approves with this run; a script's
        // own sends that need any other confirmation are refused.
        let mut approved: BTreeSet<String> = BTreeSet::new();
        for (anc, item) in &selected {
            let url = resolve_url(&script_view(&item.request).url, &scopes.vars);
            let saved_url = resolve_url(&script_view(&item.request).url, &scopes.saved_vars);
            Self::check_origin_change(&policy, &saved_url, &url, !agent_vars.is_empty()).map_err(
                |e| {
                    call.decision = format!("deny: {e}");
                    format!("blocked by agent policy: {e}")
                },
            )?;
            let method = interpolate(&item.request.method, &scopes.vars).to_uppercase();
            match policy.decide_url(a.env.as_deref(), &method, &url) {
                Decision::Allow => {}
                d @ Decision::Deny(_) => {
                    return self.enforce(peer, call, d).await.map(|()| Value::Null);
                }
                Decision::Confirm(p) => {
                    approved.insert(p.clone());
                    confirm = Some(p);
                }
            }
            let resolved =
                auth::resolve(Collection::effective_auth(anc, &item.request), &scopes.vars);
            for u in auth_urls(&resolved) {
                let d = policy.decide_url(a.env.as_deref(), "POST", &u);
                if let d @ Decision::Deny(_) = d {
                    return self.enforce(peer, call, d).await.map(|()| Value::Null);
                }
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

        // Scripts run, but every network send they cause (the request itself
        // after script edits, redirect hops, `pm.sendRequest`) is checked
        // against the policy at send time.
        let guard = Arc::new(McpGuard {
            policy: policy.clone(),
            env: a.env.clone(),
            approved,
            denials: Mutex::new(Vec::new()),
        });
        let opts = RunOptions {
            guard: Some(guard.clone()),
            environment: scopes.env.clone(),
            environment_overrides: scopes.env_overrides.clone(),
            collection_overrides: scopes.collection_overrides.clone(),
            iterations,
            only: a.folder.clone(),
            base_dir: root.clone(),
            interactive: false,
            trust: self.inner.cfg.trust_for(&root),
            secret_resolver: resolver.map(|r| r as Arc<dyn rigel_engine::SecretResolver>),
            ..Default::default()
        };
        let runner = Runner::new(self.inner.http.clone(), Engines::default());
        let c2 = c.clone();
        let (summary, runtime) =
            off_thread(move || async move { runner.run_full(&c2, &opts, |_| {}).await }).await?;
        let denials = std::mem::take(&mut *guard.denials.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(first) = denials.first() {
            call.decision = format!("deny: {first}");
        }
        call.redactor
            .extend(runtime.secrets.iter().map(String::as_str));
        for h in &runtime.wire_headers {
            if is_sensitive_header(&h.key) {
                call.redactor.add(&h.value);
                if let Some((_, rest)) = h.value.split_once(' ') {
                    call.redactor.add(rest);
                }
            }
        }

        // Secrets created or changed at run time (scripts, token flows).
        let sv = &summary.variables;
        let before = &scopes.vars;
        let flagged: BTreeSet<&str> = c
            .meta
            .variables
            .iter()
            .chain(scopes.env.iter().flat_map(|e| &e.variables))
            .filter(|v| v.secret)
            .map(|v| v.key.as_str())
            .collect();
        for (after, was) in [
            (&sv.environment, &before.environment),
            (&sv.collection, &before.collection),
            (&sv.globals, &before.globals),
            (&sv.data, &before.data),
            (&sv.local, &before.local),
        ] {
            for (k, v) in after {
                let changed = was.get(k) != Some(v);
                if flagged.contains(k.as_str()) || (changed && is_secret_key(k)) {
                    call.redactor.add(v);
                }
            }
        }

        let all_failed: Vec<_> = summary.results.iter().filter(|r| r.failed()).collect();
        let failures: Vec<Value> = all_failed
            .iter()
            .take(MAX_FAILURES)
            .map(|r| {
                json!({
                    "iteration": r.iteration,
                    "path": shape::head(&r.path, 300),
                    "method": shape::head(&r.method, 20),
                    "url": shape::head(&redact_url(&r.url), 300),
                    "status": r.status,
                    "error": r.error.as_deref().map(|e| shape::head(e, 500)),
                    "failed_tests": r.tests.iter().filter(|t| t.status == TestStatus::Failed).take(20)
                        .map(|t| json!({"name": shape::head(&t.name, 200),
                                        "error": t.error.as_deref().map(|e| shape::head(e, 300))}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let s = &summary.stats;
        let restricted_notes = runtime.warnings.clone();
        let mut out = json!({
            "collection": summary.collection,
            "environment": summary.environment,
            "ok": summary.success(),
            "requests": s.requests,
            "requests_failed": s.requests_failed,
            "requests_skipped": s.requests_skipped,
            "tests": {"passed": s.tests_passed, "failed": s.tests_failed, "skipped": s.tests_skipped},
            "duration_ms": summary.duration_ms,
            "failures": failures,
            "failures_total": all_failed.len(),
            "failures_truncated": all_failed.len() > failures.len(),
            "policy_denials": denials.iter().take(10).collect::<Vec<_>>(),
        });
        if !restricted_notes.is_empty() {
            // Untrusted collection: say what was not done instead of passing silently.
            out["incomplete"] = json!(true);
            out["warnings"] = json!(restricted_notes);
        }
        Ok(out)
    }
}

/// Checks every send a run makes (including script-driven ones) against the
/// agent policy.
#[derive(Debug)]
struct McpGuard {
    policy: EffectivePolicy,
    env: Option<String>,
    approved: BTreeSet<String>,
    denials: Mutex<Vec<String>>,
}

impl SendGuard for McpGuard {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        let why = match self.policy.decide_url(self.env.as_deref(), method, url) {
            Decision::Allow => return Ok(()),
            Decision::Deny(r) => r,
            Decision::Confirm(p) if self.approved.contains(&p) => return Ok(()),
            Decision::Confirm(_) => {
                "needs human confirmation that was not granted for this run".to_owned()
            }
        };
        let mut d = self.denials.lock().unwrap_or_else(|e| e.into_inner());
        d.push(format!("{method} {}: {why}", redact_url(url)));
        Err(why)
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
        if used + n > cap {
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
                let v = if is_sensitive_header(k) {
                    "[REDACTED]".to_owned()
                } else {
                    e.redactor.mask(v).into_owned()
                };
                json!({"key": shape::head(k, 100), "value": shape::head(&v, 300)})
            })
            .collect();
        let total = hs.len();
        let (shown, truncated) = cap_array(hs, cap);
        return Ok(json!({
            "status": cached.meta().status,
            "headers": shown,
            "total_headers": total,
            "truncated": truncated,
        }));
    }
    let masked = e.redactor.mask_bytes(cached.body());
    let total = masked.len();
    if let Some(path) = &a.jsonpath {
        let v: Value =
            serde_json::from_slice(&masked).map_err(|e| format!("body is not valid JSON: {e}"))?;
        let (matches, n) = shape::jsonpath(&v, path, 10_000)?;
        let first_shape = matches.first().map(|v| shape::json_shape(v));
        let (shown, truncated) = cap_array(matches.into_iter().cloned().collect(), cap);
        let mut out = json!({
            "matches": shown,
            "total_matches": n,
            "truncated": truncated || shown.len() < n,
        });
        if shown.is_empty()
            && let Some(sh) = first_shape
        {
            out["first_match_shape"] = sh;
            out["note"] = json!("the first match exceeds the size cap; select a narrower path");
        }
        return Ok(out);
    }
    if let Some(range) = &a.range {
        let (start, end) = parse_range(range, total)?;
        let end = end.min(start.saturating_add(cap));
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
    if end <= start {
        return Err(format!("range {s:?} ends before its start"));
    }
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
