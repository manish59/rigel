//! Convert recorded HTTP exchanges into a git-friendly Rigel flow folder.
//!
//! Takes a sequence of [`RecordedExchange`]s (typically captured by [`crate::proxy::Proxy`])
//! and produces an [`ExportedFlow`]:
//!
//! * Strips volatile transport/hop-by-hop headers (`Host`, `Content-Length`, `Date`, …).
//! * Replaces the dominant `scheme://host[:port]` origin with `{{base_url}}`.
//! * Chains JSON response identifiers/tokens (`id`, `order_id`, `user_id`, `token`,
//!   `access_token`, `session_id`, and `data.<key>`) that appear verbatim in later steps
//!   via `rigel.environment.set(...)` + `{{var}}`.
//! * Redacts sensitive headers, credential-shaped query/body fields, and secrets detected
//!   by `rigel-secretscan` into `{{var}}` placeholders so zero literal secrets are written
//!   to `.req.toml`.
//! * Emits starter `rigel.test` assertions on each step (HTTP status and JSON check).
//! * Writes `folder.toml` + numbered `*.req.toml` files passing `rigel validate`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rigel_model::{Body, FolderMeta, KeyValue, Request, Script, ScriptLang, Scripts};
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
    "x-api-key",
    "api-key",
    "apikey",
    "x-auth-token",
    "x-access-token",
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

/// Credential-shaped key substrings (matches `rigel-workspace::validate::checks`).
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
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

/// Minimum string length for a response value to be auto-chained across steps.
const MIN_CHAIN_VALUE_LEN: usize = 4;

/// One recorded HTTP request/response exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedExchange {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub req_headers: Vec<(String, String)>,
    pub req_body: String,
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

/// One numbered request file in an [`ExportedFlow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedStep {
    /// Numbered filename such as `01-post-orders.req.toml`.
    pub filename: String,
    /// Serialized request model.
    pub request: Request,
}

/// Output of [`exchanges_to_flow`]: folder metadata, numbered requests, extracted
/// non-secret environment variables, and required secret variable names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFlow {
    pub folder: FolderMeta,
    pub steps: Vec<ExportedStep>,
    /// Non-secret environment variables (e.g. `base_url`).
    pub env_vars: BTreeMap<String, String>,
    /// Required secret variable names whose literal values were redacted into `{{var}}`.
    pub secret_vars: BTreeSet<String>,
}

