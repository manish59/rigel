//! Convert recorded HTTP exchanges into a git-friendly Rigel flow folder.
//!
//! Takes a sequence of [`RecordedExchange`]s (typically captured by [`crate::proxy::Proxy`])
//! and produces an [`ExportedFlow`]:
//!
//! * Strips volatile transport/hop-by-hop headers (`Host`, `Content-Length`, `Date`, …).
//! * Replaces the dominant `scheme://host[:port]` origin with `{{base_url}}` (preserving
//!   redacted `{{url_password}}` when a URL carries `user:pass@` userinfo).
//! * Omits binary, multipart, compressed, and proxy-truncated request bodies with a warning
//!   instead of writing corrupted or unredacted raw bytes.
//! * Runs **best-effort secret redaction BEFORE cross-step chaining**, so a chained value
//!   appearing inside a `Cookie` or `Authorization` header can never suppress redaction of
//!   other credentials in the same header. Sensitive headers and secret keys only accept a
//!   chained variable when the *entire* value (or entire credential after `<scheme> `)
//!   matches an earlier step's returned token/ID verbatim; otherwise they are redacted.
//! * Chains JSON response identifiers/tokens (`id`, `order_id`, `user_id`, `token`,
//!   `access_token`, `session_id`, and `data.<key>`) only on whole URL path segments, whole
//!   query/form/JSON string values, and whole header values (never arbitrary substrings).
//! * Emits starter `rigel.test` assertions on each step (HTTP status and JSON check).
//! * Refuses non-empty output directories unless `WriteOptions { force: true }` is passed,
//!   and cleans stale `*.req.toml` files on forced overwrite.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rigel_model::{
    Body, Environment, FolderMeta, KeyValue, Request, Script, ScriptLang, Scripts, Variable,
};
use serde_json::Value;

use crate::proxy::{Entry, Kind};

/// Volatile/transport headers stripped from recorded requests.
const VOLATILE_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "date",
    "connection",
    "keep-alive",
    "accept-encoding",
    "user-agent",
    "proxy-connection",
    "transfer-encoding",
];

/// Header names whose values are always treated as credentials (lowercase).
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api-key",
    "apikey",
    "x-auth-token",
    "x-access-token",
    "x-csrf-token",
    "x-xsrf-token",
    "ocp-apim-subscription-key",
    "x-session-id",
    "x-session-token",
    "x-secret-key",
    "x-signature",
];

/// Auth schemes preserved as prefixes when redacting `Authorization` headers.
const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "digest",
    "negotiate",
    "ntlm",
    "token",
    "hawk",
    "oauth",
    "aws4-hmac-sha256",
    "dpop",
    "mac",
];

/// Substrings in normalized key names (`-`, `_`, spaces removed, lowercase) that mark a
/// credential (aligned with `rigel-workspace::validate::checks` and widened for common
/// API/session keys).
const SECRET_SUBSTRINGS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "clientsecret",
    "credential",
    "session",
    "cookie",
    "signature",
    "subscriptionkey",
];

/// Exact normalized key names that represent session IDs or credentials even when short
/// or ending in `id` (checked before locator suffixes like `id`).
const SECRET_EXACT_NAMES: &[&str] = &[
    "key",
    "sig",
    "auth",
    "code",
    "sid",
    "sessionid",
    "jsessionid",
    "phpsessid",
    "csrf",
    "xsrf",
    "otp",
    "totp",
    "pin",
    "jwt",
    "bearer",
    "authcode",
];

/// JSON response keys eligible for automatic cross-step chaining.
const CHAIN_KEYS: &[&str] = &[
    "id",
    "order_id",
    "user_id",
    "token",
    "access_token",
    "session_id",
];

/// Minimum string length for specific response keys (`order_id`, `user_id`, `token`, …).
const MIN_CHAIN_VALUE_LEN: usize = 4;
/// Minimum string length for the generic `id` / `data.id` key to avoid false-positive chaining.
const MIN_GENERIC_ID_LEN: usize = 6;
/// Line length above which `rigel_secretscan::scan_text` skips scanning lines.
const MAX_SCAN_LINE_LEN: usize = 20_000;

/// Binary / non-text `Content-Type` values whose request bodies are omitted instead of
/// exported as lossy UTF-8 raw text.
const BINARY_CONTENT_TYPES: &[&str] = &[
    "application/octet-stream",
    "application/protobuf",
    "application/x-protobuf",
    "application/grpc",
    "application/gzip",
    "application/x-gzip",
    "application/zip",
    "application/pdf",
    "application/msgpack",
    "application/cbor",
    "multipart/form-data",
];

/// One recorded HTTP request/response exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedExchange {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub req_headers: Vec<(String, String)>,
    pub req_body: String,
    /// Full request body size reported by the proxy, when known; used to detect bodies
    /// truncated at the proxy's 256 KiB log cap.
    pub req_body_bytes: Option<u64>,
    pub resp_headers: Vec<(String, String)>,
    pub resp_body: String,
}

impl RecordedExchange {
    /// Convert a completed HTTP [`Entry`] from [`crate::proxy::Proxy`] into a
    /// [`RecordedExchange`]. Returns `None` for HTTPS `CONNECT` tunnels, in-flight
    /// entries, or entries missing a method/URL.
    pub fn from_proxy_entry(entry: &Entry) -> Option<Self> {
        if entry.kind != Kind::Http || entry.pending {
            return None;
        }
        if entry.method.trim().is_empty() || entry.url.trim().is_empty() {
            return None;
        }
        Some(Self {
            method: entry.method.clone(),
            url: entry.url.clone(),
            status: entry.status,
            req_headers: entry.req_headers.clone(),
            req_body: entry.req_body.clone(),
            req_body_bytes: Some(entry.bytes_up),
            resp_headers: entry.resp_headers.clone(),
            resp_body: entry.resp_body.clone(),
        })
    }
}

/// Options controlling [`exchanges_to_flow`].
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Display name written to `folder.toml`. When `None`, [`write_flow`] derives it from
    /// the output directory name.
    pub folder_name: Option<String>,
    /// Replace the dominant `scheme://host[:port]` origin with `{{base_url}}`.
    pub extract_base_url: bool,
    /// Automatically chain common JSON response identifiers/tokens into later steps.
    pub chain_values: bool,
    /// Emit starter `rigel.test` assertions on each step.
    pub starter_tests: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            folder_name: None,
            extract_base_url: true,
            chain_values: true,
            starter_tests: true,
        }
    }
}

/// Options controlling [`write_flow_with_options`].
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    /// Overwrite an existing non-empty output directory (removing stale `*.req.toml` and
    /// `folder.toml` files before writing).
    pub force: bool,
}

/// One numbered request file in an [`ExportedFlow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedStep {
    /// Numbered filename such as `01-post-orders.req.toml`.
    pub filename: String,
    /// Serialized request model.
    pub request: Request,
}

/// Output of [`exchanges_to_flow`]: folder metadata, numbered requests, extracted
/// non-secret environment variables, required secret variable names, and warnings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFlow {
    pub folder: FolderMeta,
    pub steps: Vec<ExportedStep>,
    /// Non-secret environment variables (e.g. `base_url`).
    pub env_vars: BTreeMap<String, String>,
    /// Required secret variable names whose literal values were redacted into `{{var}}`.
    pub secret_vars: BTreeSet<String>,
    /// Non-fatal warnings (omitted binary/truncated bodies, raw body caveats, etc.).
    pub warnings: Vec<String>,
}

/// Intermediate mutable representation of one step during conversion.
struct DraftStep {
    method: String,
    /// URL without query or fragment (already rewritten with `{{base_url}}` when matched).
    url: String,
    /// Original URL path (with chained segment substitutions applied), for naming/slugs.
    display_path: String,
    params: Vec<KeyValue>,
    headers: Vec<KeyValue>,
    body: DraftBody,
    status: u16,
    resp_is_json: bool,
    resp_has_json_ct: bool,
    /// `(var_name, js_path)` assignments to emit in this step's test script.
    chain_sets: Vec<(String, String)>,
}

enum DraftBody {
    None,
    Json(Value),
    FormUrlencoded(Vec<KeyValue>),
    Raw {
        text: String,
        content_type: Option<String>,
    },
}

