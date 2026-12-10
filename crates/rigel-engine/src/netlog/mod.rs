//! The network log: every exchange the engine puts on the wire, as sent.
//!
//! All engine sends go through one function (`single::guarded_send`): the
//! request of a send or a collection run, its 401 retry, and every
//! `pm.sendRequest`. When a [`Sink`] is installed (process-wide with
//! [`set_global_sink`], or for one task with [`scope`]), each exchange is
//! handed to it as an [`Exchange`]: final method and URL, every request header
//! (including the ones the HTTP client adds), the request body, the response
//! (status, headers, body), timings, redirect hops and the error, if any.
//!
//! Load tests sample through a [`Sampler`] (failures plus the first N), so a
//! 50k-request run does not flood the log. [`store`] keeps a capped log on disk,
//! [`har`] exports HAR 1.2 and [`mask`] hides secrets in both.

pub mod har;
pub mod mask;
pub mod store;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Instant, SystemTime};

use bytes::Bytes;
use rigel_model::Request;
use rigel_script::Header;
use serde::{Deserialize, Serialize};

use crate::http::{HttpClient, HttpError, HttpResponse, PreparedBody, PreparedRequest};

/// What started an exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// A one-off send (the desktop Send button, `rigel send`).
    #[default]
    Send,
    /// A collection run.
    Runner,
    /// `pm.sendRequest` from a script.
    Script,
    /// A load test (sampled).
    Load,
}

impl Source {
    /// Short label for lists.
    pub fn label(self) -> &'static str {
        match self {
            Source::Send => "send",
            Source::Runner => "run",
            Source::Script => "script",
            Source::Load => "load",
        }
    }
}

/// Which send of a request pipeline an exchange is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The request itself.
    Main,
    /// The request sent again after a 401 challenge (Digest, OAuth 2.0 refresh).
    Retry,
    /// A `pm.sendRequest` made by a script.
    Script,
}

/// A request or response body as recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodyData {
    /// The bytes kept (all of them unless `truncated`).
    pub bytes: Bytes,
    /// Size of the whole body in bytes.
    pub size: u64,
    /// For bodies that are not bytes in memory: multipart parts, streamed files.
    pub note: Option<String>,
}

impl BodyData {
    /// A complete in-memory body.
    pub fn full(bytes: Bytes) -> Self {
        Self {
            size: bytes.len() as u64,
            bytes,
            note: None,
        }
    }

    /// True when only a prefix of the body is kept.
    pub fn truncated(&self) -> bool {
        (self.bytes.len() as u64) < self.size && self.note.is_none()
    }