/// Intermediate mutable representation of one step during conversion.
struct DraftStep {
    method: String,
    /// URL without query or fragment (already rewritten with `{{base_url}}` when matched).
    url: String,
    /// Original URL path (with chained substitutions applied), for naming/slugs.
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

/// Pure conversion from recorded HTTP exchanges to a validated Rigel flow.
pub fn exchanges_to_flow(exchanges: &[RecordedExchange], opts: &ExportOptions) -> ExportedFlow {
    let mut env_vars = BTreeMap::new();
    let mut alloc = VarAllocator::new();

    let dominant_origin = if opts.extract_base_url {
        find_dominant_origin(exchanges)
    } else {
        None
    };
    if let Some(ref origin) = dominant_origin {
        env_vars.insert("base_url".to_owned(), origin.clone());
        alloc.reserve("base_url");
    }

    // Phase 1: build drafts (strip volatile headers, split query params, apply {{base_url}},
    // parse request/response bodies).
    let mut drafts: Vec<DraftStep> = exchanges
        .iter()
        .map(|ex| build_draft(ex, dominant_origin.as_deref(), &mut alloc))
        .collect();

    // Phase 2: cross-step JSON value chaining (runs before static secret redaction so a
    // token returned by step i and sent by step j is chained rather than treated as static).
    if opts.chain_values && drafts.len() > 1 {
        apply_cross_step_chaining(exchanges, &mut drafts, &mut alloc);
    }

    // Phase 3: secret redaction across URLs, params, headers, and bodies.
    for draft in &mut drafts {
        redact_draft(draft, &mut alloc);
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
    }
}

/// Write `folder.toml` and all numbered `*.req.toml` files of `flow` into `dir`.
///
/// Returns the paths of all written files (`folder.toml` first, followed by each request).
pub fn write_flow(dir: &Path, flow: &ExportedFlow) -> anyhow::Result<Vec<PathBuf>> {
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
    ex: &RecordedExchange,
    dominant_origin: Option<&str>,
    alloc: &mut VarAllocator,
) -> DraftStep {
    let method = ex.method.trim().to_ascii_uppercase();

    let (url, display_path, params) = match url::Url::parse(&ex.url) {
        Ok(parsed) => {
            let path = parsed.path().to_owned();
            let params = parse_wire_query(parsed.query());
            let origin = url_origin(&parsed);
            let rewritten = if dominant_origin.is_some() && origin.as_deref() == dominant_origin {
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

    let req_ct = find_header(&ex.req_headers, "content-type").map(str::to_owned);
    let headers: Vec<KeyValue> = ex
        .req_headers
        .iter()
        .filter(|(k, _)| !is_volatile_header(k))
        .map(|(k, v)| KeyValue::new(k.clone(), v.clone()))
        .collect();

    let body = parse_draft_body(&ex.req_body, req_ct.as_deref());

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

fn parse_draft_body(raw: &str, content_type: Option<&str>) -> DraftBody {
    if raw.is_empty() {
        return DraftBody::None;
    }
    let ct_lower = content_type
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
        .unwrap_or_default();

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
// Phase 2: Cross-step value chaining
// ---------------------------------------------------------------------------

fn extract_chain_candidates(exchanges: &[RecordedExchange]) -> Vec<ChainCandidate> {
    let mut seen_values: HashSet<String> = HashSet::new();
    let mut candidates = Vec::new();

    for (idx, ex) in exchanges.iter().enumerate() {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&ex.resp_body) else {
            continue;
        };

        // Top-level candidate keys.
        for &key in CHAIN_KEYS {
            if let Some(Value::String(s)) = obj.get(key)
                && is_chainable_value(s)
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

        // Nested `data.<key>` candidate keys.
        if let Some(Value::Object(data)) = obj.get("data") {
            for &key in CHAIN_KEYS {
                if let Some(Value::String(s)) = data.get(key)
                    && is_chainable_value(s)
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

fn is_chainable_value(s: &str) -> bool {
    s.len() >= MIN_CHAIN_VALUE_LEN && !s.contains("{{") && !s.contains("}}")
}

fn apply_cross_step_chaining(
    exchanges: &[RecordedExchange],
    drafts: &mut [DraftStep],
    alloc: &mut VarAllocator,
) {
    let mut candidates = extract_chain_candidates(exchanges);
    if candidates.is_empty() {
        return;
    }

    // Order candidate indices by descending value length so longer tokens match before
    // any shorter substring.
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
            if !draft_contains_value(draft, &needle) {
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
            replace_value_in_draft(draft, &needle, &placeholder);
        }
    }

    // Record `rigel.environment.set` on each producer step whose candidate was actually used.
    for cand in candidates {
        if let Some(var) = cand.allocated_var {
            drafts[cand.producer_idx]
                .chain_sets
                .push((var, cand.js_path));
        }
    }
}

fn draft_contains_value(draft: &DraftStep, needle: &str) -> bool {
    if draft.url.contains(needle) {
        return true;
    }
    if draft.params.iter().any(|p| p.value.contains(needle)) {
        return true;
    }
    if draft.headers.iter().any(|h| h.value.contains(needle)) {
        return true;
    }
    match &draft.body {
        DraftBody::None => false,
        DraftBody::Json(val) => json_contains_str(val, needle),
        DraftBody::FormUrlencoded(fields) => fields.iter().any(|f| f.value.contains(needle)),
        DraftBody::Raw { text, .. } => text.contains(needle),
    }
}

fn json_contains_str(val: &Value, needle: &str) -> bool {
    match val {
        Value::String(s) => s.contains(needle),
        Value::Array(arr) => arr.iter().any(|v| json_contains_str(v, needle)),
        Value::Object(map) => map.values().any(|v| json_contains_str(v, needle)),
        _ => false,
    }
}

fn replace_value_in_draft(draft: &mut DraftStep, needle: &str, placeholder: &str) {
    if draft.url.contains(needle) {
        draft.url = draft.url.replace(needle, placeholder);
    }
    if draft.display_path.contains(needle) {
        draft.display_path = draft.display_path.replace(needle, placeholder);
    }
    for p in &mut draft.params {
        if p.value.contains(needle) {
            p.value = p.value.replace(needle, placeholder);
        }
    }
    for h in &mut draft.headers {
        if h.value.contains(needle) {
            h.value = h.value.replace(needle, placeholder);
        }
    }
    match &mut draft.body {
        DraftBody::None => {}
        DraftBody::Json(val) => replace_str_in_json(val, needle, placeholder),
        DraftBody::FormUrlencoded(fields) => {
            for f in fields {
                if f.value.contains(needle) {
                    f.value = f.value.replace(needle, placeholder);
                }
            }
        }
        DraftBody::Raw { text, .. } => {
            if text.contains(needle) {
                *text = text.replace(needle, placeholder);
            }
        }
    }
}

fn replace_str_in_json(val: &mut Value, needle: &str, placeholder: &str) {
    match val {
        Value::String(s) => {
            if s.contains(needle) {
                *s = s.replace(needle, placeholder);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                replace_str_in_json(item, needle, placeholder);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                replace_str_in_json(v, needle, placeholder);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Phase 3: Secret redaction
// ---------------------------------------------------------------------------

fn is_secret_key_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    let locator = [
        "url", "uri", "endpoint", "path", "host", "id", "name", "ttl",
    ]
    .iter()
    .any(|s| n.ends_with(s));
    !locator && SECRET_WORDS.iter().any(|w| n.contains(w))
}

fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_HEADERS.contains(&lower.as_str()) || is_secret_key_name(name)
}

fn redact_draft(draft: &mut DraftStep, alloc: &mut VarAllocator) {
    // 1. URL path (for embedded tokens / webhooks).
    draft.url = redact_scanned_secrets(&draft.url, alloc);
    draft.display_path = redact_scanned_secrets(&draft.display_path, alloc);

    // 2. Query parameters.
    for p in &mut draft.params {
        if !p.value.is_empty()
            && !p.value.contains("{{")
            && is_secret_key_name(&p.key)
            && !rigel_secretscan::is_paging_cursor(&p.key, &p.value)
        {
            let var = alloc.alloc_secret(&p.key, &p.value);
            p.value = format!("{{{{{var}}}}}");
        } else {
            p.value = redact_scanned_secrets(&p.value, alloc);
        }
    }

    // 3. Headers.
    for h in &mut draft.headers {
        redact_header(h, alloc);
    }

    // 4. Body.
    match &mut draft.body {
        DraftBody::None => {}
        DraftBody::Json(val) => redact_json_value(val, alloc),
        DraftBody::FormUrlencoded(fields) => {
            for f in fields {
                if !f.value.is_empty()
                    && !f.value.contains("{{")
                    && is_secret_key_name(&f.key)
                    && !rigel_secretscan::is_paging_cursor(&f.key, &f.value)
                {
                    let var = alloc.alloc_secret(&f.key, &f.value);
                    f.value = format!("{{{{{var}}}}}");
                } else {
                    f.value = redact_scanned_secrets(&f.value, alloc);
                }
            }
        }
        DraftBody::Raw { text, .. } => {
            *text = redact_scanned_secrets(text, alloc);
        }
    }
}

fn redact_header(h: &mut KeyValue, alloc: &mut VarAllocator) {
    let lower = h.key.to_ascii_lowercase();
    if h.value.trim().is_empty() {
        return;
    }

    if lower == "authorization" || lower == "proxy-authorization" {
        if h.value.contains("{{") {
            h.value = redact_scanned_secrets(&h.value, alloc);
            return;
        }
        let prefix = if lower == "proxy-authorization" {
            "proxy_auth"
        } else {
            "auth"
        };
        if let Some((scheme, rest)) = h.value.trim().split_once(char::is_whitespace) {
            let cred = rest.trim();
            if !cred.is_empty() && AUTH_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme)) {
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
        let var = alloc.alloc_secret(&lower, h.value.trim());
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    if lower == "cookie" {
        if !h.value.contains("{{") {
            let var = alloc.alloc_secret("cookie", h.value.trim());
            h.value = format!("{{{{{var}}}}}");
        } else {
            h.value = redact_scanned_secrets(&h.value, alloc);
        }
        return;
    }

    if matches!(lower.as_str(), "x-api-key" | "api-key" | "apikey") {
        if !h.value.contains("{{") {
            let var = alloc.alloc_secret("api_key", h.value.trim());
            h.value = format!("{{{{{var}}}}}");
        } else {
            h.value = redact_scanned_secrets(&h.value, alloc);
        }
        return;
    }

    if is_sensitive_header(&h.key)
        && !h.value.contains("{{")
        && !rigel_secretscan::is_paging_cursor(&h.key, &h.value)
    {
        let var = alloc.alloc_secret(&h.key, h.value.trim());
        h.value = format!("{{{{{var}}}}}");
        return;
    }

    h.value = redact_scanned_secrets(&h.value, alloc);
}

fn redact_json_value(val: &mut Value, alloc: &mut VarAllocator) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if let Value::String(s) = v {
                    if !s.is_empty()
                        && !s.contains("{{")
                        && is_secret_key_name(k)
                        && !rigel_secretscan::is_paging_cursor(k, s)
                    {
                        let var = alloc.alloc_secret(k, s);
                        *s = format!("{{{{{var}}}}}");
                    } else {
                        *s = redact_scanned_secrets(s, alloc);
                    }
                } else {
                    redact_json_value(v, alloc);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                redact_json_value(item, alloc);
            }
        }
        Value::String(s) => {
            *s = redact_scanned_secrets(s, alloc);
        }
        _ => {}
    }
}

/// Replace any secrets detected by `rigel_secretscan` (plus PEM private keys) with
/// `{{var_name}}` placeholders and register each variable name in `alloc`.
fn redact_scanned_secrets(input: &str, alloc: &mut VarAllocator) -> String {
    let mut text = redact_pem_private_keys(input, alloc);
    const SENTINEL: &str = "\u{001F}RIGEL_SECRET_SLOT\u{001F}";

    for _ in 0..64 {
        let findings = rigel_secretscan::scan_text("exchange", &text);
        let Some(first) = findings.first() else {
            break;
        };
        let base_var = rule_to_var_name(&first.rule);
        match rigel_secretscan::replace_secret(&text, first, SENTINEL) {
            Some((replaced, secret)) => {
                let var = alloc.alloc_secret(base_var, &secret);
                text = replaced.replacen(SENTINEL, &format!("{{{{{var}}}}}"), 1);
            }
            None => {
                // e.g. a lone `-----BEGIN ... PRIVATE KEY-----` header without an END line.
                let var = alloc.alloc_secret(base_var, &first.redacted);
                text = text.replace("-----BEGIN ", &format!("{{{{{var}}}}} "));
                break;
            }
        }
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
            // Only the begin line is present.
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
    // Keep static path segments (skipping templated `{{var}}` segments) for clean names like
    // `01-post-orders.req.toml`, `02-get-orders.req.toml`.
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
    use rigel_model::fs::{save_collection_meta, save_environment_in};
    use rigel_model::project::{PROJECT_FILE, ProjectMeta};
    use rigel_model::{CollectionMeta, Environment, Variable};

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

        let recorded = vec![ex(
            "POST",
            &format!("http://127.0.0.1:9000/v1/login?api_token={query_token}&page=2"),
            200,
            vec![
                ("Authorization", &format!("Bearer {gh_token}")),
                ("Cookie", cookie),
                ("X-Api-Key", api_key),
                ("X-Custom-Key", &aws_key),
                ("Content-Type", "application/json"),
            ],
            &format!(r#"{{"username":"alice","password":"{body_password}"}}"#),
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
        ] {
            assert!(
                !toml_text.contains(secret),
                "literal secret leaked into TOML: {secret}\n{toml_text}"
            );
        }

        // `rigel_secretscan` must report zero findings on the written TOML.
        assert!(
            rigel_secretscan::scan_text("step.req.toml", &toml_text).is_empty(),
            "secretscan flagged generated TOML:\n{toml_text}"
        );

        // Required secret variables are recorded in `flow.secret_vars`.
        assert!(flow.secret_vars.contains("auth_token"));
        assert!(flow.secret_vars.contains("cookie"));
        assert!(flow.secret_vars.contains("api_key"));
        assert!(flow.secret_vars.contains("aws_access_key_id"));
        assert!(flow.secret_vars.contains("api_token"));
        assert!(flow.secret_vars.contains("password"));

        // Non-secret query param and JSON field stay intact.
        let req = &flow.steps[0].request;
        assert!(req.params.iter().any(|p| p.key == "page" && p.value == "2"));
        assert!(
            req.headers
                .iter()
                .any(|h| h.key == "Authorization" && h.value == "Bearer {{auth_token}}")
        );
    }

    #[test]
    fn extracts_dominant_base_url_origin() {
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
                "http://127.0.0.1:4000/orders",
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
        assert_eq!(flow.steps[1].request.url, "{{base_url}}/orders");
        assert_eq!(flow.steps[2].request.url, "http://other.local:5000/status");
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

        // Filenames are numbered and use static path segments.
        assert_eq!(flow.steps[0].filename, "01-post-auth-login.req.toml");
        assert_eq!(flow.steps[1].filename, "02-post-orders.req.toml");
        assert_eq!(flow.steps[2].filename, "03-get-orders.req.toml");
        assert_eq!(flow.steps[3].filename, "04-post-receipts.req.toml");

        // Step 1 emits `access_token` setter.
        let s1_code = &flow.steps[0].request.scripts.tests.as_ref().unwrap().code;
        assert!(
            s1_code.contains(
                r#"rigel.environment.set("access_token", rigel.response.json().access_token);"#
            ),
            "{s1_code}"
        );
        assert!(s1_code.contains("rigel.response.to.have.status(200)"));

        // Step 2 uses `{{access_token}}` and emits nested `data.id` setter.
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
        assert!(s2_code.contains("rigel.response.to.have.status(201)"));

        // Step 3 substitutes `{{id}}` in URL path and query param, and `{{access_token}}` in header.
        assert_eq!(flow.steps[2].request.url, "{{base_url}}/orders/{{id}}");
        assert!(
            flow.steps[2]
                .request
                .params
                .iter()
                .any(|p| p.key == "ref" && p.value == "{{id}}")
        );

        // Step 4 substitutes `{{id}}` in JSON request body.
        let Body::Json { text } = &flow.steps[3].request.body else {
            panic!("expected JSON body");
        };
        assert!(text.contains("{{id}}"), "{text}");
        assert!(!text.contains("ord_987654"), "{text}");

        // Chained token is produced at runtime, so no static secret vars are needed.
        assert!(flow.secret_vars.is_empty(), "{:?}", flow.secret_vars);
    }

    #[test]
    fn written_flow_passes_rigel_validate_and_round_trips() {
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

        // Build a minimal Rigel project and write the recorded flow inside a collection.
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

        let mut env_vars: Vec<Variable> = flow
            .env_vars
            .iter()
            .map(|(k, v)| Variable {
                key: k.clone(),
                value: v.clone(),
                ..Variable::default()
            })
            .collect();
        for secret_key in &flow.secret_vars {
            env_vars.push(Variable {
                key: secret_key.clone(),
                value: String::new(),
                secret: true,
                ..Variable::default()
            });
        }
        save_environment_in(
            &proj.join("environments"),
            &Environment {
                name: "local".into(),
                color: None,
                variables: env_vars,
                hosts: BTreeMap::new(),
            },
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

        // Validate the entire project with `rigel_workspace::validate`.
        let report = rigel_workspace::validate::validate(proj);
        assert!(
            report.ok() && report.problems.is_empty(),
            "rigel validate reported problems: {:#?}",
            report.problems
        );

        // Round-trip load via `rigel_model::fs::load_collection`.
        let loaded = rigel_model::fs::load_collection(&col_dir).unwrap();
        let flat = loaded.flatten();
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].1.request.method, "POST");
        assert_eq!(flat[1].1.request.url, "{{base_url}}/orders/{{order_id}}");
    }
}
