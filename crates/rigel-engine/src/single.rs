//! Single-request execution: the per-request pipeline shared by the
//! collection [`Runner`](crate::Runner) and one-off sends (the desktop app).
//!
//! Pipeline: pre-request scripts (collection, folders, request), prepare,
//! auth, send with 401 challenge retry, test scripts.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rigel_model::{
    Collection, Environment, Folder, Item, NetworkSettings, Request, RequestSettings, Script,
    Scripts,
};
use rigel_script::{
    CookieEntry, Engines, Header, HostRequest, Limits, NextRequest, Phase, ScriptError, ScriptHost,
    ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest, ScriptResponse, VarMap, VariableScopes,
    Visualizer,
};

use crate::auth::{self, AuthContext, TokenCache};
use crate::http::{
    AllowedFiles, HttpClient, HttpError, HttpResponse, PreparedBody, PreparedRequest, Timing,
    script_view,
};
use crate::runner::RequestResult;

/// How much the collection being run is trusted.
///
/// `Restricted` runs no scripts, ignores request-level proxy/TLS overrides and
/// refuses file reads from the collection (file body parts, binary bodies).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trust {
    /// The collection is trusted (the default for library callers).
    #[default]
    Full,
    /// The collection is untrusted: see the type docs.
    Restricted,
}

/// The environment's `[hosts]` aliases for this run. A restricted (untrusted) collection's
/// aliases are ignored, like its proxy and TLS overrides: a cloned repo must not be able to
/// route traffic (with the user's secrets) to an address of its choosing. Aliases to a
/// non-loopback address are allowed but flagged.
pub(crate) fn aliases_for(
    env: Option<&Environment>,
    trust: Trust,
    log: &RuntimeLog,
) -> rigel_model::hosts::HostAliases {
    let Some(env) = env.filter(|e| !e.hosts.is_empty()) else {
        return Default::default();
    };
    if trust == Trust::Restricted {
        log.warn("[hosts] aliases ignored: workspace not trusted");
        return Default::default();
    }
    for (host, ip) in &env.hosts {
        if !ip.is_loopback() {
            log.warn(&format!(
                "host alias {host} -> {ip}: traffic to {host} goes to a non-loopback address"
            ));
        }
    }
    env.host_aliases()
}

/// Warning recorded when scripts are not run in restricted mode.
pub const SCRIPTS_SKIPPED: &str = "scripts skipped: workspace not trusted";

/// Options for sending one request outside a collection run.
#[derive(Debug, Clone)]
pub struct SendOptions {
    /// Selected environment (its enabled variables seed the environment scope).
    pub environment: Option<Environment>,
    /// Environment values that override the environment file (resolved secrets).
    pub environment_overrides: VarMap,
    /// Run values the send starts with (highest layer: extracted, set by scripts or by
    /// hand; ADR 0030). Never written to a file.
    pub run_values: VarMap,
    /// Collection root, for resolving file uploads.
    pub base_dir: PathBuf,
    /// Allow upload paths that are absolute or resolve outside `base_dir`.
    pub allow_outside_files: bool,
    /// Files outside `base_dir` the user allowed one by one (canonical paths).
    pub allowed_outside_files: AllowedFiles,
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
    /// Policy hook called before every network send (see [`SendGuard`]).
    pub guard: Option<Arc<dyn SendGuard>>,
    /// Capture servers behind `pm.mail` / `pm.webhook` / `pm.sms`.
    pub capture: Option<Arc<dyn rigel_script::CaptureService>>,
    /// Resolves external secret references in secret variables (see [`crate::secret_refs`]).
    pub secret_resolver: Option<Arc<dyn crate::secret_refs::SecretResolver>>,
    /// Trust level of the collection (default [`Trust::Full`]).
    pub trust: Trust,
    /// Databases behind `pm.db`.
    pub db: Option<Arc<dyn rigel_script::DbService>>,
    /// Message sources behind `pm.messages`.
    pub messages: Option<Arc<dyn rigel_script::MessageService>>,
    /// Backend for `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
    pub integrations: Option<Arc<dyn rigel_script::IntegrationService>>,
    /// WebSocket / gRPC / ... backend for non-HTTP items (see [`crate::protocol`]).
    pub protocols: Option<Arc<dyn crate::protocol::ProtocolService>>,
    /// Checks the exchange against an API contract (OpenAPI).
    pub contract: Option<Arc<dyn crate::contract::ContractChecker>>,
    /// Seed for dynamic variables and template helpers (`{{$guid}}`, `random.*`).
    /// The same seed makes [`crate::prepared::preview_one`] show exactly the
    /// values a send with that seed transmits. `None`: fresh random values.
    pub seed: Option<u64>,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            environment: None,
            environment_overrides: VarMap::new(),
            run_values: VarMap::new(),
            base_dir: PathBuf::from("."),
            allow_outside_files: false,
            allowed_outside_files: AllowedFiles::default(),
            script_limits: Limits::default(),
            interactive: false,
            run_scripts: true,
            trust: Trust::Full,
            network: None,
            tokens: None,
            guard: None,
            capture: None,
            db: None,
            messages: None,
            integrations: None,
            protocols: None,
            secret_resolver: None,
            contract: None,
            seed: None,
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
    /// Response body; only its first page when `spool` is set.
    pub body: Bytes,
    /// The whole body in a file, when the send spooled it (see [`crate::spool`]).
    pub spool: Option<Arc<crate::spool::SpooledBody>>,
    /// Total time in milliseconds.
    pub time_ms: u64,
    /// Body size in bytes.
    pub size: u64,
    /// Per-phase timings.
    pub timings: Timing,
}