    /// The body cut to `cap` bytes (a copy, so the large buffer is released).
    pub fn truncated_to(&self, cap: usize) -> Self {
        if self.bytes.len() <= cap {
            return self.clone();
        }
        Self {
            bytes: Bytes::copy_from_slice(&self.bytes[..cap]),
            size: self.size,
            note: self.note.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct BodyRepr {
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Serialize for BodyData {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine as _;
        let (text, base64) = match std::str::from_utf8(&self.bytes) {
            Ok(t) => (Some(t.to_owned()), None),
            Err(_) => (
                None,
                Some(base64::engine::general_purpose::STANDARD.encode(&self.bytes)),
            ),
        };
        BodyRepr {
            size: self.size,
            text: text.filter(|t| !t.is_empty()),
            base64,
            note: self.note.clone(),
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for BodyData {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine as _;
        let r = BodyRepr::deserialize(d)?;
        let bytes = match (r.text, r.base64) {
            (Some(t), _) => Bytes::from(t.into_bytes()),
            (None, Some(b)) => base64::engine::general_purpose::STANDARD
                .decode(b)
                .map(Bytes::from)
                .map_err(serde::de::Error::custom)?,
            (None, None) => Bytes::new(),
        };
        Ok(Self {
            bytes,
            size: r.size,
            note: r.note,
        })
    }
}

/// Where an exchange's time went, in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    /// DNS lookup.
    pub dns: f64,
    /// TCP connect.
    pub connect: f64,
    /// TLS handshake.
    pub tls: f64,
    /// Waiting for the first response byte.
    pub wait: f64,
    /// Reading the body.
    pub receive: f64,
    /// Whole exchange.
    pub total: f64,
    /// A pooled connection was reused (no DNS/connect/TLS).
    pub reused: bool,
}

/// The response half of an exchange.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResponseData {
    /// Status code.
    pub status: u16,
    /// Reason phrase.
    pub status_text: String,
    /// Protocol version (`HTTP/1.1`).
    pub http_version: String,
    /// Headers in wire order.
    pub headers: Vec<Header>,
    /// Body.
    pub body: BodyData,
}

impl ResponseData {
    /// A copy with an empty body (cheap; for re-attaching a cut body).
    pub fn clone_without_body(&self) -> Self {
        Self {
            status: self.status,
            status_text: self.status_text.clone(),
            http_version: self.http_version.clone(),
            headers: self.headers.clone(),
            body: BodyData::default(),
        }
    }

    /// First header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        header_of(&self.headers, name)
    }
}

/// One request/response exchange, as it went over the wire.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Exchange {
    /// Log id (assigned by the [`store::Store`]; 0 until stored).
    #[serde(default)]
    pub id: u64,
    /// Start time, Unix milliseconds.
    pub started_ms: u64,
    /// What started it.
    #[serde(default)]
    pub source: Source,
    /// Request key (the desktop tab's request), for per-request attempt history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Method as sent.
    pub method: String,
    /// URL as sent (first hop).
    pub url: String,
    /// Every request header as sent, the HTTP client's own included.
    pub request_headers: Vec<Header>,
    /// Request body.
    pub request_body: BodyData,
    /// The response, when one arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ResponseData>,
    /// URL of the last hop (after redirects).
    #[serde(default)]
    pub final_url: String,
    /// Redirect hops after the first request, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<String>,
    /// Timings.
    #[serde(default)]
    pub timings: Timings,
    /// Transport or policy error, when the exchange failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Hash of the editor's request when known, else of what was sent
    /// (method, URL, stable headers, body), to tell whether a request
    /// changed between attempts.
    #[serde(default)]
    pub fingerprint: u64,
    /// The editor's request (templates unresolved) that produced it, for "Restore".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_request: Option<Box<Request>>,
    /// Values were masked before this record was stored (loaded from disk):
    /// there is nothing left to reveal.
    #[serde(default)]
    pub masked: bool,
    /// Secret values known when the exchange was recorded (never stored).
    #[serde(skip)]
    pub secrets: Vec<String>,
}

impl Exchange {
    /// A copy without request and response bodies (cheap).
    pub fn clone_without_bodies(&self) -> Self {
        Self {
            id: self.id,
            started_ms: self.started_ms,
            source: self.source,
            key: self.key.clone(),
            method: self.method.clone(),
            url: self.url.clone(),
            request_headers: self.request_headers.clone(),
            request_body: BodyData::default(),
            response: self.response.as_ref().map(ResponseData::clone_without_body),
            final_url: self.final_url.clone(),
            redirects: self.redirects.clone(),
            timings: self.timings.clone(),
            error: self.error.clone(),
            fingerprint: self.fingerprint,
            source_request: self.source_request.clone(),
            masked: self.masked,
            secrets: self.secrets.clone(),
        }
    }

    /// Response status, if any.
    pub fn status(&self) -> Option<u16> {
        self.response.as_ref().map(|r| r.status)
    }

    /// True for a transport error or a 4xx/5xx response.
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.status().is_none_or(|s| s >= 400)
    }

    /// Host of the request URL (lowercase), if it parses.
    pub fn host(&self) -> String {
        url::Url::parse(&self.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_default()
    }

    /// Response body size in bytes (0 without a response).
    pub fn response_size(&self) -> u64 {
        self.response.as_ref().map_or(0, |r| r.body.size)
    }

    /// First request header named `name` (case-insensitive).
    pub fn request_header(&self, name: &str) -> Option<&str> {
        header_of(&self.request_headers, name)
    }
}

fn header_of<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Receives recorded exchanges. Called on the sending task: keep it cheap
/// (queue disk writes elsewhere).
pub trait Sink: Send + Sync {
    /// Whether recording is on (checked before anything is copied).
    fn enabled(&self) -> bool {
        true
    }
    /// Take one finished exchange.
    fn record(&self, exchange: Exchange);
}

/// Admits failures plus the first `first` exchanges (load tests).
#[derive(Debug)]
pub struct Sampler {
    first: u64,
    seen: AtomicU64,
}

impl Sampler {
    /// Keep the first `first` exchanges and every failure after them.
    pub fn new(first: u64) -> Self {
        Self {
            first,
            seen: AtomicU64::new(0),
        }
    }