/// Candidate value extracted from step `producer_idx`'s JSON response.
struct ChainCandidate {
    producer_idx: usize,
    base_var: String,
    js_path: String,
    value: String,
    /// Allocated variable name once this candidate is matched by a later step.
    allocated_var: Option<String>,
}

/// Tracks allocated placeholder variable names so identical values reuse the same
/// variable and distinct values never collide.
struct VarAllocator {
    used_names: HashSet<String>,
    /// `(base_name, raw_value)` -> allocated variable name.
    secret_map: HashMap<(String, String), String>,
    pub secret_vars: BTreeSet<String>,
}

impl VarAllocator {
    fn new() -> Self {
        Self {
            used_names: HashSet::new(),
            secret_map: HashMap::new(),
            secret_vars: BTreeSet::new(),
        }
    }

    fn reserve(&mut self, name: &str) {
        self.used_names.insert(name.to_owned());
    }

    fn alloc_unique(&mut self, base: &str) -> String {
        let base = sanitize_var_name(base);
        if self.used_names.insert(base.clone()) {
            return base;
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{base}_{n}");
            if self.used_names.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }

    fn alloc_secret(&mut self, base: &str, raw_value: &str) -> String {
        let base = sanitize_var_name(base);
        let key = (base.clone(), raw_value.to_owned());
        if let Some(existing) = self.secret_map.get(&key) {
            return existing.clone();
        }
        let name = self.alloc_unique(&base);
        self.secret_map.insert(key, name.clone());
        self.secret_vars.insert(name.clone());
        name
    }
}

/// Pure conversion from recorded HTTP exchanges to a Rigel flow.
pub fn exchanges_to_flow(exchanges: &[RecordedExchange], opts: &ExportOptions) -> ExportedFlow {
    let mut env_vars = BTreeMap::new();
    let mut alloc = VarAllocator::new();
    let mut warnings = Vec::new();

    let dominant_origin = if opts.extract_base_url {
        find_dominant_origin(exchanges)
    } else {
        None
    };
    if let Some(ref origin) = dominant_origin {
        env_vars.insert("base_url".to_owned(), origin.clone());
        alloc.reserve("base_url");
    }

    // Extract cross-step chain candidates from response JSON upfront so Phase 2 (redaction)
    // can safely allow exact whole-credential chaining (e.g. `Authorization: Bearer <token>`
    // where the *entire* token came from an earlier step) while ALWAYS redacting every other
    // sensitive header/field before Phase 3 runs.
    let mut candidates = if opts.chain_values && exchanges.len() > 1 {
        extract_chain_candidates(exchanges)
    } else {
        Vec::new()
    };

    // Phase 1: build drafts (strip volatile headers, split query params, apply {{base_url}},
    // omit binary/truncated bodies with warnings, parse JSON/form/raw bodies).
    let mut drafts: Vec<DraftStep> = exchanges
        .iter()
        .enumerate()
        .map(|(idx, ex)| {
            build_draft(
                idx,
                ex,
                dominant_origin.as_deref(),
                &mut alloc,
                &mut warnings,
            )
        })
        .collect();

    // Phase 2: secret redaction FIRST across URLs, params, headers, and bodies.
    // Sensitive fields only accept a chained variable when the *entire* credential equals
    // an earlier step's returned candidate; everything else is redacted immediately so
    // chaining can never suppress redaction (e.g. a chained `user_id` inside a `Cookie`
    // header containing a session ID).
    for (step_idx, draft) in drafts.iter_mut().enumerate() {
        let label = format!(
            "step {} ({} {})",
            step_idx + 1,
            draft.method,
            display_path_or_root(&draft.display_path)
        );
        redact_draft(
            step_idx,
            &label,
            draft,
            &mut candidates,
            &mut alloc,
            &mut warnings,
        );
    }

    // Phase 3: cross-step JSON value chaining on remaining non-secret whole segments/values.
    if opts.chain_values && drafts.len() > 1 && !candidates.is_empty() {
        apply_cross_step_chaining(&mut candidates, &mut drafts, &mut alloc);
    }

    // Emit `rigel.environment.set` on each producer step whose candidate was actually used
    // (either during exact-credential chaining in Phase 2 or whole-value chaining in Phase 3).
    for cand in candidates {
        if let Some(var) = cand.allocated_var {
            drafts[cand.producer_idx]
                .chain_sets
                .push((var, cand.js_path));
        }
    }

    // Phase 4: build final Requests + numbered filenames.
    let width = if drafts.len() >= 100 { 3 } else { 2 };
    let steps = drafts
        .into_iter()
        .enumerate()
        .map(|(idx, draft)| finalize_step(idx, width, draft, opts))
        .collect();

    let folder = FolderMeta {
        name: opts.folder_name.clone(),
        seq: 0,
        ..FolderMeta::default()
    };

    ExportedFlow {
        folder,
        steps,
        env_vars,
        secret_vars: alloc.secret_vars,
        warnings,
    }
}

/// Write `folder.toml` and all numbered `*.req.toml` files of `flow` into `dir`.
///
/// Refuses an existing non-empty directory; pass [`WriteOptions { force: true }`] to
/// [`write_flow_with_options`] to overwrite and clean stale `*.req.toml` files.
pub fn write_flow(dir: &Path, flow: &ExportedFlow) -> anyhow::Result<Vec<PathBuf>> {
    write_flow_with_options(dir, flow, &WriteOptions::default())
}

/// Write `folder.toml` and numbered `*.req.toml` files into `dir` with [`WriteOptions`].
///
/// Returns the paths of all written files (`folder.toml` first, followed by each request).
pub fn write_flow_with_options(
    dir: &Path,
    flow: &ExportedFlow,
    opts: &WriteOptions,
) -> anyhow::Result<Vec<PathBuf>> {
    if dir.exists() {
        if !dir.is_dir() {
            anyhow::bail!(
                "output path {} exists and is not a directory",
                dir.display()
            );
        }
        let non_empty = std::fs::read_dir(dir)?.next().is_some();
        if non_empty && !opts.force {
            anyhow::bail!(
                "output directory {} already exists and is not empty; pass --force to overwrite",
                dir.display()
            );
        }
        if non_empty && opts.force {
            // Clean stale generated flow files so fewer steps never leave old `*.req.toml` behind.
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == rigel_model::fs::FOLDER_FILE
                    || name.ends_with(rigel_model::fs::REQUEST_EXT)
                {
                    std::fs::remove_file(&path)?;
                }
            }
        }
    }

    std::fs::create_dir_all(dir)?;
    let mut written = Vec::with_capacity(flow.steps.len() + 1);

    let mut folder = flow.folder.clone();
    if folder.name.is_none()
        && let Some(name) = dir.file_name().and_then(|n| n.to_str())
        && !name.is_empty()
    {
        folder.name = Some(name.to_owned());
    }
    rigel_model::fs::save_folder_meta(dir, &folder)?;
    written.push(dir.join(rigel_model::fs::FOLDER_FILE));

    for step in &flow.steps {
        let path = dir.join(&step.filename);
        rigel_model::fs::save_request(&path, &step.request)?;
        written.push(path);
    }
    Ok(written)
}

/// Merge `flow.env_vars` (e.g. `base_url`) and empty `secret = true` stubs for
/// `flow.secret_vars` into `<project>/environments/<env_name>.toml` without overwriting
/// any existing variable values.
///
/// Requires `out_dir` (or one of its ancestors) to be inside a Rigel project containing
/// `rigel-project.toml`. Returns the path of the updated or created environment file.
pub fn sync_environment_vars(
    out_dir: &Path,
    env_name: &str,
    flow: &ExportedFlow,
) -> anyhow::Result<PathBuf> {
    let probe = nearest_existing_ancestor(out_dir);
    let project_root = rigel_model::project::find_project(&probe).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not inside a Rigel project (no {} above it); run `rigel new project` first or omit `--env`",
            out_dir.display(),
            rigel_model::project::PROJECT_FILE
        )
    })?;
    let env_dir = project_root.join(rigel_model::fs::ENV_DIR);
    let existing = rigel_model::fs::environment_files(&env_dir)?;

    let (mut env, path) = match existing
        .into_iter()
        .find(|(e, _)| e.name.eq_ignore_ascii_case(env_name))
    {
        Some((e, p)) => (e, p),
        None => {
            let p = env_dir.join(format!("{}.toml", rigel_model::fs::slugify(env_name)));
            (
                Environment {
                    name: env_name.to_owned(),
                    ..Environment::default()
                },
                p,
            )
        }
    };

    for (k, v) in &flow.env_vars {
        if !env
            .variables
            .iter()
            .any(|existing_var| existing_var.key == *k)
        {
            env.variables.push(Variable {
                key: k.clone(),
                value: v.clone(),
                secret: false,
                ..Variable::default()
            });
        }
    }
    for secret_key in &flow.secret_vars {
        if !env
            .variables
            .iter()
            .any(|existing_var| existing_var.key == *secret_key)
        {
            env.variables.push(Variable {
                key: secret_key.clone(),
                value: String::new(),
                secret: true,
                ..Variable::default()
            });
        }
    }

    rigel_model::fs::save_environment_file(&path, &env)?;
    Ok(path)
}

fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut cur = abs.as_path();
    while !cur.exists() {
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    cur.to_path_buf()
}

// ---------------------------------------------------------------------------
// Phase 1: Origin detection & draft construction
// ---------------------------------------------------------------------------

fn url_origin(parsed: &url::Url) -> Option<String> {
    let origin = parsed.origin();
    if origin.is_tuple() {
        Some(origin.ascii_serialization())
    } else {
        None
    }
}

fn find_dominant_origin(exchanges: &[RecordedExchange]) -> Option<String> {
    let mut counts: HashMap<String, (usize, usize)> = HashMap::new();
    for (idx, ex) in exchanges.iter().enumerate() {
        if let Ok(parsed) = url::Url::parse(&ex.url)
            && let Some(origin) = url_origin(&parsed)
        {
            counts
                .entry(origin)
                .and_modify(|(c, _)| *c += 1)
                .or_insert((1, idx));
        }
    }
    counts
        .into_iter()
        .max_by(|(_, (ca, fa)), (_, (cb, fb))| ca.cmp(cb).then_with(|| fb.cmp(fa)))
        .map(|(origin, _)| origin)
}

fn build_draft(
    idx: usize,
    ex: &RecordedExchange,
    dominant_origin: Option<&str>,
    alloc: &mut VarAllocator,
    warnings: &mut Vec<String>,
) -> DraftStep {
    let method = ex.method.trim().to_ascii_uppercase();

    let (url, display_path, params) = match url::Url::parse(&ex.url) {
        Ok(parsed) => {
            let path = parsed.path().to_owned();
            let params = parse_wire_query(parsed.query());
            let origin = url_origin(&parsed);
            let has_userinfo = !parsed.username().is_empty() || parsed.password().is_some();
            // When the URL carries `user:pass@` userinfo, preserve it with `{{url_password}}`
            // redaction rather than silently dropping credentials into `{{base_url}}`.
            let rewritten = if !has_userinfo
                && dominant_origin.is_some()
                && origin.as_deref() == dominant_origin
            {
                format!("{{{{base_url}}}}{path}")
            } else {
                build_url_without_query(&parsed, alloc)
            };
            (rewritten, path, params)
        }
        Err(_) => {
            let base = ex.url.split('#').next().unwrap_or(&ex.url);
            let (no_q, q) = base
                .split_once('?')
                .map_or((base, None), |(u, q)| (u, Some(q)));
            (no_q.to_owned(), no_q.to_owned(), parse_wire_query(q))
        }
    };

    let step_label = format!(
        "step {} ({method} {})",
        idx + 1,
        display_path_or_root(&display_path)
    );

    let req_ct = find_header(&ex.req_headers, "content-type").map(str::to_owned);
    let req_ce = find_header(&ex.req_headers, "content-encoding").map(str::to_owned);
    let headers: Vec<KeyValue> = ex
        .req_headers
        .iter()
        .filter(|(k, _)| !is_volatile_header(k))
        .map(|(k, v)| KeyValue::new(k.clone(), v.clone()))
        .collect();

    let body = parse_draft_body(
        &step_label,
        &ex.req_body,
        ex.req_body_bytes,
        req_ct.as_deref(),
        req_ce.as_deref(),
        warnings,
    );

    let resp_has_json_ct = find_header(&ex.resp_headers, "content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("json"));
    let resp_is_json = !ex.resp_body.trim().is_empty()
        && serde_json::from_str::<Value>(&ex.resp_body)
            .is_ok_and(|v| v.is_object() || v.is_array());

    DraftStep {
        method,
        url,
        display_path,
        params,
        headers,
        body,
        status: ex.status,
        resp_is_json,
        resp_has_json_ct,
        chain_sets: Vec::new(),
    }
}

fn build_url_without_query(parsed: &url::Url, alloc: &mut VarAllocator) -> String {
    let mut clean = parsed.clone();
    clean.set_query(None);
    clean.set_fragment(None);
    if let Some(pw) = parsed.password()
        && !pw.is_empty()
    {
        let var = alloc.alloc_secret("url_password", pw);
        // Build manually because Url::set_password percent-encodes `{{` / `}}`.
        let host = parsed.host_str().unwrap_or("");
        let port = parsed.port().map_or(String::new(), |p| format!(":{p}"));
        let user = parsed.username();
        return format!(
            "{}://{user}:{{{{{var}}}}}@{host}{port}{}",
            parsed.scheme(),
            parsed.path()
        );
    }
    clean.to_string()
}

fn parse_wire_query(query: Option<&str>) -> Vec<KeyValue> {
    let Some(q) = query else {
        return Vec::new();
    };
    q.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => KeyValue::new(k, v),
            None => KeyValue::new(part, ""),
        })
        .collect()
}

fn is_binary_content_type(ct_lower: &str) -> bool {
    BINARY_CONTENT_TYPES.contains(&ct_lower)
        || ct_lower.starts_with("image/")
        || ct_lower.starts_with("audio/")
        || ct_lower.starts_with("video/")
        || ct_lower.starts_with("font/")
}

fn is_compressed_encoding(ce: Option<&str>) -> bool {
    ce.is_some_and(|enc| {
        let lower = enc.trim().to_ascii_lowercase();
        !lower.is_empty() && lower != "identity"
    })
}

fn parse_draft_body(
    step_label: &str,
    raw: &str,
    full_bytes: Option<u64>,
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    warnings: &mut Vec<String>,
) -> DraftBody {
    if raw.is_empty() && full_bytes.unwrap_or(0) == 0 {
        return DraftBody::None;
    }

    // 1. Detect truncation at the proxy's capture cap.
    if let Some(total) = full_bytes
        && total > raw.len() as u64
    {
        warnings.push(format!(
            "{step_label}: request body omitted because it was truncated by the proxy ({total} bytes sent, {} bytes captured)",
            raw.len()
        ));
        return DraftBody::None;
    }

    let ct_lower = content_type
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
        .unwrap_or_default();

    // 2. Detect binary, multipart, compressed, or lossy-UTF-8 bodies.
    if is_binary_content_type(&ct_lower)
        || is_compressed_encoding(content_encoding)
        || raw.contains('\u{FFFD}')
        || raw.contains('\0')
    {
        let reason = if is_compressed_encoding(content_encoding) {
            format!(
                "Content-Encoding: {}",
                content_encoding.unwrap_or("compressed")
            )
        } else if !ct_lower.is_empty() {
            format!("Content-Type: {ct_lower}")
        } else {
            "non-UTF-8 / binary bytes".to_owned()
        };
        warnings.push(format!(
            "{step_label}: binary or multipart request body omitted ({reason})"
        ));
        return DraftBody::None;
    }

    let looks_json = ct_lower.contains("json")
        || (ct_lower.is_empty()
            && (raw.trim_start().starts_with('{') || raw.trim_start().starts_with('[')));
    if looks_json && let Ok(val) = serde_json::from_str::<Value>(raw) {
        return DraftBody::Json(val);
    }

    if ct_lower == "application/x-www-form-urlencoded" {
        let fields = url::form_urlencoded::parse(raw.as_bytes())
            .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
            .collect();
        return DraftBody::FormUrlencoded(fields);
    }

    let clean_ct = content_type.map(|s| s.split(';').next().unwrap_or(s).trim().to_owned());
    warnings.push(format!(
        "{step_label}: exported raw non-JSON request body; redaction is best-effort — review before committing"
    ));
    DraftBody::Raw {
        text: raw.to_owned(),
        content_type: clean_ct.filter(|s| !s.is_empty()),
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn is_volatile_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VOLATILE_HEADERS.contains(&lower.as_str())
}

// ---------------------------------------------------------------------------
// Candidate extraction & exact-match chaining helpers
// ---------------------------------------------------------------------------

fn extract_chain_candidates(exchanges: &[RecordedExchange]) -> Vec<ChainCandidate> {
    let mut seen_values: HashSet<String> = HashSet::new();
    let mut candidates = Vec::new();

    for (idx, ex) in exchanges.iter().enumerate() {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&ex.resp_body) else {
            continue;
        };

        for &key in CHAIN_KEYS {
            if let Some(Value::String(s)) = obj.get(key)
                && is_chainable_value(key, s)
                && seen_values.insert(s.clone())
            {
                candidates.push(ChainCandidate {
                    producer_idx: idx,
                    base_var: key.to_owned(),
                    js_path: key.to_owned(),
                    value: s.clone(),
                    allocated_var: None,
                });
            }
        }

        if let Some(Value::Object(data)) = obj.get("data") {
            for &key in CHAIN_KEYS {
                if let Some(Value::String(s)) = data.get(key)
                    && is_chainable_value(key, s)
                    && seen_values.insert(s.clone())
                {
                    candidates.push(ChainCandidate {
                        producer_idx: idx,
                        base_var: key.to_owned(),
                        js_path: format!("data.{key}"),
                        value: s.clone(),
                        allocated_var: None,
                    });
                }
            }
        }
    }

    candidates
}