impl From<HttpResponse> for FullResponse {
    fn from(r: HttpResponse) -> Self {
        let size = r.size();
        Self {
            status: r.status,
            status_text: r.status_text,
            http_version: r.http_version,
            final_url: r.final_url,
            headers: r.headers,
            time_ms: r.timing.total_ms,
            size,
            body: r.body,
            spool: r.spool,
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
    /// Secret values seen at run time, for masking (see [`RunRuntime`]).
    pub runtime: RunRuntime,
}

/// A policy hook consulted before **every** network send of a request or
/// run: the main request, each redirect hop and every `pm.sendRequest`.
/// Returning an error aborts that send with the message.
///
/// The engine follows redirects itself, so the guard sees each hop; it also
/// drops credential headers when a hop changes origin.
pub trait SendGuard: Send + Sync + std::fmt::Debug {
    /// Allow (`Ok`) or refuse (`Err(reason)`) one send of `method` to `url`.
    fn check(&self, method: &str, url: &str) -> Result<(), String>;

    /// [`Self::check`] for an HTTP send whose headers and in-memory body are known (`None`
    /// when it has none or streams it from a file), so a guard can judge its content: a
    /// GraphQL query or SQL `SELECT` sent as POST is a read (ADR 0047). The default ignores
    /// the content and asks [`Self::check`].
    fn check_request(
        &self,
        method: &str,
        url: &str,
        _headers: &[Header],
        _body: Option<&[u8]>,
    ) -> Result<(), String> {
        self.check(method, url)
    }

    /// Allow or refuse a send that is not an HTTP request: `op` is `publish` (message or mail),
    /// `db-write`, or `item:<kind>` (`item:db`, `item:grpc`, ... for a non-HTTP item), and
    /// `target` its URL or connection name. Keeping these apart from [`Self::check`] means an
    /// HTTP request with a custom method such as `KAFKA` is never mistaken for an item kind.
    /// The default asks [`Self::check`] with the older upper-case name (`PUBLISH`,
    /// `DB-WRITE`, `DB`), so guards that only know `check` behave as before.
    ///
    /// `connect-insecure` asks only whether a connection to `target` may skip TLS certificate
    /// checks (`forbid_insecure_tls`); its host was judged by the op before it. A guard with
    /// no TLS rule allows it, and the default does, so it is never judged as a method.
    fn check_op(&self, op: &str, target: &str) -> Result<(), String> {
        if op == "connect-insecure" {
            return Ok(());
        }
        self.check(&legacy_op_name(op), target)
    }

    /// Allow or refuse an OAuth token request (token, refresh or device endpoint) to `url`.
    /// It is not a write to the API under test, so the default asks [`Self::check`] as a
    /// `GET`: host, address and TLS rules apply, method rules (`read_only`) do not.
    fn check_token(&self, url: &str) -> Result<(), String> {
        self.check("GET", url)
    }

    /// Resolve-time filter for `method` sends: it sees the addresses a host
    /// really resolves to (see [`crate::net::AddressFilter`]). Default: none.
    fn address_filter(&self, _method: &str) -> Option<Arc<dyn crate::net::AddressFilter>> {
        None
    }
}

/// The upper-case method name older guards saw for a [`SendGuard::check_op`] operation.
pub fn legacy_op_name(op: &str) -> String {
    op.strip_prefix("item:").unwrap_or(op).to_ascii_uppercase()
}

/// What a send or run learned at run time that callers may need to mask.
#[derive(Debug, Clone, Default)]
pub struct RunRuntime {
    /// Values of variables marked secret (including ones scripts set).
    pub secrets: Vec<String>,
    /// Every distinct header (name, value) put on the wire, redirect hops and
    /// `pm.sendRequest` included.
    pub wire_headers: Vec<Header>,
    /// Requests as sent (bodies omitted), capped at [`WIRE_CAP`] entries.
    pub wire: Vec<PreparedRequest>,
    /// Notices for the user: restricted mode (skipped scripts, ignored network
    /// overrides), template errors, secrets sent empty. Deduplicated.
    pub warnings: Vec<String>,
    /// A one-off send's request exactly as it went out last: the final
    /// redirect hop's method, URL and headers, with the body when that hop
    /// carried it. `None` in collection runs. An in-memory body above
    /// [`SENT_BODY_CAP`] is kept cut to that size (see `sent_body_size`).
    pub sent: Option<PreparedRequest>,
    /// Size of the sent in-memory body when `sent` keeps only its first
    /// [`SENT_BODY_CAP`] bytes.
    pub sent_body_size: Option<u64>,
}

/// In-memory request body bytes the Request tab keeps of a one-off send (file
/// bodies and multipart files are kept as paths, never read).
pub const SENT_BODY_CAP: usize = 1024 * 1024;

/// Most wire requests kept per run (headers are always kept, deduplicated).
pub const WIRE_CAP: usize = 10_000;

/// Shared collector behind [`RunRuntime`].
#[derive(Default)]
pub(crate) struct RuntimeLog {
    secrets: Mutex<BTreeSet<String>>,
    headers: Mutex<BTreeSet<(String, String)>>,
    wire: Mutex<Vec<PreparedRequest>>,
    warnings: Mutex<BTreeSet<String>>,
    /// Requests already checked by [`crate::diagnose`] (by address: the
    /// collection is shared and unchanged for the whole run).
    diagnosed: Mutex<std::collections::HashSet<usize>>,
    /// Keep the request as sent (one-off sends; runs skip the copy).
    keep_sent: bool,
    sent: Mutex<Option<(PreparedRequest, Option<u64>)>>,
}

impl RuntimeLog {
    /// True the first time `req` is seen in this run.
    pub(crate) fn first_check(&self, req: &rigel_model::Request) -> bool {
        let mut d = self.diagnosed.lock().unwrap_or_else(|e| e.into_inner());
        d.insert(std::ptr::from_ref(req) as usize)
    }

    /// Record a deduplicated restricted-mode warning.
    pub(crate) fn warn(&self, msg: &str) {
        let mut w = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        w.insert(msg.to_owned());
    }

    fn record_wire(&self, method: &str, url: &str, headers: &[Header]) {
        let mut h = self.headers.lock().unwrap_or_else(|e| e.into_inner());
        for x in headers {
            h.insert((x.key.clone(), x.value.clone()));
        }
        drop(h);
        let mut w = self.wire.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() < WIRE_CAP {
            w.push(PreparedRequest {
                method: method.to_owned(),
                url: url.to_owned(),
                headers: headers.to_vec(),
                body: PreparedBody::None,
            });
        }
    }

    /// `s` with every known secret value replaced by `***`.
    pub(crate) fn scrub(&self, s: &str) -> String {
        let secrets = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = s.to_owned();
        for v in secrets.iter().filter(|v| v.len() >= 3) {
            if let Some(m) = crate::run_store::replace_secret(&out, v) {
                out = m;
            }
        }
        out
    }

    /// Register a resolved secret value for masking.
    pub(crate) fn add_secret(&self, value: &str) {
        if !value.is_empty() {
            let mut out = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
            out.insert(value.to_owned());
        }
    }

    /// Remember the values of secret-flagged variables currently in scope.
    pub(crate) fn note_secrets(&self, keys: &BTreeSet<String>, vars: &VariableScopes) {
        if keys.is_empty() {
            return;
        }
        let mut out = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        for scope in [&vars.environment, &vars.data, &vars.local] {
            for k in keys {
                if let Some(v) = scope.get(k)
                    && !v.is_empty()
                {
                    out.insert(v.clone());
                }
            }
        }
    }

    /// Secret values noted so far (for masking stored responses mid-run).
    pub(crate) fn secret_values(&self) -> Vec<String> {
        let secrets = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        secrets.iter().cloned().collect()
    }

    /// Wire requests recorded so far (mark before a send, see [`Self::note_sent`]).
    pub(crate) fn wire_len(&self) -> usize {
        self.wire.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Remember `prepared` as sent, updated by the last wire hop recorded
    /// since `mark` (a redirect may change method, URL and headers; a hop
    /// that switched method dropped the body).
    pub(crate) fn note_sent(&self, prepared: &PreparedRequest, mark: usize) {
        if !self.keep_sent {
            return;
        }
        // Cheap: bodies are reference-counted `Bytes` or file paths.
        let mut sent = prepared.clone();
        let mut cut = None;
        if let PreparedBody::Bytes(b) = &sent.body
            && b.len() > SENT_BODY_CAP
        {
            // A copy of the first page, so the large buffer is released after the send.
            cut = Some(b.len() as u64);
            sent.body = PreparedBody::Bytes(Bytes::copy_from_slice(&b[..SENT_BODY_CAP]));
        }
        {
            let wire = self.wire.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = wire.get(mark..).and_then(<[PreparedRequest]>::last) {
                if last.method != prepared.method {
                    sent.body = PreparedBody::None;
                    cut = None;
                }
                sent.method = last.method.clone();
                sent.url = last.url.clone();
                sent.headers = last.headers.clone();
            }
        }
        *self.sent.lock().unwrap_or_else(|e| e.into_inner()) = Some((sent, cut));
    }

    pub(crate) fn finish(&self) -> RunRuntime {
        let (sent, sent_body_size) = self
            .sent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map_or((None, None), |(s, n)| (Some(s), n));
        RunRuntime {
            sent,
            sent_body_size,
            secrets: self
                .secrets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect(),
            wire_headers: self
                .headers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(k, v)| Header {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            wire: std::mem::take(&mut *self.wire.lock().unwrap_or_else(|e| e.into_inner())),
            warnings: self
                .warnings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect(),
        }
    }
}

/// Describe the first file read a body would make, if any.
pub fn restricted_file_use(body: &rigel_model::Body) -> Option<&'static str> {
    match body {
        rigel_model::Body::Binary { .. } => Some("binary file body"),
        rigel_model::Body::Multipart { parts }
            if parts
                .iter()
                .any(|p| p.enabled && p.all_files().next().is_some()) =>
        {
            Some("file body part")
        }
        _ => None,
    }
}

/// Keys of variables marked secret in the environment.
pub(crate) fn secret_keys(env: Option<&Environment>) -> BTreeSet<String> {
    env.iter()
        .flat_map(|e| &e.variables)
        .filter(|v| v.secret)
        .map(|v| v.key.clone())
        .collect()
}

/// Send `req`, recording every hop (headers as sent) on the wire log. With a
/// guard, it is consulted before the request and each redirect hop. Every
/// send of the engine goes through here, so this is also where the exchange
/// is handed to the network log (see [`crate::netlog`]).
pub(crate) async fn guarded_send(
    http: &HttpClient,
    req: &PreparedRequest,
    settings: &RequestSettings,
    guard: Option<&Arc<dyn SendGuard>>,
    log: &RuntimeLog,
    role: crate::netlog::Role,
) -> Result<HttpResponse, HttpError> {
    let filter = guard.and_then(|g| g.address_filter(&req.method));
    let recording = crate::netlog::Recording::start(http, req, role);
    let hops: Mutex<Vec<String>> = Mutex::new(Vec::new());
    // The in-memory body goes out again on a hop that keeps the method (307/308).
    let body = match &req.body {
        crate::http::PreparedBody::Bytes(b) => Some(&b[..]),
        _ => None,
    };
    let hook = |method: &str, url: &str, headers: &[Header]| {
        if let Some(g) = guard {
            let body = body.filter(|_| method.eq_ignore_ascii_case(&req.method));
            g.check_request(method, url, headers, body)?;
        }
        log.record_wire(method, url, headers);
        if recording.is_some() {
            hops.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(url.to_owned());
        }
        Ok(())
    };
    let send = http.send_filtered(req, settings, &hook, filter);
    // A script's `pm.sendRequest` gets its body in memory and is not the
    // send's progress.
    let res = if role == crate::netlog::Role::Script {
        crate::spool::plain(send).await
    } else {
        send.await
    };
    if let Some(r) = recording {
        let hops = hops.into_inner().unwrap_or_else(|e| e.into_inner());
        r.finish(&res, hops, log.secret_values());
    }
    res
}

/// What happens after a request, per `pm.execution.setNextRequest`.
pub(crate) enum Flow {
    Next,
    Goto(String),
    Stop,
}

/// Which part of a non-HTTP item's pipeline [`send_item_stage`] runs. Live
/// protocol tabs own the connection, so they run the scripts around it.
#[derive(Debug, Clone, Default)]
pub enum ItemStage {
    /// The whole pipeline: pre-request scripts, the call, test scripts.
    #[default]
    Full,
    /// Only the collection/folder/item pre-request scripts.
    Pre,
    /// Only the test scripts, against a body the caller already received
    /// (`{ "messages": [...] }`, `{ "rows": [...] }`, ...).
    Post {
        /// Response body as the item kind would produce it.
        body: serde_json::Value,
        /// One-line summary (the response status text).
        summary: String,
    },
}

/// Per-request knobs shared by the runner and `send_one`.
pub(crate) struct ExecParams<'a> {
    pub stage: ItemStage,
    pub script_limits: Limits,
    pub base_dir: &'a std::path::Path,
    pub allow_outside_files: bool,
    pub allowed_outside_files: &'a AllowedFiles,
    pub interactive: bool,
    pub run_scripts: bool,
    pub trust: Trust,
    pub environment_name: Option<String>,
    pub iteration: u32,
    pub iteration_count: u32,
    pub guard: Option<Arc<dyn SendGuard>>,
    /// Capture servers behind `pm.mail` / `pm.webhook` / `pm.sms`.
    pub capture: Option<Arc<dyn rigel_script::CaptureService>>,
    /// Databases behind `pm.db`.
    pub db: Option<Arc<dyn rigel_script::DbService>>,
    /// Message sources behind `pm.messages`.
    pub messages: Option<Arc<dyn rigel_script::MessageService>>,
    /// Backend for `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
    pub integrations: Option<Arc<dyn rigel_script::IntegrationService>>,
    /// Backend for non-HTTP items.
    pub protocols: Option<Arc<dyn crate::protocol::ProtocolService>>,
    /// Resolver behind `pm.vault.get`.
    pub secret_resolver: Option<Arc<dyn crate::secret_refs::SecretResolver>>,
    /// Steps (db, message, mail, probe calls) the scripts of this request performed.
    pub steps: Arc<crate::steps::StepSink>,
    pub log: Arc<RuntimeLog>,
    pub secret_keys: Arc<BTreeSet<String>>,
    /// Run id, seed, fixtures and cancellation seen by scripts.
    pub run: RunScope,
    /// Contract checker run on every response.
    pub contract: Option<Arc<dyn crate::contract::ContractChecker>>,
    /// Network settings for requests that set none of their own: the caller's
    /// explicit settings, else a trusted collection's `[network]`. Passed per send,
    /// never stored on the shared client, so one collection's proxy or TLS choice
    /// cannot leak into another collection's sends.
    pub default_network: Option<NetworkSettings>,
    /// Alters the response view test scripts get (`rigel prove`).
    pub response_fault: Option<Arc<dyn crate::runner::ResponseFault>>,
}

/// The network defaults of a send or run: explicit options win, then a trusted
/// collection's `[network]` block. `None` leaves the client's own (app) settings.
pub(crate) fn default_network(
    explicit: Option<&NetworkSettings>,
    collection: &Collection,
    trust: Trust,
) -> Option<NetworkSettings> {
    explicit
        .or((trust == Trust::Full)
            .then_some(collection.meta.network.as_ref())
            .flatten())
        .cloned()
}

/// Run-level state handed to scripts: id, seed, fixtures, cancellation.
#[derive(Clone, Default)]
pub(crate) struct RunScope {
    pub run_id: String,
    pub seed: Option<u64>,
    pub fixtures: Option<Arc<crate::fixtures::Fixtures>>,
    pub cancel: Option<Arc<AtomicBool>>,
    /// Counts script executions so each gets its own faker stream.
    pub stream: Arc<AtomicU64>,
    /// Inject `traceparent` and `x-rigel-run-id` into every request.
    pub correlate: bool,
}

/// Output of the shared pipeline.
pub(crate) struct Exec {
    pub result: RequestResult,
    pub flow: Flow,
    pub response: Option<HttpResponse>,
}

/// Build the variable scopes a run or send starts from: the environment's enabled values
/// (with `environment_overrides` on top) and the starting run values.
pub(crate) fn initial_scopes(
    environment: Option<&Environment>,
    environment_overrides: &VarMap,
    run_values: &VarMap,
) -> VariableScopes {
    let mut vars = VariableScopes {
        environment: environment
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        data: VarMap::new(),
        local: run_values.clone(),
    };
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
    send_item_stage(
        http,
        engines,
        collection,
        path,
        request,
        opts,
        ItemStage::Full,
    )
    .await
}

/// Like [`send_one`] but runs only one stage of the item (see [`ItemStage`]).
pub async fn send_item_stage(
    http: &HttpClient,
    engines: &Arc<Engines>,
    collection: &Collection,
    path: &str,
    request: &Request,
    opts: &SendOptions,
    stage: ItemStage,
) -> anyhow::Result<SendOutcome> {
    let tokens = opts.tokens.clone().unwrap_or_default();
    let (ancestors, mut vars, params) = single_setup(http, collection, path, opts, stage).await?;
    let exec = with_seed(
        opts.seed,
        execute_request(
            http, engines, &tokens, &ancestors, path, request, &mut vars, &params,
        ),
    )
    .await;
    Ok(SendOutcome {
        visualizer: exec.result.visualizer.clone(),
        response: exec.response.map(FullResponse::from),
        result: exec.result,
        variables: vars,
        runtime: params.log.finish(),
    })
}

/// Run `fut` with dynamic variables and template helpers drawing from `seed`
/// (unseeded when `None`). Sends and previews with the same seed produce the
/// same values.
pub(crate) async fn with_seed<F: std::future::Future>(seed: Option<u64>, fut: F) -> F::Output {
    match seed {
        Some(seed) => {
            let ctx = crate::template::RunContext {
                template: crate::template::TemplateCtx::with_seed(Some(seed)),
                run_id: format!("{:08x}", (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32)),
            };
            crate::template::scope_run(ctx, fut).await
        }
        None => fut.await,
    }
}

/// Everything a one-off send (or preview) of `path` needs before the
/// pipeline runs: folder chain, starting variables (secret references
/// resolved) and the per-request parameters.
pub(crate) async fn single_setup<'a>(
    http: &HttpClient,
    collection: &'a Collection,
    path: &str,
    opts: &'a SendOptions,
    stage: ItemStage,
) -> anyhow::Result<(Vec<&'a Folder>, VariableScopes, ExecParams<'a>)> {
    http.set_base_dir(opts.base_dir.clone());
    let ancestors = ancestors_of(collection, path);
    let mut vars = initial_scopes(
        opts.environment.as_ref(),
        &opts.environment_overrides,
        &opts.run_values,
    );
    let log = Arc::new(RuntimeLog {
        keep_sent: true,
        ..RuntimeLog::default()
    });
    http.set_host_aliases(aliases_for(opts.environment.as_ref(), opts.trust, &log));
    if let Some(resolver) = &opts.secret_resolver {
        let keys = secret_keys(opts.environment.as_ref());
        crate::secret_refs::resolve_in_scopes(
            &mut vars,
            &keys,
            resolver.as_ref(),
            &log,
            opts.trust,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    }
    let params = ExecParams {
        stage,
        script_limits: opts.script_limits,
        base_dir: &opts.base_dir,
        allow_outside_files: opts.allow_outside_files,
        allowed_outside_files: &opts.allowed_outside_files,
        interactive: opts.interactive,
        run_scripts: opts.run_scripts && opts.trust == Trust::Full,
        trust: opts.trust,
        environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
        iteration: 0,
        iteration_count: 1,
        guard: opts.guard.clone(),
        capture: opts.capture.clone(),
        db: opts.db.clone(),
        messages: opts.messages.clone(),
        integrations: opts.integrations.clone(),
        protocols: opts.protocols.clone(),
        secret_resolver: opts.secret_resolver.clone(),
        steps: Arc::default(),
        log,
        secret_keys: Arc::new(secret_keys(opts.environment.as_ref())),
        run: RunScope {
            seed: opts.seed,
            ..RunScope::default()
        },
        contract: opts.contract.clone(),
        default_network: default_network(opts.network.as_ref(), collection, opts.trust),
        response_fault: None,
    };
    Ok((ancestors, vars, params))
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
    let mut exec =
        execute_request_inner(http, engines, tokens, ancestors, path, req, vars, p).await;
    exec.result.steps = p.steps.take();
    exec
}

#[allow(clippy::too_many_arguments)]
async fn execute_request_inner(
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
        run_id: p.run.run_id.clone(),
        seed: p.run.seed,
        stream: 0,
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
        time_us: 0,
        size: 0,
        tests: vec![],
        console: vec![],
        error: None,
        skipped: false,
        visualizer: None,
        published: Default::default(),
        attempts: 1,
        flaky: false,
        quarantined: false,
        steps: vec![],
        failure: None,
    };
    // A manual step is done by a person (ADR 0041): never sent, reported as skipped.
    if req.kind == rigel_model::RequestKind::Manual {
        result.skipped = true;
        result.status_text = "manual — not run".into();
        result.console.push(rigel_script::ConsoleLine {
            level: "info".into(),
            message: "manual — not run".into(),
            source: None,
        });
        return Exec {
            result,
            flow: Flow::Next,
            response: None,
        };
    }
    p.log.note_secrets(&p.secret_keys, vars);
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

    // ---- restricted mode: no network overrides, no file reads, no scripts
    let restricted_settings;
    let settings: &RequestSettings = if p.trust == Trust::Restricted {
        let s = &req.settings;
        if s.network.is_some() || !s.verify_tls {
            p.log.warn(
                "request-level proxy/TLS overrides ignored: workspace not trusted \
                 (only app/CLI network settings apply)",
            );
        }
        restricted_settings = RequestSettings {
            network: None,
            verify_tls: true,
            ..s.clone()
        };
        if let Some(what) = restricted_file_use(&req.body) {
            return fail(
                result,
                next,
                format!("{what} refused: workspace not trusted (run `rigel trust <dir>`)"),
            );
        }
        let has_scripts = ancestors
            .iter()
            .any(|f| f.scripts.pre_request.is_some() || f.scripts.tests.is_some())
            || req.scripts.pre_request.is_some()
            || req.scripts.tests.is_some();
        if has_scripts {
            p.log.warn(SCRIPTS_SKIPPED);
        }
        &restricted_settings
    } else {
        &req.settings
    };
    // A request without its own network settings uses the run's defaults.
    let with_default;
    let settings: &RequestSettings = match (&settings.network, &p.default_network) {
        (None, Some(n)) => {
            with_default = RequestSettings {
                network: Some(n.clone()),
                ..settings.clone()
            };
            &with_default
        }
        _ => settings,
    };

    // ---- pre-request scripts: collection -> folders -> request
    let mut view = script_view(req);
    if p.run_scripts && !matches!(p.stage, ItemStage::Post { .. }) {
        let pre = run_pre_request(
            http,
            engines,
            ancestors,
            req,
            view,
            vars,
            p,
            settings,
            &info,
            &mut result,
        )
        .await;
        view = pre.view;
        skip |= pre.skip;
        if pre.next.is_some() {
            next = pre.next;
        }
    }
    result.method = view.method.clone();
    result.url = view.url.clone();

    if result.error.is_some() || skip || matches!(p.stage, ItemStage::Pre) {
        result.skipped = skip && result.error.is_none();
        return Exec {
            result,
            flow: flow_of(next),
            response: None,
        };
    }

    // ---- send
    let wire_mark = p.log.wire_len();
    let (prepared, response) = 'send: {
        if !req.kind.is_http_like() {
            if p.trust == Trust::Restricted {
                return fail(
                    result,
                    next,
                    format!(
                        "{} item refused: workspace not trusted (run `rigel trust <dir>`)",
                        req.kind.as_str()
                    ),
                );
            }
            let mut with_auth = req.clone();
            with_auth.auth = Collection::effective_auth(ancestors, req).clone();
            let resolved = match crate::protocol::resolve(&with_auth, vars) {
                Ok(r) => r,
                Err(e) => return fail(result, next, e),
            };
            if let (Some(g), Some(url)) = (&p.guard, resolved.network_url()) {
                let checked = g
                    .check_op(&format!("item:{}", req.kind.as_str()), &url)
                    // Certificate checks off: `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
                    .and_then(|()| {
                        if resolved.skips_tls_verification() {
                            g.check_op("connect-insecure", &url)
                        } else {
                            Ok(())
                        }
                    });
                if let Err(e) = checked {
                    return fail(result, next, e);
                }
            }
            let sv = crate::protocol::Services {
                db: p.db.clone(),
                messages: p.messages.clone(),
                protocols: p.protocols.clone(),
                steps: p.steps.clone(),
                log: p.log.clone(),
                base_dir: p.base_dir.to_path_buf(),
            };
            result.method = req.kind.as_str().to_uppercase();
            result.url = p.log.scrub(&resolved.target());
            let started = std::time::Instant::now();
            let ran = if let ItemStage::Post { body, summary } = &p.stage {
                Ok(crate::protocol::Finished {
                    body: body.clone(),
                    summary: summary.clone(),
                    target: result.url.clone(),
                })
            } else {
                crate::protocol::run(&resolved, &sv).await
            };
            let fin = match ran {
                Ok(f) => f,
                Err(e) => {
                    result.time_ms = started.elapsed().as_millis() as u64;
                    return fail(result, next, p.log.scrub(&e));
                }
            };
            let total_ms = started.elapsed().as_millis() as u64;
            let body = serde_json::to_vec(&fin.body).unwrap_or_default();
            let timing = crate::http::Timing {
                total_ms,
                headers_ms: total_ms,
                ..Default::default()
            };
            let resp = HttpResponse {
                status: 200,
                status_text: fin.summary,
                http_version: String::new(),
                final_url: fin.target.clone(),
                headers: vec![Header {
                    key: "content-type".into(),
                    value: "application/json".into(),
                }],
                body: Bytes::from(body),
                spool: None,
                request: None,
                timing,
            };
            let prep = PreparedRequest {
                method: result.method.clone(),
                url: result.url.clone(),
                headers: vec![],
                body: PreparedBody::None,
            };
            break 'send (prep, resp);
        }
        let effective_auth = Collection::effective_auth(ancestors, req);
        // Once per request per run: load tests send the same request thousands of times.
        if p.log.first_check(req) {
            crate::diagnose::check_request(
                req,
                &view,
                effective_auth,
                vars,
                &p.secret_keys,
                &p.log,
            );
        }
        let token_scope = auth::token_scope(p.base_dir);
        let auth_ctx = AuthContext {
            http,
            tokens,
            interactive: p.interactive,
            scope: &token_scope,
            guard: p.guard.as_ref(),
        };
        let correlate = p.run.correlate.then_some(p.run.run_id.as_str());
        let built = match crate::prepared::build_http(
            req,
            &view,
            effective_auth,
            vars,
            p.base_dir,
            p.allow_outside_files,
            p.allowed_outside_files,
            &auth_ctx,
            correlate,
            crate::prepared::BuildMode::Send,
        )
        .await
        {
            Ok(b) => b,
            Err(e) => return fail(result, next, e),
        };
        let mut prepared = built.prepared;
        let resolved_auth = built.resolved_auth;
        // Evidence of who read the system: the identity of a key-signed token (ADR 0044).
        if let rigel_model::Auth::OAuth2(c) = &resolved_auth
            && let Some(id) = auth::oauth2::token_identity(c, &auth_ctx)
        {
            p.steps.record(
                auth::oauth2::oauth2_assertion::STEP_KIND,
                auth::oauth2::oauth2_assertion::STEP_NAME,
                id.client_id.clone(),
                std::time::Instant::now(),
                Ok(id.outcome()),
            );
        }
        result.method = prepared.method.clone();
        // Report the URL as it was before credentials were added to the query.
        result.url = built.display_url;

        let mut response = match guarded_send(
            http,
            &prepared,
            settings,
            p.guard.as_ref(),
            &p.log,
            crate::netlog::Role::Main,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return fail(result, next, e.to_string()),
        };
        if response.status == 401 {
            match auth::challenge(&resolved_auth, &prepared, &response, &auth_ctx).await {
                Ok(Some(retry)) => {
                    match guarded_send(
                        http,
                        &retry,
                        settings,
                        p.guard.as_ref(),
                        &p.log,
                        crate::netlog::Role::Retry,
                    )
                    .await
                    {
                        Ok(r) => {
                            response = r;
                            prepared = retry;
                        }
                        Err(e) => return fail(result, next, e.to_string()),
                    }
                }
                Ok(None) => {}
                Err(e) => return fail(result, next, e.to_string()),
            }
        }
        (prepared, response)
    };
    p.log.note_sent(&prepared, wire_mark);
    result.status = Some(response.status);
    result.status_text = response.status_text.clone();
    result.time_ms = response.timing.total_ms;
    result.time_us = response.timing.total_us;
    result.size = response.size();