    /// Whether to keep an exchange (`failed`: error or 4xx/5xx).
    pub fn admit(&self, failed: bool) -> bool {
        let n = self.seen.fetch_add(1, Ordering::Relaxed);
        failed || n < self.first
    }
}

/// Exchanges a load test keeps besides its failures.
pub const LOAD_SAMPLE_FIRST: u64 = 50;

/// Per-task recording context: what started the sends, which request they
/// belong to, and where they go.
#[derive(Clone, Default)]
pub struct NetScope {
    /// What started the sends in this scope.
    pub source: Source,
    /// Request key for attempt history.
    pub key: Option<Arc<str>>,
    /// The editor's request, attached to each main exchange.
    pub request: Option<Arc<Request>>,
    /// Overrides the global sink for this scope.
    pub sink: Option<Arc<dyn Sink>>,
    /// Sampling (load tests).
    pub sampler: Option<Arc<Sampler>>,
}

impl std::fmt::Debug for NetScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetScope")
            .field("source", &self.source)
            .field("key", &self.key)
            .field("sink", &self.sink.is_some())
            .finish()
    }
}

impl NetScope {
    /// A scope for `source` (no key, global sink).
    pub fn new(source: Source) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    /// The same scope sending to `sink`.
    pub fn with_sink(mut self, sink: Arc<dyn Sink>) -> Self {
        self.sink = Some(sink);
        self
    }

    /// The same scope for the request `key`, with the editor's `request`.
    pub fn with_request(mut self, key: impl Into<Arc<str>>, request: Option<Request>) -> Self {
        self.key = Some(key.into());
        self.request = request.map(Arc::new);
        self
    }
}

tokio::task_local! {
    static SCOPE: NetScope;
}

/// Run `fut` with `scope` as the recording context of its sends.
pub async fn scope<F: std::future::Future>(scope: NetScope, fut: F) -> F::Output {
    SCOPE.scope(scope, fut).await
}

/// Run `fut` in `scope` when one is given (scripts re-entering a send).
pub(crate) async fn rescope<F: std::future::Future>(s: Option<NetScope>, fut: F) -> F::Output {
    match s {
        Some(s) => SCOPE.scope(s, fut).await,
        None => fut.await,
    }
}

/// Run `fut` with `source` unless a scope is already active (a load test
/// running the runner keeps its own sampled scope).
pub async fn scope_source<F: std::future::Future>(source: Source, fut: F) -> F::Output {
    if SCOPE.try_with(|_| ()).is_ok() {
        fut.await
    } else {
        SCOPE.scope(NetScope::new(source), fut).await
    }
}

/// The recording context of the current task, if any.
pub fn current() -> Option<NetScope> {
    SCOPE.try_with(Clone::clone).ok()
}

static HAS_GLOBAL: AtomicBool = AtomicBool::new(false);

fn global() -> &'static RwLock<Option<Arc<dyn Sink>>> {
    static G: std::sync::OnceLock<RwLock<Option<Arc<dyn Sink>>>> = std::sync::OnceLock::new();
    G.get_or_init(|| RwLock::new(None))
}

/// Install (or remove) the process-wide sink (the desktop app's log).
pub fn set_global_sink(sink: Option<Arc<dyn Sink>>) {
    HAS_GLOBAL.store(sink.is_some(), Ordering::Release);
    *global().write().unwrap_or_else(|e| e.into_inner()) = sink;
}