fn is_chainable_value(key: &str, s: &str) -> bool {
    if s.contains("{{") || s.contains("}}") {
        return false;
    }
    if key == "id" {
        // Generic `id` requires at least 6 chars (or non-numeric >= 4? Keeping >= 6 chars
        // avoids short counters like "1001" or "item").
        s.len() >= MIN_GENERIC_ID_LEN
    } else {
        s.len() >= MIN_CHAIN_VALUE_LEN
    }
}

/// If `exact_value` matches a candidate produced by a step strictly before `step_idx`,
/// allocate (or reuse) its chained variable name and return `Some("{{var}}")`.
fn try_chain_exact_value(
    step_idx: usize,
    exact_value: &str,
    candidates: &mut [ChainCandidate],
    alloc: &mut VarAllocator,
) -> Option<String> {
    let cand = candidates
        .iter_mut()
        .find(|c| c.producer_idx < step_idx && c.value == exact_value)?;
    let var = match &cand.allocated_var {
        Some(existing) => existing.clone(),
        None => {
            let v = alloc.alloc_unique(&cand.base_var);
            cand.allocated_var = Some(v.clone());
            v
        }
    };
    Some(format!("{{{{{var}}}}}"))
}

// ---------------------------------------------------------------------------
// Phase 2: Secret redaction (runs BEFORE general chaining)
// ---------------------------------------------------------------------------

/// True ONLY when the entire trimmed string is a single `{{var}}` placeholder.
fn is_exact_placeholder(s: &str) -> bool {
    let t = s.trim();
    if !(t.starts_with("{{") && t.ends_with("}}") && t.len() > 4) {
        return false;
    }
    let inner = &t[2..t.len() - 2];
    !inner.contains("{{") && !inner.contains("}}")
}

fn is_secret_key_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    if SECRET_EXACT_NAMES.contains(&n.as_str()) {
        return true;
    }
    let locator = [
        "url", "uri", "endpoint", "path", "host", "id", "name", "ttl",
    ]
    .iter()
    .any(|s| n.ends_with(s));
    !locator && SECRET_SUBSTRINGS.iter().any(|w| n.contains(w))
}

fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_HEADERS.contains(&lower.as_str()) || is_secret_key_name(name)
}

fn redact_draft(
    step_idx: usize,
    step_label: &str,
    draft: &mut DraftStep,
    candidates: &mut [ChainCandidate],
    alloc: &mut VarAllocator,
    warnings: &mut Vec<String>,
) {
    // 1. URL path (for embedded tokens / webhooks).
    draft.url = redact_scanned_secrets(&draft.url, alloc, warnings, step_label);
    draft.display_path = redact_scanned_secrets(&draft.display_path, alloc, warnings, step_label);

    // 2. Query parameters.
    for p in &mut draft.params {
        if !p.value.is_empty()
            && !is_exact_placeholder(&p.value)
            && is_secret_key_name(&p.key)
            && !rigel_secretscan::is_paging_cursor(&p.key, &p.value)
        {
            if let Some(chained) = try_chain_exact_value(step_idx, &p.value, candidates, alloc) {
                p.value = chained;
            } else {
                let var = alloc.alloc_secret(&p.key, &p.value);
                p.value = format!("{{{{{var}}}}}");
            }
        } else {
            p.value = redact_scanned_secrets(&p.value, alloc, warnings, step_label);
        }
    }

    // 3. Headers.
    for h in &mut draft.headers {
        redact_header(step_idx, step_label, h, candidates, alloc, warnings);
    }

    // 4. Body.
    match &mut draft.body {
        DraftBody::None => {}
        DraftBody::Json(val) => {
            redact_json_value(step_idx, step_label, val, candidates, alloc, warnings);
        }
        DraftBody::FormUrlencoded(fields) => {
            for f in fields {
                if !f.value.is_empty()
                    && !is_exact_placeholder(&f.value)
                    && is_secret_key_name(&f.key)
                    && !rigel_secretscan::is_paging_cursor(&f.key, &f.value)
                {
                    if let Some(chained) =
                        try_chain_exact_value(step_idx, &f.value, candidates, alloc)
                    {
                        f.value = chained;
                    } else {
                        let var = alloc.alloc_secret(&f.key, &f.value);
                        f.value = format!("{{{{{var}}}}}");
                    }
                } else {
                    f.value = redact_scanned_secrets(&f.value, alloc, warnings, step_label);
                }
            }
        }
        DraftBody::Raw { text, .. } => {
            *text = redact_scanned_secrets(text, alloc, warnings, step_label);
        }
    }
}

fn redact_header(
    step_idx: usize,
    step_label: &str,
    h: &mut KeyValue,
    candidates: &mut [ChainCandidate],
    alloc: &mut VarAllocator,
    warnings: &mut Vec<String>,
) {
    let lower = h.key.to_ascii_lowercase();
    let trimmed = h.value.trim();
    if trimmed.is_empty() {
        return;
    }

    if lower == "authorization" || lower == "proxy-authorization" {
        let prefix = if lower == "proxy-authorization" {
            "proxy_auth"
        } else {
            "auth"
        };
        if let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace) {
            let cred = rest.trim();
            if !cred.is_empty() && AUTH_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme)) {
                if is_exact_placeholder(cred) {
                    return;
                }
                if let Some(chained) = try_chain_exact_value(step_idx, cred, candidates, alloc) {
                    h.value = format!("{scheme} {chained}");
                    return;
                }
                let base_var = match scheme.to_ascii_lowercase().as_str() {
                    "bearer" | "token" => format!("{prefix}_token"),
                    "basic" => format!("{prefix}_basic"),
                    other => format!("{prefix}_{other}"),
                };
                let var = alloc.alloc_secret(&base_var, cred);
                h.value = format!("{scheme} {{{{{var}}}}}");
                return;
            }
        }
        if is_exact_placeholder(trimmed) {
            return;
        }
        if let Some(chained) = try_chain_exact_value(step_idx, trimmed, candidates, alloc) {
            h.value = chained;
            return;
        }
        let var = alloc.alloc_secret(&lower, trimmed);
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    if lower == "cookie" || lower == "set-cookie" {
        if is_exact_placeholder(trimmed) {
            return;
        }
        // Always redact the entire Cookie header so no session cookie can ever survive
        // alongside another cookie pair (even if another cookie holds a chained user_id).
        let var = alloc.alloc_secret(&lower, trimmed);
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    if matches!(lower.as_str(), "x-api-key" | "api-key" | "apikey") {
        if is_exact_placeholder(trimmed) {
            return;
        }
        if let Some(chained) = try_chain_exact_value(step_idx, trimmed, candidates, alloc) {
            h.value = chained;
            return;
        }
        let var = alloc.alloc_secret("api_key", trimmed);
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    if is_sensitive_header(&h.key) && !rigel_secretscan::is_paging_cursor(&h.key, trimmed) {
        if is_exact_placeholder(trimmed) {
            return;
        }
        if let Some(chained) = try_chain_exact_value(step_idx, trimmed, candidates, alloc) {
            h.value = chained;
            return;
        }
        let var = alloc.alloc_secret(&h.key, trimmed);
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    h.value = redact_scanned_secrets(&h.value, alloc, warnings, step_label);
}

fn redact_json_value(
    step_idx: usize,
    step_label: &str,
    val: &mut Value,
    candidates: &mut [ChainCandidate],
    alloc: &mut VarAllocator,
    warnings: &mut Vec<String>,
) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                match v {
                    Value::String(s) => {
                        if !s.is_empty()
                            && !is_exact_placeholder(s)
                            && is_secret_key_name(k)
                            && !rigel_secretscan::is_paging_cursor(k, s)
                        {
                            if let Some(chained) =
                                try_chain_exact_value(step_idx, s, candidates, alloc)
                            {
                                *s = chained;
                            } else {
                                let var = alloc.alloc_secret(k, s);
                                *s = format!("{{{{{var}}}}}");
                            }
                        } else {
                            *s = redact_scanned_secrets(s, alloc, warnings, step_label);
                        }
                    }
                    Value::Number(num) if is_secret_key_name(k) => {
                        let raw = num.to_string();
                        let var = alloc.alloc_secret(k, &raw);
                        *v = Value::String(format!("{{{{{var}}}}}"));
                    }
                    _ => redact_json_value(step_idx, step_label, v, candidates, alloc, warnings),
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                redact_json_value(step_idx, step_label, item, candidates, alloc, warnings);
            }
        }
        Value::String(s) => {
            *s = redact_scanned_secrets(s, alloc, warnings, step_label);
        }
        _ => {}
    }
}