    // ---- test scripts to run: collection -> folders -> request
    let tests = if p.run_scripts {
        script_chain(ancestors, req, |s| s.tests.as_ref())
    } else {
        vec![]
    };
    // The whole body for extraction, the contract check and test scripts: a
    // spooled body is read back from its file only when one of them runs,
    // and dropped when they are done.
    let body: Bytes = match &response.spool {
        Some(_) if req.extract.is_empty() && p.contract.is_none() && tests.is_empty() => {
            response.body.clone()
        }
        Some(_) => match response.full_body(crate::spool::SCRIPT_BODY_LIMIT).await {
            Ok(b) => b,
            Err(why) => {
                result.console.push(rigel_script::ConsoleLine {
                    level: "error".into(),
                    message: why,
                    source: None,
                });
                Bytes::new()
            }
        },
        None => response.body.clone(),
    };

    // ---- declarative extraction (`[[extract]]`): runs before the tests so
    // their assertions and later requests already see the variables.
    if !req.extract.is_empty() {
        for e in crate::extract::apply(
            &req.extract,
            response.status,
            &response.headers,
            &body,
            vars,
        ) {
            match e.outcome {
                Ok(_) => {}
                Err(why) => result.console.push(rigel_script::ConsoleLine {
                    level: "warn".into(),
                    message: format!("extract {}: {why}", e.name),
                    source: None,
                }),
            }
        }
        p.log.note_secrets(&p.secret_keys, vars);
    }