fn active_sink(scope: Option<&NetScope>) -> Option<Arc<dyn Sink>> {
    if let Some(s) = scope.and_then(|s| s.sink.clone()) {
        return Some(s);
    }
    if !HAS_GLOBAL.load(Ordering::Acquire) {
        return None;
    }
    global().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Header value the HTTP client sends as `Accept-Encoding` (reqwest with
/// gzip, brotli, zstd and deflate enabled).
pub const ACCEPT_ENCODING: &str = "zstd,gzip,deflate,br";

/// Headers the HTTP client adds on its own to `req` (those the request does
/// not set already): `Host`, `User-Agent`, `Accept`, `Accept-Encoding`,
/// `Content-Length` and `Cookie` from the client's jar. Shared by the
/// network log and the request preview.
pub fn client_headers(http: &HttpClient, req: &PreparedRequest) -> Vec<Header> {
    let has = |n: &str| req.headers.iter().any(|h| h.key.eq_ignore_ascii_case(n));
    let mut out = Vec::new();
    let mut add = |k: &str, v: String| {
        if !has(k) {
            out.push(Header {
                key: k.to_owned(),
                value: v,
            });
        }
    };
    let parsed = url::Url::parse(&req.url).ok();
    if let Some(u) = &parsed
        && let Some(host) = u.host_str()
    {
        let host = match u.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        add("Host", host);
    }
    add("User-Agent", http.user_agent().to_owned());
    add("Accept", "*/*".to_owned());
    add("Accept-Encoding", ACCEPT_ENCODING.to_owned());
    match &req.body {
        PreparedBody::None => {}
        PreparedBody::Bytes(b) => add("Content-Length", b.len().to_string()),
        PreparedBody::File { len, .. } => add("Content-Length", len.to_string()),
        PreparedBody::Multipart(_) => {
            add(
                "Content-Type",
                "multipart/form-data; boundary=<generated per send>".to_owned(),
            );
        }
    }
    if let Some(u) = &parsed
        && let Some(c) = http.cookie_jar().cookies(u)
        && let Ok(v) = c.to_str()
        && !v.is_empty()
    {
        add("Cookie", v.to_owned());
    }
    out
}

/// The request body of `req` as the log keeps it (files and multipart are
/// described, never read).
pub fn request_body(req: &PreparedBody) -> BodyData {
    match req {
        PreparedBody::None => BodyData::default(),
        PreparedBody::Bytes(b) => BodyData::full(b.clone()),
        PreparedBody::File { path, len } => BodyData {
            bytes: Bytes::new(),
            size: *len,
            note: Some(format!(
                "file {} streamed from disk",
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )),
        },
        PreparedBody::Multipart(parts) => {
            let files = parts.iter().filter(|p| p.path.is_some()).count();
            let size: u64 = parts.iter().map(|p| p.size()).sum();
            let names: Vec<String> = parts
                .iter()
                .map(|p| match &p.file_name {
                    Some(f) => format!("{} (file {f}, {} bytes)", p.key, p.size()),
                    None => format!("{}={}", p.key, String::from_utf8_lossy(&p.value)),
                })
                .collect();
            BodyData {
                bytes: Bytes::from(names.join("\n").into_bytes()),
                size,
                note: Some(format!(
                    "multipart/form-data: {} part(s), {files} file(s)",
                    parts.len()
                )),
            }
        }
    }
}

/// Headers whose values change on every send by design; ignored when
/// deciding whether a request changed between attempts.
const VOLATILE_HEADERS: &[&str] = &[
    "traceparent",
    "x-rigel-run-id",
    "x-amz-date",
    "date",
    "cookie",
    "content-length",
];

/// Hash of what a request sends, ignoring per-send noise (trace ids,
/// signature dates, cookies, signed `Authorization` values).
pub fn fingerprint(method: &str, url: &str, headers: &[Header], body: &BodyData) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    method.hash(&mut h);
    url.hash(&mut h);
    let mut hs: Vec<(String, &str)> = headers
        .iter()
        .map(|x| (x.key.to_ascii_lowercase(), x.value.as_str()))
        .filter(|(k, v)| {
            !VOLATILE_HEADERS.contains(&k.as_str())
                && !(k == "authorization"
                    && ["AWS4-", "Hawk ", "OAuth ", "EG1-", "Digest "]
                        .iter()
                        .any(|p| v.starts_with(p)))
        })
        .collect();
    hs.sort();
    hs.hash(&mut h);
    body.bytes.hash(&mut h);
    body.size.hash(&mut h);
    h.finish()
}

/// Hash of a request as written in the editor (templates unresolved), so
/// dynamic values (`$guid`, timestamps) do not count as a change.
pub fn request_fingerprint(req: &Request) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(req).unwrap_or_default().hash(&mut h);
    h.finish()
}

/// An exchange being recorded (see `single::guarded_send`).
pub(crate) struct Recording {
    sink: Arc<dyn Sink>,
    scope: Option<NetScope>,
    role: Role,
    started: SystemTime,
    clock: Instant,
    method: String,
    url: String,
    headers: Vec<Header>,
    body: BodyData,
}

impl Recording {
    /// Start recording `req` when a sink is active and enabled.
    pub(crate) fn start(http: &HttpClient, req: &PreparedRequest, role: Role) -> Option<Self> {
        let scope = current();
        let sink = active_sink(scope.as_ref())?;
        if !sink.enabled() {
            return None;
        }
        let mut headers = req.headers.clone();
        headers.extend(client_headers(http, req));
        Some(Self {
            sink,
            scope,
            role,
            started: SystemTime::now(),
            clock: Instant::now(),
            method: req.method.clone(),
            url: req.url.clone(),
            headers,
            body: request_body(&req.body),
        })
    }