/// Replace any secrets detected by `rigel_secretscan` (plus PEM private keys and lines
/// exceeding `rigel_secretscan`'s 20,000-byte line limit) with `{{var_name}}` placeholders.
fn redact_scanned_secrets(
    input: &str,
    alloc: &mut VarAllocator,
    warnings: &mut Vec<String>,
    step_label: &str,
) -> String {
    let mut text = redact_pem_private_keys(input, alloc);

    // `rigel_secretscan::scan_text` skips lines > 20,000 bytes; refuse to export such
    // unscanned lines verbatim.
    if text.lines().any(|line| line.len() > MAX_SCAN_LINE_LEN) {
        let mut rebuilt = Vec::new();
        let mut omitted = false;
        for line in text.split('\n') {
            if line.len() > MAX_SCAN_LINE_LEN {
                let var = alloc.alloc_secret("redacted_value", line);
                rebuilt.push(format!("{{{{{var}}}}}"));
                omitted = true;
            } else {
                rebuilt.push(line.to_owned());
            }
        }
        if omitted {
            warnings.push(format!(
                "{step_label}: replaced oversized line (> {MAX_SCAN_LINE_LEN} bytes) with a placeholder because it exceeds the secret-scanner line limit"
            ));
            text = rebuilt.join("\n");
        }
    }

    const SENTINEL: &str = "\u{001F}RIGEL_SECRET_SLOT\u{001F}";

    for _ in 0..64 {
        let findings = rigel_secretscan::scan_text("exchange", &text);
        let Some(first) = findings.first() else {
            return text;
        };
        let base_var = rule_to_var_name(&first.rule);
        match rigel_secretscan::replace_secret(&text, first, SENTINEL) {
            Some((replaced, secret)) => {
                let var = alloc.alloc_secret(base_var, &secret);
                text = replaced.replacen(SENTINEL, &format!("{{{{{var}}}}}"), 1);
            }
            None => {
                // Fallback when `replace_secret` cannot locate the exact span (e.g. a lone
                // PEM header line): mask the entire offending line and keep scanning so
                // subsequent findings are never left unredacted.
                let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
                if let Some(slot) = first.line.checked_sub(1).and_then(|i| lines.get_mut(i)) {
                    let var = alloc.alloc_secret(base_var, slot);
                    *slot = format!("{{{{{var}}}}}");
                    text = lines.join("\n");
                } else {
                    let var = alloc.alloc_secret(base_var, &text);
                    return format!("{{{{{var}}}}}");
                }
            }
        }
    }

    // If secrets still remain after 64 replacements, refuse to export the remainder verbatim.
    if !rigel_secretscan::scan_text("exchange", &text).is_empty() {
        warnings.push(format!(
            "{step_label}: exceeded 64 secret-scanner matches in one value; replaced entire value with a placeholder"
        ));
        let var = alloc.alloc_secret("redacted_value", &text);
        return format!("{{{{{var}}}}}");
    }

    text
}

fn redact_pem_private_keys(input: &str, alloc: &mut VarAllocator) -> String {
    let mut out = input.to_owned();
    while let Some(start) = out.find("-----BEGIN ") {
        let after_begin = &out[start..];
        let Some(header_end) = after_begin.find("PRIVATE KEY") else {
            break;
        };
        let end_marker = "-----END ";
        let block_end = if let Some(rel_end) = after_begin[header_end..].find(end_marker) {
            let end_start = start + header_end + rel_end;
            match out[end_start..].find("-----") {
                Some(first_dash) => {
                    let after_first = end_start + first_dash + 5;
                    match out[after_first..].find("-----") {
                        Some(second_dash) => after_first + second_dash + 5,
                        None => out.len(),
                    }
                }
                None => out.len(),
            }
        } else {
            match after_begin.find('\n') {
                Some(nl) => start + nl,
                None => out.len(),
            }
        };
        let secret = out[start..block_end].to_owned();
        let var = alloc.alloc_secret("private_key", &secret);
        out.replace_range(start..block_end, &format!("{{{{{var}}}}}"));
    }
    out
}

fn rule_to_var_name(rule: &str) -> &str {
    match rule {
        "aws.access_key_id" => "aws_access_key_id",
        "aws.secret_access_key" => "aws_secret_access_key",
        "github.token" => "github_token",
        "github.fine_grained_pat" => "github_pat",
        "slack.token" => "slack_token",
        "slack.webhook" => "slack_webhook",
        "stripe.live_key" | "stripe.test_key" => "stripe_api_key",
        "private_key" | "private_key.der_base64" => "private_key",
        "jwt" => "jwt_token",
        "authorization.high_entropy" => "auth_token",
        _ => "secret_value",
    }
}

fn sanitize_var_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut underscore = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            underscore = false;
        } else if !underscore && !out.is_empty() {
            out.push('_');
            underscore = true;
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "secret_value".to_owned()
    } else if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("v_{trimmed}")
    } else {
        trimmed
    }
}

// ---------------------------------------------------------------------------
// Phase 3: Whole-segment / whole-value cross-step chaining
// ---------------------------------------------------------------------------

fn apply_cross_step_chaining(
    candidates: &mut [ChainCandidate],
    drafts: &mut [DraftStep],
    alloc: &mut VarAllocator,
) {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .value
            .len()
            .cmp(&candidates[a].value.len())
            .then_with(|| candidates[a].producer_idx.cmp(&candidates[b].producer_idx))
    });

    for (step_idx, draft) in drafts.iter_mut().enumerate().skip(1) {
        for &cand_idx in &order {
            if candidates[cand_idx].producer_idx >= step_idx {
                continue;
            }
            let needle = candidates[cand_idx].value.clone();
            if !draft_matches_whole_value(draft, &needle) {
                continue;
            }
            let var = match &candidates[cand_idx].allocated_var {
                Some(existing) => existing.clone(),
                None => {
                    let v = alloc.alloc_unique(&candidates[cand_idx].base_var);
                    candidates[cand_idx].allocated_var = Some(v.clone());
                    v
                }
            };
            let placeholder = format!("{{{{{var}}}}}");
            replace_whole_value_in_draft(draft, &needle, &placeholder);
        }
    }
}

/// Split a request URL into `(prefix, path)` where `prefix` is either `{{base_url}}`,
/// `scheme://authority`, or empty.
fn split_url_prefix_and_path(url: &str) -> (&str, &str) {
    if let Some(rest) = url.strip_prefix("{{base_url}}") {
        return ("{{base_url}}", rest);
    }
    if let Some(scheme_pos) = url.find("://") {
        let after_scheme = scheme_pos + 3;
        if let Some(slash) = url[after_scheme..].find('/') {
            let split_at = after_scheme + slash;
            return (&url[..split_at], &url[split_at..]);
        }
        return (url, "");
    }
    ("", url)
}