    // ---- contract check (OpenAPI): one more test per exchange
    if let Some(checker) = &p.contract {
        let req_body = match &prepared.body {
            PreparedBody::Bytes(b) => Some(&b[..]),
            _ => None,
        };
        let ex = crate::contract::Exchange {
            method: &prepared.method,
            url: &prepared.url,
            request_headers: &prepared.headers,
            request_body: req_body,
            status: response.status,
            response_headers: &response.headers,
            response_body: &body,
        };
        if let Some(report) = checker.check(&ex) {
            result.tests.push(report.to_test());
        }
    }

    // ---- test scripts
    if !tests.is_empty() {
        let mut response_view = ScriptResponse {
            code: response.status,
            status: response.status_text.clone(),
            headers: response.headers.clone(),
            body: String::from_utf8_lossy(&body).into_owned(),
            response_time_ms: response.timing.total_ms,
            size: response.size(),
            timings: response.timing.to_json(),
        };
        if let Some(fault) = &p.response_fault {
            fault.alter(&result.path, &mut response_view);
        }
        // Built once; only `variables` changes between scripts.
        let mut input = Arc::new(ScriptInput {
            phase: Phase::Test,
            variables: vars.clone(),
            request: request_view(&prepared),
            response: Some(response_view),
            info: info.clone(),
        });
        for (owner, script) in tests {
            // The previous script's Arc clone is gone, so this never copies.
            let i = Arc::make_mut(&mut input);
            i.variables = vars.clone();
            i.info = p.run.info_for(&info);
            match run_script(http, engines, script, input.clone(), p, settings).await {
                Ok(out) => {
                    *vars = out.variables;
                    p.log.note_secrets(&p.secret_keys, vars);
                    tag_console(&mut result.console, out.console, &owner, "tests");
                    result.tests.extend(out.tests);
                    if out.next_request.is_some() {
                        next = out.next_request;
                    }
                    if out.visualizer.is_some() {
                        result.visualizer = out.visualizer;
                    }
                    let published =
                        rigel_script::publish::merge(&mut result.published, out.published);
                    if let Some(e) = out.error.or(published.err()) {
                        result.error = Some(script_error("test", &owner, e));
                        break;
                    }
                }
                Err(e) => {
                    result.error = Some(script_error("test", &owner, e));
                    break;
                }
            }
        }
    }