    /// Hand the finished exchange to the sink (unless sampled out).
    pub(crate) fn finish(
        self,
        res: &Result<HttpResponse, HttpError>,
        hops: Vec<String>,
        secrets: Vec<String>,
    ) {
        let elapsed = self.clock.elapsed().as_secs_f64() * 1000.0;
        let failed = match res {
            Ok(r) => r.status >= 400,
            Err(_) => true,
        };
        if let Some(s) = self.scope.as_ref().and_then(|s| s.sampler.as_ref())
            && !s.admit(failed)
        {
            return;
        }
        let source = match (self.role, self.scope.as_ref()) {
            (Role::Script, _) => Source::Script,
            (_, Some(s)) => s.source,
            (_, None) => Source::Send,
        };
        let main = self.role != Role::Script;
        let (key, source_request) = match self.scope.as_ref() {
            Some(s) if main => (
                s.key.as_deref().map(str::to_owned),
                s.request.as_deref().map(|r| Box::new(r.clone())),
            ),
            _ => (None, None),
        };
        let started_ms = self
            .started
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        // The editor's request when known: a change the user made, not a new `$guid`.
        let fingerprint = match &source_request {
            Some(r) => request_fingerprint(r),
            None => fingerprint(&self.method, &self.url, &self.headers, &self.body),
        };
        let mut ex = Exchange {
            id: 0,
            started_ms,
            source,
            key,
            final_url: self.url.clone(),
            method: self.method,
            url: self.url,
            request_headers: self.headers,
            request_body: self.body,
            response: None,
            redirects: hops.into_iter().skip(1).collect(),
            timings: Timings {
                total: elapsed,
                ..Timings::default()
            },
            error: None,
            fingerprint,
            source_request,
            masked: false,
            secrets,
        };
        match res {
            Ok(r) => {
                let t = &r.timing;
                ex.final_url = r.final_url.clone();
                ex.timings = Timings {
                    dns: t.dns_ms,
                    connect: t.connect_ms,
                    tls: t.tls_ms,
                    wait: t.ttfb_ms,
                    receive: t.download_ms,
                    total: if t.total_us > 0 {
                        t.total_us as f64 / 1000.0
                    } else {
                        t.total_ms as f64
                    },
                    reused: t.connection_reused,
                };
                ex.response = Some(ResponseData {
                    status: r.status,
                    status_text: r.status_text.clone(),
                    http_version: http_version(&r.http_version),
                    headers: r.headers.clone(),
                    // A spooled body: only its first page (never read back from the file).
                    body: BodyData {
                        bytes: r.body.clone(),
                        size: r.size(),
                        note: None,
                    },
                });
            }
            Err(e) => ex.error = Some(e.to_string()),
        }
        self.sink.record(ex);
    }
}

/// `HTTP_11` / `HTTP/1.1` -> `HTTP/1.1` (reqwest's `Debug` form to wire form).
pub fn http_version(v: &str) -> String {
    match v {
        "HTTP/0.9" | "HTTP_09" => "HTTP/0.9".into(),
        "HTTP/1.0" | "HTTP_10" => "HTTP/1.0".into(),
        "HTTP/1.1" | "HTTP_11" => "HTTP/1.1".into(),
        "HTTP/2.0" | "HTTP/2" | "HTTP_2" => "HTTP/2".into(),
        "HTTP/3.0" | "HTTP/3" | "HTTP_3" => "HTTP/3".into(),
        "" => "HTTP/1.1".into(),
        other => other.to_owned(),
    }
}

/// A sink that keeps every exchange in memory (tests, `rigel run --har`).
#[derive(Default)]
pub struct Collect {
    items: std::sync::Mutex<Vec<Exchange>>,
    /// Bodies are cut to this many bytes (0: keep everything).
    pub body_cap: usize,
}

impl Collect {
    /// A collector that keeps at most `body_cap` bytes of each body (0: all).
    pub fn with_body_cap(body_cap: usize) -> Self {
        Self {
            items: Default::default(),
            body_cap,
        }
    }

    /// Everything recorded so far, in order.
    pub fn take(&self) -> Vec<Exchange> {
        std::mem::take(&mut *self.items.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Sink for Collect {
    fn record(&self, mut ex: Exchange) {
        if self.body_cap > 0 {
            ex.request_body = ex.request_body.truncated_to(self.body_cap);
            if let Some(r) = ex.response.as_mut() {
                r.body = r.body.truncated_to(self.body_cap);
            }
        }
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        ex.id = items.len() as u64 + 1;
        items.push(ex);
    }
}