fn path_has_exact_segment(path: &str, needle: &str) -> bool {
    path.split('/').any(|seg| seg == needle)
}

fn replace_exact_path_segment(path: &str, needle: &str, placeholder: &str) -> String {
    path.split('/')
        .map(|seg| if seg == needle { placeholder } else { seg })
        .collect::<Vec<_>>()
        .join("/")
}

fn draft_matches_whole_value(draft: &DraftStep, needle: &str) -> bool {
    let (_, path) = split_url_prefix_and_path(&draft.url);
    if path_has_exact_segment(path, needle) {
        return true;
    }
    if draft.params.iter().any(|p| p.value == needle) {
        return true;
    }
    if draft.headers.iter().any(|h| h.value.trim() == needle) {
        return true;
    }
    match &draft.body {
        DraftBody::None => false,
        DraftBody::Json(val) => json_has_exact_str(val, needle),
        DraftBody::FormUrlencoded(fields) => fields.iter().any(|f| f.value == needle),
        DraftBody::Raw { text, .. } => text.trim() == needle,
    }
}

fn json_has_exact_str(val: &Value, needle: &str) -> bool {
    match val {
        Value::String(s) => s == needle,
        Value::Array(arr) => arr.iter().any(|v| json_has_exact_str(v, needle)),
        Value::Object(map) => map.values().any(|v| json_has_exact_str(v, needle)),
        _ => false,
    }
}

fn replace_whole_value_in_draft(draft: &mut DraftStep, needle: &str, placeholder: &str) {
    let (prefix, path) = split_url_prefix_and_path(&draft.url);
    if path_has_exact_segment(path, needle) {
        let new_path = replace_exact_path_segment(path, needle, placeholder);
        draft.url = format!("{prefix}{new_path}");
    }
    if path_has_exact_segment(&draft.display_path, needle) {
        draft.display_path = replace_exact_path_segment(&draft.display_path, needle, placeholder);
    }
    for p in &mut draft.params {
        if p.value == needle {
            p.value = placeholder.to_owned();
        }
    }
    for h in &mut draft.headers {
        if h.value.trim() == needle {
            h.value = placeholder.to_owned();
        }
    }
    match &mut draft.body {
        DraftBody::None => {}
        DraftBody::Json(val) => replace_exact_str_in_json(val, needle, placeholder),
        DraftBody::FormUrlencoded(fields) => {
            for f in fields {
                if f.value == needle {
                    f.value = placeholder.to_owned();
                }
            }
        }
        DraftBody::Raw { text, .. } => {
            if text.trim() == needle {
                *text = placeholder.to_owned();
            }
        }
    }
}