    let mut response = response;
    response.request = Some(Arc::new(prepared));
    Exec {
        result,
        flow: flow_of(next),
        response: Some(response),
    }
}

/// What the pre-request scripts left behind.
pub(crate) struct PreOutcome {
    /// The (possibly script-modified) request view.
    pub view: ScriptRequest,
    /// A script asked to skip the request.
    pub skip: bool,
    /// `setNextRequest` target, if a script set one.
    pub next: Option<NextRequest>,
}

/// Run the collection, folder and request pre-request scripts in order,
/// updating `vars` and collecting console, tests and errors into `result`.
/// Shared by sends and "Run script and preview".
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_pre_request(
    http: &HttpClient,
    engines: &Arc<Engines>,
    ancestors: &[&Folder],
    req: &Request,
    mut view: ScriptRequest,
    vars: &mut VariableScopes,
    p: &ExecParams<'_>,
    settings: &RequestSettings,
    info: &ScriptInfo,
    result: &mut RequestResult,
) -> PreOutcome {
    let mut skip = false;
    let mut next = None;
    let pre = script_chain(ancestors, req, |s| s.pre_request.as_ref());
    for (owner, script) in pre {
        let input = Arc::new(ScriptInput {
            phase: Phase::PreRequest,
            variables: vars.clone(),
            request: view.clone(),
            response: None,
            info: p.run.info_for(info),
        });
        match run_script(http, engines, script, input, p, settings).await {
            Ok(out) => {
                *vars = out.variables;
                p.log.note_secrets(&p.secret_keys, vars);
                view = out.request;
                tag_console(&mut result.console, out.console, &owner, "pre-request");
                result.tests.extend(out.tests);
                skip |= out.skip_request;
                if out.next_request.is_some() {
                    next = out.next_request;
                }
                if out.visualizer.is_some() {
                    result.visualizer = out.visualizer;
                }
                let published = rigel_script::publish::merge(&mut result.published, out.published);
                if let Some(e) = out.error.or(published.err()) {
                    result.error = Some(script_error("pre-request", &owner, e));
                    break;
                }
            }
            Err(e) => {
                result.error = Some(script_error("pre-request", &owner, e));
                break;
            }
        }
    }
    PreOutcome { view, skip, next }
}