fn replace_exact_str_in_json(val: &mut Value, needle: &str, placeholder: &str) {
    match val {
        Value::String(s) => {
            if s == needle {
                *s = placeholder.to_owned();
            }
        }
        Value::Array(arr) => {
            for item in arr {
                replace_exact_str_in_json(item, needle, placeholder);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                replace_exact_str_in_json(v, needle, placeholder);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Phase 4: Finalizing Request & numbered filenames
// ---------------------------------------------------------------------------

fn finalize_step(idx: usize, width: usize, draft: DraftStep, opts: &ExportOptions) -> ExportedStep {
    let seq = (idx + 1) as u32;
    let name = format!(
        "{} {}",
        draft.method,
        display_path_or_root(&draft.display_path)
    );
    let filename = build_step_filename(idx + 1, width, &draft.method, &draft.display_path);

    let test_code = build_test_script(&draft, opts);
    let body = match draft.body {
        DraftBody::None => Body::None,
        DraftBody::Json(val) => Body::Json {
            text: serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
        },
        DraftBody::FormUrlencoded(fields) => Body::FormUrlencoded { fields },
        DraftBody::Raw { text, content_type } => Body::Raw { text, content_type },
    };

    let scripts = match test_code {
        Some(code) => Scripts {
            tests: Some(Script {
                lang: ScriptLang::Js,
                code,
            }),
            ..Scripts::default()
        },
        None => Scripts::default(),
    };

    let mut request = Request::new(name, draft.method, draft.url);
    request.seq = seq;
    request.params = draft.params;
    request.headers = draft.headers;
    request.body = body;
    request.scripts = scripts;

    ExportedStep { filename, request }
}

fn display_path_or_root(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

fn build_step_filename(num: usize, width: usize, method: &str, path: &str) -> String {
    let static_segments: Vec<&str> = path
        .split('/')
        .filter(|s| !s.is_empty() && !s.contains("{{"))
        .take(4)
        .collect();

    let raw_slug = if static_segments.is_empty() {
        format!("{method}-root")
    } else {
        format!("{method}-{}", static_segments.join("-"))
    };
    let mut slug = rigel_model::fs::slugify(&raw_slug);
    if slug.len() > 48 {
        slug.truncate(48);
        slug = slug.trim_end_matches('-').to_owned();
    }
    format!("{num:0width$}-{slug}{}", rigel_model::fs::REQUEST_EXT)
}

fn build_test_script(draft: &DraftStep, opts: &ExportOptions) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();

    if opts.starter_tests {
        if draft.status > 0 {
            lines.push(format!(
                "rigel.test(\"status is {}\", () => rigel.response.to.have.status({}));",
                draft.status, draft.status
            ));
        }
        if draft.resp_is_json {
            if draft.resp_has_json_ct {
                lines.push(
                    "rigel.test(\"response is JSON\", () => {\n  rigel.expect(rigel.response.headers.get(\"content-type\") || \"\").to.include(\"json\");\n  rigel.response.json();\n});"
                        .to_owned(),
                );
            } else {
                lines.push(
                    "rigel.test(\"response is valid JSON\", () => {\n  rigel.response.json();\n});"
                        .to_owned(),
                );
            }
        }
    }

    for (var, js_path) in &draft.chain_sets {
        lines.push(format!(
            "rigel.environment.set(\"{var}\", rigel.response.json().{js_path});"
        ));
    }

    if lines.is_empty() {
        None
    } else {
        let mut code = lines.join("\n");
        code.push('\n');
        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::CollectionMeta;
    use rigel_model::fs::save_collection_meta;
    use rigel_model::project::{PROJECT_FILE, ProjectMeta};

    fn ex(
        method: &str,
        url: &str,
        status: u16,
        req_headers: Vec<(&str, &str)>,
        req_body: &str,
        resp_headers: Vec<(&str, &str)>,
        resp_body: &str,
    ) -> RecordedExchange {
        RecordedExchange {
            method: method.into(),
            url: url.into(),
            status,
            req_headers: req_headers
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            req_body: req_body.into(),
            req_body_bytes: None,
            resp_headers: resp_headers
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            resp_body: resp_body.into(),
        }
    }

    #[test]
    fn strips_volatile_headers_and_keeps_app_headers() {
        let recorded = vec![ex(
            "GET",
            "http://127.0.0.1:8080/health",
            200,
            vec![
                ("Host", "127.0.0.1:8080"),
                ("Content-Length", "0"),
                ("Date", "Fri, 18 Dec 2026 17:00:00 GMT"),
                ("Connection", "keep-alive"),
                ("Keep-Alive", "timeout=5"),
                ("Accept-Encoding", "gzip, deflate"),
                ("User-Agent", "curl/8.7.1"),
                ("Proxy-Connection", "Keep-Alive"),
                ("Transfer-Encoding", "chunked"),
                ("Accept", "application/json"),
                ("X-Trace-Id", "trace-abc"),
            ],
            "",
            vec![("Content-Type", "application/json")],
            r#"{"ok":true}"#,
        )];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());
        assert_eq!(flow.steps.len(), 1);
        let keys: Vec<&str> = flow.steps[0]
            .request
            .headers
            .iter()
            .map(|h| h.key.as_str())
            .collect();
        assert_eq!(keys, vec!["Accept", "X-Trace-Id"]);
    }

    #[test]
    fn redacts_secrets_and_emits_zero_literal_secrets_in_toml() {
        // Construct secrets at runtime so this test file never trips secret scanners.
        let gh_token = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
        let aws_key = format!("AKIA{}", "QYLPMN5HHHFPZAM2");
        let api_key = "sk_live_secret_value_99887766";
        let cookie = "session=supersecretcookie12345";
        let query_token = "tok_query_secret_987654";
        let body_password = "correct-horse-battery-staple";
        let sub_key = "apim-sub-key-abcdef123456";

        let recorded = vec![ex(
            "POST",
            &format!(
                "http://127.0.0.1:9000/v1/login?api_token={query_token}&sig=hmac_abc123&page=2"
            ),
            200,
            vec![
                ("Authorization", &format!("Bearer {gh_token}")),
                ("Cookie", cookie),
                ("X-Api-Key", api_key),
                ("Ocp-Apim-Subscription-Key", sub_key),
                ("X-Custom-Key", &aws_key),
                ("Content-Type", "application/json"),
            ],
            &format!(r#"{{"username":"alice","password":"{body_password}","pin":987654}}"#),
            vec![("Content-Type", "application/json")],
            r#"{"ok":true}"#,
        )];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());
        let dir = tempfile::tempdir().unwrap();
        let written = write_flow(dir.path(), &flow).unwrap();
        assert_eq!(written.len(), 2);

        let toml_text = std::fs::read_to_string(&written[1]).unwrap();
        for secret in [
            gh_token.as_str(),
            aws_key.as_str(),
            api_key,
            cookie,
            query_token,
            body_password,
            sub_key,
            "hmac_abc123",
            "987654",
        ] {
            assert!(
                !toml_text.contains(secret),
                "literal secret leaked into TOML: {secret}\n{toml_text}"
            );
        }

        assert!(
            rigel_secretscan::scan_text("step.req.toml", &toml_text).is_empty(),
            "secretscan flagged generated TOML:\n{toml_text}"
        );

        assert!(flow.secret_vars.contains("auth_token"));
        assert!(flow.secret_vars.contains("cookie"));
        assert!(flow.secret_vars.contains("api_key"));
        assert!(flow.secret_vars.contains("ocp_apim_subscription_key"));
        assert!(flow.secret_vars.contains("aws_access_key_id"));
        assert!(flow.secret_vars.contains("api_token"));
        assert!(flow.secret_vars.contains("sig"));
        assert!(flow.secret_vars.contains("password"));
        assert!(flow.secret_vars.contains("pin"));

        let req = &flow.steps[0].request;
        assert!(req.params.iter().any(|p| p.key == "page" && p.value == "2"));
        assert!(
            req.headers
                .iter()
                .any(|h| h.key == "Authorization" && h.value == "Bearer {{auth_token}}")
        );
    }

    #[test]
    fn chained_user_id_never_suppresses_cookie_or_bearer_redaction() {
        // Security regression test: step 1 returns `user_id = "u_42abc"`, step 2 sends a
        // `Cookie` containing both a session secret and `u_42abc`, plus an `Authorization`
        // header containing `u_42abc` as a substring of a larger secret token.
        let recorded = vec![
            ex(
                "POST",
                "http://127.0.0.1:8080/users",
                201,
                vec![("Content-Type", "application/json")],
                r#"{"name":"ada"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"user_id":"u_42abc"}"#,
            ),
            ex(
                "GET",
                "http://127.0.0.1:8080/users/u_42abc",
                200,
                vec![
                    ("Cookie", "sid=9f8e7d6c5b4a; uid=u_42abc"),
                    ("Authorization", "Bearer tok_u_42abc_secret999"),
                ],
                "",
                vec![("Content-Type", "application/json")],
                r#"{"ok":true}"#,
            ),
        ];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());
        let dir = tempfile::tempdir().unwrap();
        let written = write_flow(dir.path(), &flow).unwrap();
        let step2_toml = std::fs::read_to_string(&written[2]).unwrap();

        assert!(
            !step2_toml.contains("9f8e7d6c5b4a"),
            "session cookie leaked into TOML:\n{step2_toml}"
        );
        assert!(
            !step2_toml.contains("secret999"),
            "bearer token leaked into TOML:\n{step2_toml}"
        );
        assert!(flow.secret_vars.contains("cookie"));
        assert!(flow.secret_vars.contains("auth_token"));
        // Meanwhile the path segment `/users/u_42abc` still chains cleanly!
        assert_eq!(flow.steps[1].request.url, "{{base_url}}/users/{{user_id}}");
    }

    #[test]
    fn chaining_never_corrupts_partial_substrings_or_short_numeric_ids() {
        let recorded = vec![
            ex(
                "POST",
                "http://127.0.0.1:8080/items",
                201,
                vec![("Content-Type", "application/json")],
                r#"{"name":"bolt"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"id":"1001","order_id":"ord_1001"}"#,
            ),
            ex(
                "GET",
                "http://127.0.0.1:8080/items/10012?code_ref=ord_1001_extra&order=ord_1001",
                200,
                vec![("X-Trace", "trace-ord_1001-xyz")],
                "",
                vec![("Content-Type", "application/json")],
                r#"{"ok":true}"#,
            ),
            ex(
                "GET",
                "http://127.0.0.1:8080/orders/ord_1001/detail",
                200,
                vec![],
                "",
                vec![("Content-Type", "application/json")],
                r#"{"ok":true}"#,
            ),
            ex(
                "POST",
                "http://127.0.0.1:8080/notes",
                201,
                vec![("Content-Type", "application/json")],
                r#"{"note":"see ord_1001 for info","order_id":"ord_1001"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"ok":true}"#,
            ),
        ];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());

        // `/items/10012` MUST NOT become `/items/{{id}}2`!
        assert_eq!(flow.steps[1].request.url, "{{base_url}}/items/10012");
        // Partial query value stays untouched; exact query value chains.
        assert!(
            flow.steps[1]
                .request
                .params
                .iter()
                .any(|p| p.key == "code_ref" && p.value == "ord_1001_extra")
        );
        assert!(
            flow.steps[1]
                .request
                .params
                .iter()
                .any(|p| p.key == "order" && p.value == "{{order_id}}")
        );
        // Partial header substring stays untouched.
        assert!(
            flow.steps[1]
                .request
                .headers
                .iter()
                .any(|h| h.key == "X-Trace" && h.value == "trace-ord_1001-xyz")
        );
        // Exact path segment chains.
        assert_eq!(
            flow.steps[2].request.url,
            "{{base_url}}/orders/{{order_id}}/detail"
        );
        // In JSON body, partial string stays untouched while exact string value chains.
        let Body::Json { text } = &flow.steps[3].request.body else {
            panic!("expected JSON body");
        };
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["note"], "see ord_1001 for info");
        assert_eq!(parsed["order_id"], "{{order_id}}");
    }

    #[test]
    fn extracts_dominant_base_url_and_preserves_redacted_userinfo() {
        let recorded = vec![
            ex(
                "GET",
                "http://127.0.0.1:4000/orders",
                200,
                vec![],
                "",
                vec![],
                "[]",
            ),
            ex(
                "POST",
                "http://alice:hunter2@127.0.0.1:4000/orders",
                201,
                vec![],
                "{}",
                vec![],
                "{}",
            ),
            ex(
                "GET",
                "http://other.local:5000/status",
                200,
                vec![],
                "",
                vec![],
                "{}",
            ),
        ];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());
        assert_eq!(
            flow.env_vars.get("base_url").map(String::as_str),
            Some("http://127.0.0.1:4000")
        );
        assert_eq!(flow.steps[0].request.url, "{{base_url}}/orders");
        assert_eq!(
            flow.steps[1].request.url,
            "http://alice:{{url_password}}@127.0.0.1:4000/orders"
        );
        assert!(flow.secret_vars.contains("url_password"));
        assert_eq!(flow.steps[2].request.url, "http://other.local:5000/status");
    }

    #[test]
    fn omits_binary_and_truncated_request_bodies_with_warnings() {
        let mut truncated = ex(
            "POST",
            "http://127.0.0.1:8080/bulk",
            202,
            vec![("Content-Type", "application/json")],
            r#"{"password":"secret_in_truncated_json","items":["a","b"#,
            vec![],
            "",
        );
        truncated.req_body_bytes = Some(300_000);

        let binary = ex(
            "POST",
            "http://127.0.0.1:8080/upload",
            200,
            vec![("Content-Type", "application/octet-stream")],
            "raw\u{FFFD}binary",
            vec![],
            "",
        );

        let multipart = ex(
            "POST",
            "http://127.0.0.1:8080/files",
            200,
            vec![("Content-Type", "multipart/form-data; boundary=----abc")],
            "------abc\r\nContent-Disposition: form-data; name=\"secret\"\r\n\r\nhunter2\r\n------abc--",
            vec![],
            "",
        );

        let flow = exchanges_to_flow(&[truncated, binary, multipart], &ExportOptions::default());
        assert_eq!(flow.steps[0].request.body, Body::None);
        assert_eq!(flow.steps[1].request.body, Body::None);
        assert_eq!(flow.steps[2].request.body, Body::None);
        assert_eq!(flow.warnings.len(), 3, "{:?}", flow.warnings);
        assert!(flow.warnings[0].contains("truncated"));
        assert!(flow.warnings[1].contains("binary"));
        assert!(flow.warnings[2].contains("multipart"));
    }

    #[test]
    fn chains_json_ids_and_tokens_across_steps() {
        let recorded = vec![
            ex(
                "POST",
                "http://127.0.0.1:8080/auth/login",
                200,
                vec![("Content-Type", "application/json")],
                r#"{"email":"ada@example.test"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"access_token":"tok_session_abcdef123456"}"#,
            ),
            ex(
                "POST",
                "http://127.0.0.1:8080/orders",
                201,
                vec![
                    ("Authorization", "Bearer tok_session_abcdef123456"),
                    ("Content-Type", "application/json"),
                ],
                r#"{"sku":"widget-1"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"data":{"id":"ord_987654"}}"#,
            ),
            ex(
                "GET",
                "http://127.0.0.1:8080/orders/ord_987654?ref=ord_987654",
                200,
                vec![("Authorization", "Bearer tok_session_abcdef123456")],
                "",
                vec![("Content-Type", "application/json")],
                r#"{"id":"ord_987654","status":"paid"}"#,
            ),
            ex(
                "POST",
                "http://127.0.0.1:8080/receipts",
                201,
                vec![
                    ("Authorization", "Bearer tok_session_abcdef123456"),
                    ("Content-Type", "application/json"),
                ],
                r#"{"order_ref":"ord_987654"}"#,
                vec![("Content-Type", "application/json")],
                r#"{"ok":true}"#,
            ),
        ];

        let flow = exchanges_to_flow(&recorded, &ExportOptions::default());

        assert_eq!(flow.steps[0].filename, "01-post-auth-login.req.toml");
        assert_eq!(flow.steps[1].filename, "02-post-orders.req.toml");
        assert_eq!(flow.steps[2].filename, "03-get-orders.req.toml");
        assert_eq!(flow.steps[3].filename, "04-post-receipts.req.toml");

        let s1_code = &flow.steps[0].request.scripts.tests.as_ref().unwrap().code;
        assert!(
            s1_code.contains(
                r#"rigel.environment.set("access_token", rigel.response.json().access_token);"#
            ),
            "{s1_code}"
        );

        assert!(
            flow.steps[1]
                .request
                .headers
                .iter()
                .any(|h| h.key == "Authorization" && h.value == "Bearer {{access_token}}")
        );
        let s2_code = &flow.steps[1].request.scripts.tests.as_ref().unwrap().code;
        assert!(
            s2_code.contains(r#"rigel.environment.set("id", rigel.response.json().data.id);"#),
            "{s2_code}"
        );

        assert_eq!(flow.steps[2].request.url, "{{base_url}}/orders/{{id}}");
        assert!(
            flow.steps[2]
                .request
                .params
                .iter()
                .any(|p| p.key == "ref" && p.value == "{{id}}")
        );

        let Body::Json { text } = &flow.steps[3].request.body else {
            panic!("expected JSON body");
        };
        assert!(text.contains("{{id}}"), "{text}");
        assert!(!text.contains("ord_987654"), "{text}");

        assert!(flow.secret_vars.is_empty(), "{:?}", flow.secret_vars);
    }

    #[test]
    fn write_flow_refuses_non_empty_dir_unless_force_and_cleans_stale_steps() {
        let two_steps = exchanges_to_flow(
            &[
                ex(
                    "GET",
                    "http://127.0.0.1:8080/a",
                    200,
                    vec![],
                    "",
                    vec![],
                    "{}",
                ),
                ex(
                    "GET",
                    "http://127.0.0.1:8080/b",
                    200,
                    vec![],
                    "",
                    vec![],
                    "{}",
                ),
            ],
            &ExportOptions::default(),
        );
        let one_step = exchanges_to_flow(
            &[ex(
                "GET",
                "http://127.0.0.1:8080/a",
                200,
                vec![],
                "",
                vec![],
                "{}",
            )],
            &ExportOptions::default(),
        );

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("flow");
        write_flow(&out, &two_steps).unwrap();
        assert!(out.join("02-get-b.req.toml").is_file());

        // Without --force: refused, stale file untouched.
        let err = write_flow(&out, &one_step).unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");
        assert!(out.join("02-get-b.req.toml").is_file());

        // With --force: succeeds and cleans stale `02-get-b.req.toml`.
        write_flow_with_options(&out, &one_step, &WriteOptions { force: true }).unwrap();
        assert!(out.join("folder.toml").is_file());
        assert!(out.join("01-get-a.req.toml").is_file());
        assert!(!out.join("02-get-b.req.toml").exists());
    }

    #[test]
    fn written_flow_with_synced_env_passes_rigel_validate_and_round_trips() {
        let recorded = vec![
            ex(
                "POST",
                "http://127.0.0.1:8080/orders",
                201,
                vec![
                    ("Authorization", "Bearer static_secret_token_abc123456"),
                    ("Content-Type", "application/json"),
                    ("Host", "127.0.0.1:8080"),
                ],
                r#"{"sku":"book-1","qty":2}"#,
                vec![("Content-Type", "application/json")],
                r#"{"order_id":"ord_xyz789"}"#,
            ),
            ex(
                "GET",
                "http://127.0.0.1:8080/orders/ord_xyz789",
                200,
                vec![("Authorization", "Bearer static_secret_token_abc123456")],
                "",
                vec![("Content-Type", "application/json")],
                r#"{"order_id":"ord_xyz789","status":"new"}"#,
            ),
        ];

        let opts = ExportOptions {
            folder_name: Some("Checkout Flow".into()),
            ..ExportOptions::default()
        };
        let flow = exchanges_to_flow(&recorded, &opts);

        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path();
        let pm = ProjectMeta {
            name: "demo".into(),
            id: "demo-1".into(),
            environment: Some("local".into()),
            ..ProjectMeta::default()
        };
        std::fs::write(
            proj.join(PROJECT_FILE),
            toml::to_string_pretty(&pm).unwrap(),
        )
        .unwrap();

        let col_dir = proj.join("collections").join("api");
        save_collection_meta(
            &col_dir,
            &CollectionMeta {
                name: "api".into(),
                format: rigel_model::FORMAT_VERSION,
                description: None,
                auth: rigel_model::Auth::Inherit,
                scripts: Scripts::default(),
                git: rigel_model::GitSettings::default(),
                network: None,
            },
        )
        .unwrap();

        let flow_dir = col_dir.join("checkout");
        let written = write_flow(&flow_dir, &flow).unwrap();
        assert_eq!(written.len(), 3);

        // Sync `base_url` and empty `secret = true` stubs into `environments/local.toml`.
        let env_path = sync_environment_vars(&flow_dir, "local", &flow).unwrap();
        let env_toml = std::fs::read_to_string(&env_path).unwrap();
        assert!(env_toml.contains("base_url"));
        assert!(env_toml.contains("auth_token"));
        assert!(!env_toml.contains("static_secret_token_abc123456"));

        let report = rigel_workspace::validate::validate(proj);
        assert!(
            report.ok() && report.problems.is_empty(),
            "rigel validate reported problems: {:#?}",
            report.problems
        );

        let loaded = rigel_model::fs::load_collection(&col_dir).unwrap();
        let flat = loaded.flatten();
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].1.request.method, "POST");
        assert_eq!(flat[1].1.request.url, "{{base_url}}/orders/{{order_id}}");
    }
}