/// The scripts `pick` selects from the collection, each folder and the
/// request, in run order, with their owner: `collection`, `folder "Name"`
/// or `request`.
fn script_chain<'a>(
    ancestors: &[&'a Folder],
    req: &'a Request,
    pick: impl Fn(&'a Scripts) -> Option<&'a Script>,
) -> Vec<(String, &'a Script)> {
    let mut out = Vec::new();
    for (i, f) in ancestors.iter().enumerate() {
        if let Some(s) = pick(&f.scripts) {
            let owner = if i == 0 {
                "collection".to_owned()
            } else {
                format!("folder {:?}", f.name)
            };
            out.push((owner, s));
        }
    }
    if let Some(s) = pick(&req.scripts) {
        out.push(("request".to_owned(), s));
    }
    out
}

/// Append a script's console lines, each marked with the script that printed it.
fn tag_console(
    into: &mut Vec<rigel_script::ConsoleLine>,
    lines: Vec<rigel_script::ConsoleLine>,
    owner: &str,
    phase: &str,
) {
    if lines.is_empty() {
        return;
    }
    let source = format!("{owner} {phase}");
    into.extend(lines.into_iter().map(|mut l| {
        l.source = Some(source.clone());
        l
    }));
}

/// The request's error for a failed script; a collection or folder script
/// is named so the error points at the right file.
fn script_error(phase: &str, owner: &str, e: impl std::fmt::Display) -> String {
    if owner == "request" {
        format!("{phase} script: {e}")
    } else {
        format!("{phase} script ({owner}): {e}")
    }
}

/// Add `traceparent` (W3C Trace Context) and `x-rigel-run-id` unless the request sets them.
pub(crate) fn inject_correlation(req: &mut PreparedRequest, run_id: &str) {
    let has =
        |req: &PreparedRequest, k: &str| req.headers.iter().any(|h| h.key.eq_ignore_ascii_case(k));
    if !has(req, "traceparent") {
        let trace = uuid::Uuid::new_v4().simple().to_string();
        let span = &uuid::Uuid::new_v4().simple().to_string()[..16];
        req.headers.push(Header {
            key: "traceparent".into(),
            value: format!("00-{trace}-{span}-01"),
        });
    }
    if !run_id.is_empty() && !has(req, "x-rigel-run-id") {
        req.headers.push(Header {
            key: "x-rigel-run-id".into(),
            value: run_id.to_owned(),
        });
    }
}

impl RunScope {
    /// `info` with a fresh faker stream for the next script.
    pub(crate) fn info_for(&self, info: &ScriptInfo) -> ScriptInfo {
        ScriptInfo {
            stream: self.stream.fetch_add(1, Ordering::Relaxed),
            ..info.clone()
        }
    }
}

pub(crate) async fn run_script(
    http: &HttpClient,
    engines: &Arc<Engines>,
    script: &Script,
    input: Arc<ScriptInput>,
    p: &ExecParams<'_>,
    settings: &RequestSettings,
) -> Result<ScriptOutput, ScriptError> {
    let limits = p.script_limits;
    let engines = engines.clone();
    let code = script.code.clone();
    let lang = script.lang;
    // `pm.sendRequest` and `pm.cookies` go through the same client (jar,
    // TLS, proxy) as the request itself.
    let host: Arc<dyn ScriptHost> = Arc::new(RunnerHost {
        http: http.clone(),
        settings: settings.clone(),
        handle: tokio::runtime::Handle::current(),
        guard: p.guard.clone(),
        capture: p.capture.clone(),
        db: p.db.clone(),
        messages: p.messages.clone(),
        integrations: p.integrations.clone(),
        secret_resolver: p.secret_resolver.clone(),
        lib_dir: Some(p.base_dir.join("scripts")),
        steps: p.steps.clone(),
        trusted: p.trust == Trust::Full,
        log: p.log.clone(),
        fixtures: p.run.fixtures.clone(),
        cancel: p.run.cancel.clone(),
        rigel: None,
        netlog: crate::netlog::current(),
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
pub(crate) struct RunnerHost {
    pub(crate) http: HttpClient,
    pub(crate) settings: RequestSettings,
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) guard: Option<Arc<dyn SendGuard>>,
    pub(crate) capture: Option<Arc<dyn rigel_script::CaptureService>>,
    pub(crate) db: Option<Arc<dyn rigel_script::DbService>>,
    pub(crate) messages: Option<Arc<dyn rigel_script::MessageService>>,
    pub(crate) integrations: Option<Arc<dyn rigel_script::IntegrationService>>,
    /// Resolver behind `pm.vault.get`.
    pub(crate) secret_resolver: Option<Arc<dyn crate::secret_refs::SecretResolver>>,
    /// Root of the collection's script library (`<collection>/scripts`).
    pub(crate) lib_dir: Option<PathBuf>,
    pub(crate) steps: Arc<crate::steps::StepSink>,
    /// False for a restricted (untrusted) collection: db and messages are refused.
    pub(crate) trusted: bool,
    pub(crate) log: Arc<RuntimeLog>,
    pub(crate) fixtures: Option<Arc<crate::fixtures::Fixtures>>,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    /// Handler of the code-first test API (`rigel test` only).
    pub(crate) rigel: Option<RigelCall>,
    /// Network-log scope of the request that runs the script (scripts run on
    /// a blocking thread, outside the task-local scope).
    pub(crate) netlog: Option<crate::netlog::NetScope>,
}

/// Handler behind `rigel.send` / `rigel.request`.
pub(crate) type RigelCall =
    Arc<dyn Fn(serde_json::Value, Duration) -> Result<serde_json::Value, String> + Send + Sync>;

impl RunnerHost {
    fn parse(url: &str) -> Result<reqwest::Url, String> {
        reqwest::Url::parse(url).map_err(|e| format!("invalid URL {url:?}: {e}"))
    }
}

/// Largest response body `pm.sendRequest` accepts. The body is copied into the script
/// heap, so it is held to a fraction of the client-wide limit.
const SCRIPT_RESPONSE_CAP: u64 = 8 * 1024 * 1024;

impl ScriptHost for RunnerHost {
    fn interpolate(&self, text: &str, vars: &VariableScopes) -> Option<String> {
        Some(crate::vars::interpolate(text, vars))
    }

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
            .block_on(crate::netlog::rescope(
                self.netlog.clone(),
                crate::http::BODY_CAP.scope(
                    SCRIPT_RESPONSE_CAP,
                    guarded_send(
                        &self.http,
                        &prepared,
                        &settings,
                        self.guard.as_ref(),
                        &self.log,
                        crate::netlog::Role::Script,
                    ),
                ),
            ))
            .map_err(|e| e.to_string())?;
        Ok(ScriptResponse {
            code: res.status,
            status: res.status_text,
            headers: res.headers,
            body: String::from_utf8_lossy(&res.body).into_owned(),
            response_time_ms: res.timing.total_ms,
            size: res.body.len() as u64,
            timings: res.timing.to_json(),
        })
    }

    fn probe(
        &self,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let op = text_of(&arg, "op");
        let target = match op.as_str() {
            "dns" => format!("{} {}", text_of(&arg, "name"), text_of(&arg, "type")),
            _ => format!(
                "{}:{}",
                text_of(&arg, "host"),
                arg.get("port").and_then(|p| p.as_u64()).unwrap_or(0)
            ),
        };
        self.steps.time(
            &op.clone(),
            "probe",
            target,
            &|s| self.log.scrub(s),
            || {
                self.handle
                    .block_on(crate::checks::probe(arg, self.guard.as_ref(), timeout))
            },
            |_| "ok".into(),
        )
    }

    fn rigel(
        &self,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        match &self.rigel {
            Some(f) => f(arg, timeout),
            None => Err("rigel.send is only available in `rigel test` files".into()),
        }
    }

    fn capture(
        &self,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let channel = text_of(&arg, "channel");
        let op = text_of(&arg, "op");
        let target = arg
            .get("filter")
            .filter(|f| !f.is_null())
            .map_or_else(String::new, |f| f.to_string());
        self.steps.time(
            &channel,
            &op,
            target,
            &|s| self.log.scrub(s),
            || match &self.capture {
                Some(c) => c.call(arg, timeout),
                None => Err("capture servers are not enabled (use `rigel run --capture`)".into()),
            },
            |v| match v {
                serde_json::Value::Array(a) => format!("{} item(s)", a.len()),
                serde_json::Value::Null => "ok".into(),
                _ => "received".into(),
            },
        )
    }

    fn db(&self, arg: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String> {
        let op = text_of(&arg, "op");
        let name = match op.as_str() {
            "nosql" => text_of(&arg, "nosql_op"),
            _ => op.clone(),
        };
        let mut target = text_of(&arg, "conn");
        for k in ["sql", "target"] {
            let t = text_of(&arg, k);
            if !t.is_empty() {
                // Statement text, never parameter values.
                target = format!("{target}: {t}");
            }
        }
        self.steps.time(
            "db",
            &name,
            target,
            &|s| self.log.scrub(s),
            || {
                if !self.trusted {
                    return Err("pm.db is refused: the collection is not trusted".into());
                }
                match &self.db {
                    Some(d) => d.call(arg, timeout),
                    None => {
                        Err("pm.db is not available: no databases are enabled for this run".into())
                    }
                }
            },
            |v| match v {
                serde_json::Value::Array(a) => format!("{} row(s)", a.len()),
                serde_json::Value::Object(_) => "1 row".into(),
                serde_json::Value::Number(n) => format!("{n} row(s) affected"),
                _ => "ok".into(),
            },
        )
    }

    fn integration(
        &self,
        kind: &str,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let op = text_of(&arg, "op");
        let mut target = text_of(&arg, "conn");
        for k in ["bucket", "key", "url", "selector"] {
            let t = text_of(&arg, k);
            if !t.is_empty() {
                target = if target.is_empty() {
                    t
                } else {
                    format!("{target}: {t}")
                };
            }
        }
        if let Some(q) = arg
            .get("spec")
            .and_then(|s| s.get("query"))
            .and_then(|q| q.as_str())
        {
            target = format!("{target}: {q}");
        }
        let res = self.steps.time(
            kind,
            &op,
            target,
            &|s| self.log.scrub(s),
            || {
                if !self.trusted {
                    return Err(format!(
                        "pm.{kind} is refused: the collection is not trusted"
                    ));
                }
                match &self.integrations {
                    Some(i) => i.call(kind, arg, timeout),
                    None => Err(format!(
                        "pm.{kind} is not available: it is not enabled for this run"
                    )),
                }
            },
            |v| match v {
                serde_json::Value::Array(a) => format!("{} item(s)", a.len()),
                serde_json::Value::Bool(b) => b.to_string(),
                serde_json::Value::Object(o) => match o.get("summary").and_then(|s| s.as_str()) {
                    Some(s) => s.to_owned(),
                    None => "ok".into(),
                },
                _ => "ok".into(),
            },
        );
        if let Ok(v) = &res
            && let Some(path) = v.get("path").and_then(|p| p.as_str())
            && kind == "browser"
        {
            self.steps.attach_to_last(path.to_owned());
        }
        res
    }

    fn vault(&self, name: &str) -> Result<String, String> {
        if !self.trusted {
            return Err("pm.vault is refused: the collection is not trusted".into());
        }
        let Some(resolver) = &self.secret_resolver else {
            return Err("pm.vault is not available: no secret resolver is configured".into());
        };
        if !crate::secret_refs::is_reference(name) {
            return Err(format!(
                "pm.vault.get expects a secret reference such as `vault://kv/app#token` (got `{name}`)"
            ));
        }
        let value = self
            .handle
            .block_on(resolver.resolve(name.trim()))
            .map_err(|e| format!("cannot resolve `{name}`: {e}"))?;
        // Masked in console, test output and reports from here on.
        self.log.add_secret(&value);
        Ok(value)
    }

    fn library(&self, path: &str) -> Result<String, String> {
        let Some(dir) = &self.lib_dir else {
            return Err("the script library is not available here".into());
        };
        crate::script_lib::read(dir, path)
    }

    fn messages(
        &self,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let op = text_of(&arg, "op");
        // Errors come back to the script (and its test result), so mask secrets there too.
        let res = self.steps.time(
            "messages",
            &op,
            text_of(&arg, "source"),
            &|s| self.log.scrub(s),
            || {
                if !self.trusted {
                    return Err("pm.messages is refused: the collection is not trusted".into());
                }
                match &self.messages {
                    Some(m) => m.call(arg, timeout),
                    None => Err(
                        "pm.messages is not available: no message sources are enabled for this run"
                            .into(),
                    ),
                }
            },
            |v| match v.get("key").and_then(|k| k.as_str()) {
                _ if op == "publish" => match (v.get("partition"), v.get("offset")) {
                    (Some(p), Some(o)) => format!("published (partition {p}, offset {o})"),
                    _ => "published".into(),
                },
                Some(k) if !k.is_empty() => format!("matched (key {k})"),
                _ if op == "wait" => "matched".into(),
                _ => "ok".into(),
            },
        );
        res.map_err(|e| self.log.scrub(&e))
    }

    fn sleep(&self, d: Duration) -> Result<(), String> {
        // Sleep in slices so a cancelled run stops waiting promptly.
        let deadline = std::time::Instant::now() + d;
        loop {
            if self
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                return Err("cancelled".into());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(20)));
        }
    }

    fn fixture(&self, name: &str) -> Result<serde_json::Value, String> {
        match &self.fixtures {
            Some(f) => f.get(name),
            None => Err("fixtures are not available here".into()),
        }
    }

    fn fixtures(&self) -> Result<Vec<String>, String> {
        Ok(self.fixtures.as_ref().map(|f| f.list()).unwrap_or_default())
    }

    fn cookies(&self, url: &str) -> Result<Vec<CookieEntry>, String> {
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
        self.http.add_cookie_str(set_cookie, &Self::parse(url)?);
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
            self.http.add_cookie_str(
                &format!("{name}=; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path={p}"),
                &url,
            );
        }
        Ok(())
    }
}

fn text_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned()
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
