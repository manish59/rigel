//! Turning a model [`Request`] into bytes on the wire, and back.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use rigel_model::{
    ApiKeyLocation, Auth, Body, KeyValue, NetworkSettings, Request, RequestSettings,
};
use rigel_script::{Header, ScriptRequest, VariableScopes};
use thiserror::Error;

use crate::vars::interpolate;

/// A fully resolved request: no `{{variables}}` left, auth applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<Header>,
    pub body: PreparedBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedBody {
    None,
    Bytes(Bytes),
    Multipart(Vec<PreparedPart>),
    /// A file streamed from disk as the whole body.
    File {
        path: PathBuf,
        len: u64,
    },
}

/// One `multipart/form-data` part. File parts leave `value` empty and are
/// streamed from `path` at send time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedPart {
    pub key: String,
    pub value: Bytes,
    pub file_name: Option<String>,
    /// Per-part `Content-Type` (files default to the extension's type).
    pub content_type: Option<String>,
    /// Extra per-part headers.
    pub headers: Vec<(String, String)>,
    /// Source file, streamed lazily.
    pub path: Option<PathBuf>,
    /// File size in bytes (0 for text parts).
    pub len: u64,
}

impl PreparedPart {
    /// Payload size in bytes.
    pub fn size(&self) -> u64 {
        if self.path.is_some() {
            self.len
        } else {
            self.value.len() as u64
        }
    }
}

/// Where a request's time went. Phase values are milliseconds with
/// sub-millisecond precision; connect phases are 0 on a reused connection.
#[derive(Debug, Clone, Default)]
pub struct Timing {
    /// Time until response headers arrived.
    pub headers_ms: u64,
    /// Time until the full body was read.
    pub total_ms: u64,
    /// Same as `total_ms`, in microseconds (0 when the sender does not time it).
    pub total_us: u64,
    /// DNS lookup.
    pub dns_ms: f64,
    /// TCP connect (including any proxy tunnel setup).
    pub connect_ms: f64,
    /// TLS handshake.
    pub tls_ms: f64,
    /// Waiting for the first response byte after the connection was ready.
    pub ttfb_ms: f64,
    /// Reading the response body after the headers.
    pub download_ms: f64,
    /// True when a pooled connection was reused (no DNS/connect/TLS).
    pub connection_reused: bool,
}

impl Timing {
    /// The phases as JSON (`dns`, `connect`, `tls`, `ttfb`, `download`,
    /// `total`, `reused`), as exposed to scripts and in JSON reports.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "dns": self.dns_ms,
            "connect": self.connect_ms,
            "tls": self.tls_ms,
            "ttfb": self.ttfb_ms,
            "download": self.download_ms,
            "total": self.total_ms,
            "reused": self.connection_reused,
        })
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub status_text: String,
    pub http_version: String,
    pub final_url: String,
    pub headers: Vec<Header>,
    /// The body; for a spooled body only its first page (see `spool`).
    pub body: Bytes,
    pub timing: Timing,
    /// The whole body in a file, when it was spooled (see [`crate::spool`]).
    pub spool: Option<Arc<crate::spool::SpooledBody>>,
    /// The request as sent (set by the runner for response sinks; `None` from the transport).
    pub request: Option<Arc<PreparedRequest>>,
}

impl HttpResponse {
    /// Size of the whole body in bytes (spooled or not).
    pub fn size(&self) -> u64 {
        self.spool
            .as_ref()
            .map_or(self.body.len() as u64, |s| s.size())
    }

    /// The whole body in memory: the bytes, or the spool file read back
    /// (refused above `limit`).
    pub async fn full_body(&self, limit: u64) -> Result<Bytes, String> {
        match &self.spool {
            Some(s) => s.read(limit).await,
            None => Ok(self.body.clone()),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Error)]
pub enum HttpError {
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("{0}")]
    Transport(String),
    #[error("request timed out after {0} ms")]
    Timeout(u64),
}

// ---------------------------------------------------------------------------
// Preparation
// ---------------------------------------------------------------------------

/// The request as pre-request scripts see it: URL with enabled params
/// appended, enabled headers, raw body text. Nothing is interpolated yet.
pub fn script_view(req: &Request) -> ScriptRequest {
    let mut url = req.url.clone();
    let params: Vec<_> = req.params.iter().filter(|p| p.enabled).collect();
    if !params.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        let joined: Vec<String> = params
            .iter()
            .map(|p| {
                if p.value.is_empty() {
                    p.key.clone()
                } else {
                    format!("{}={}", p.key, p.value)
                }
            })
            .collect();
        url.push_str(&joined.join("&"));
    }
    ScriptRequest {
        method: req.method.to_uppercase(),
        url,
        headers: req
            .headers
            .iter()
            .filter(|h| h.enabled)
            .map(|h| Header {
                key: h.key.clone(),
                value: h.value.clone(),
            })
            .collect(),
        body: match &req.body {
            Body::Raw { text, .. } | Body::Json { text } => Some(text.clone()),
            Body::Graphql { query, .. } => Some(query.clone()),
            _ => None,
        },
    }
}

fn has_header(headers: &[Header], name: &str) -> bool {
    headers.iter().any(|h| h.key.eq_ignore_ascii_case(name))
}

fn set_default_header(headers: &mut Vec<Header>, disabled: &[String], name: &str, value: &str) {
    if !has_header(headers, name) && !disabled.iter().any(|d| d.eq_ignore_ascii_case(name)) {
        headers.push(Header {
            key: name.to_owned(),
            value: value.to_owned(),
        });
    }
}

/// Replace `:name` path segments with the matching enabled path variable,
/// interpolated and percent-encoded as a path segment. Segments without a
/// matching variable, the authority (`host:port`) and the query are untouched.
pub fn substitute_path_vars(url: &str, vars: &[KeyValue], i: &dyn Fn(&str) -> String) -> String {
    let after_scheme = url.find("://").map_or(0, |p| p + 3);
    let Some(path_start) = url[after_scheme..].find('/').map(|p| p + after_scheme) else {
        return url.to_owned();
    };
    let path_end = url[path_start..]
        .find(['?', '#'])
        .map_or(url.len(), |p| p + path_start);
    let path = &url[path_start..path_end];
    let mut out = String::with_capacity(url.len() + 16);
    out.push_str(&url[..path_start]);
    for (n, seg) in path.split('/').enumerate() {
        if n > 0 {
            out.push('/');
        }
        let value = seg.strip_prefix(':').and_then(|name| {
            vars.iter()
                .find(|v| v.enabled && !name.is_empty() && v.key == name)
                .map(|v| i(&v.value))
        });
        match value {
            Some(v) => out.extend(
                url::form_urlencoded::byte_serialize(v.as_bytes())
                    .map(|s| if s == "+" { "%20" } else { s }),
            ),
            None => out.push_str(seg),
        }
    }
    out.push_str(&url[path_end..]);
    out
}

/// Files outside the collection that the user allowed a send to read: exact
/// canonical paths (the desktop records a file when the user picks it "in place").
/// Unlike `allow_outside_files`, nothing else outside the collection becomes
/// readable. Cheap to clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowedFiles(Arc<[PathBuf]>);

impl AllowedFiles {
    /// An allow-list of these canonical paths.
    pub fn new(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self(paths.into_iter().collect())
    }

    /// True when `canonical` is on the list.
    pub fn contains(&self, canonical: &Path) -> bool {
        self.0.iter().any(|p| p == canonical)
    }

    /// True when no file is allowed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The allowed paths.
    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }
}

/// Text before the path in the refusal of an existing file outside the collection.
const OUTSIDE_REFUSED: &str = "file outside the collection is not allowed: ";
/// Text after that path.
const OUTSIDE_HINT: &str = " (allow this file in the desktop app, copy it into the collection, or use --allow-files-outside-collection)";

/// The canonical path named by an upload refusal (an existing file outside the
/// collection that is not allowed), so a UI can offer to allow exactly that
/// file. `None` for any other error text.
pub fn refused_outside_file(error: &str) -> Option<PathBuf> {
    let start = error.find(OUTSIDE_REFUSED)? + OUTSIDE_REFUSED.len();
    let rest = &error[start..];
    let end = rest.rfind(OUTSIDE_HINT)?;
    Some(PathBuf::from(&rest[..end]))
}

/// The refusal of `resolved`, an existing file outside the collection (read
/// back by [`refused_outside_file`]).
fn refused(resolved: &Path) -> HttpError {
    HttpError::Invalid(format!(
        "{OUTSIDE_REFUSED}{}{OUTSIDE_HINT}",
        resolved.display()
    ))
}

/// Resolve an upload path against `base_dir`. Unless `allow_outside` is set,
/// absolute paths, `..` components and symlinks leading outside `base_dir`
/// are rejected, except a file whose canonical path is in `allowed`.
async fn resolve_upload(
    base_dir: &Path,
    rel: &str,
    allow_outside: bool,
    allowed: &AllowedFiles,
) -> Result<PathBuf, HttpError> {
    // A path saved on Windows (`files\a.txt`) works on macOS and Linux too.
    let portable;
    let rel = if cfg!(windows) || !rel.contains('\\') {
        rel
    } else {
        portable = rel.replace('\\', "/");
        portable.as_str()
    };
    let joined = base_dir.join(rel);
    if allow_outside {
        return Ok(joined);
    }
    let p = Path::new(rel);
    let bad = p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        });
    if bad {
        // An existing file: allowed exactly, or refused by name (the UI offers to allow it).
        return match tokio::fs::canonicalize(&joined).await {
            Ok(resolved) if allowed.contains(&resolved) => Ok(resolved),
            Ok(resolved) => Err(refused(&resolved)),
            Err(_) => Err(HttpError::Invalid(format!(
                "file path {rel:?} must be relative to the collection and contain no '..' \
                 (use --allow-files-outside-collection to override)"
            ))),
        };
    }
    let canon = |path: PathBuf| async move {
        tokio::fs::canonicalize(&path)
            .await
            .map_err(|e| HttpError::Invalid(format!("cannot read {}: {e}", path.display())))
    };
    let resolved = canon(joined).await?;
    let base = canon(base_dir.to_owned()).await?;
    if !resolved.starts_with(&base) {
        if allowed.contains(&resolved) {
            return Ok(resolved);
        }
        return Err(refused(&resolved));
    }
    Ok(resolved)
}

/// Resolve variables, apply auth and encode the body.
///
/// `view` is the (possibly script-modified) [`script_view`] of `req`;
/// `base_dir` is the collection root, for file uploads. Returns the request
/// and a display URL taken before any query-string credentials were added
/// (safe for reports). `allow_outside_files` disables upload path checks.
pub async fn prepare(
    req: &Request,
    view: &ScriptRequest,
    auth: &Auth,
    vars: &VariableScopes,
    base_dir: &Path,
    allow_outside_files: bool,
) -> Result<(PreparedRequest, String), HttpError> {
    prepare_allowing(
        req,
        view,
        auth,
        vars,
        base_dir,
        allow_outside_files,
        &AllowedFiles::default(),
    )
    .await
}

/// [`prepare`], also reading the files outside the collection in `allowed`.
pub async fn prepare_allowing(
    req: &Request,
    view: &ScriptRequest,
    auth: &Auth,
    vars: &VariableScopes,
    base_dir: &Path,
    allow_outside_files: bool,
    allowed: &AllowedFiles,
) -> Result<(PreparedRequest, String), HttpError> {
    let i = |s: &str| interpolate(s, vars);

    let mut url = i(view.url.trim());
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    if !req.path_vars.is_empty() {
        url = substitute_path_vars(&url, &req.path_vars, &i);
    }
    let display_url = url.clone();
    let mut headers: Vec<Header> = view
        .headers
        .iter()
        .map(|h| Header {
            key: i(&h.key),
            value: i(&h.value),
        })
        .collect();

    match auth {
        // Applied after preparation by `crate::auth`.
        Auth::Inherit
        | Auth::None
        | Auth::Digest(_)
        | Auth::OAuth2(_)
        | Auth::AwsSigV4(_)
        | Auth::Jwt(_)
        | Auth::OAuth1(_)
        | Auth::Ntlm(_)
        | Auth::Hawk(_)
        | Auth::Akamai(_)
        | Auth::Asap(_) => {}
        Auth::Basic { username, password } => {
            let token = base64::engine::general_purpose::STANDARD.encode(format!(
                "{}:{}",
                i(username),
                i(password)
            ));
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Authorization",
                &format!("Basic {token}"),
            );
        }
        Auth::Bearer { token } => {
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Authorization",
                &format!("Bearer {}", i(token)),
            );
        }
        Auth::ApiKey {
            key,
            value,
            location,
        } => match location {
            ApiKeyLocation::Header => set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                &i(key),
                &i(value),
            ),
            ApiKeyLocation::Query => {
                let pair: String = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair(&i(key), &i(value))
                    .finish();
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&pair);
            }
        },
    }

    let script_body = view.body.as_deref();
    let body = match &req.body {
        // A pre-request script may add a body to a request that has none.
        Body::None => match script_body {
            Some(text) => {
                set_default_header(
                    &mut headers,
                    &req.settings.disabled_auto_headers,
                    "Content-Type",
                    "text/plain",
                );
                PreparedBody::Bytes(i(text).into_bytes().into())
            }
            None => PreparedBody::None,
        },
        Body::Raw { text, content_type } => {
            if let Some(ct) = content_type.as_deref().map(&i).filter(|c| !c.is_empty()) {
                set_default_header(
                    &mut headers,
                    &req.settings.disabled_auto_headers,
                    "Content-Type",
                    &ct,
                );
            } else {
                set_default_header(
                    &mut headers,
                    &req.settings.disabled_auto_headers,
                    "Content-Type",
                    "text/plain",
                );
            }
            PreparedBody::Bytes(i(script_body.unwrap_or(text)).into_bytes().into())
        }
        Body::Json { text } => {
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Content-Type",
                "application/json",
            );
            PreparedBody::Bytes(i(script_body.unwrap_or(text)).into_bytes().into())
        }
        Body::Graphql { query, variables } => {
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Content-Type",
                "application/json",
            );
            let vars_json = match variables.as_deref().map(&i) {
                Some(v) if !v.trim().is_empty() => serde_json::from_str::<serde_json::Value>(&v)
                    .map_err(|e| {
                        HttpError::Invalid(format!("GraphQL variables are not valid JSON: {e}"))
                    })?,
                _ => serde_json::Value::Object(Default::default()),
            };
            let payload = serde_json::json!({ "query": i(script_body.unwrap_or(query)), "variables": vars_json });
            PreparedBody::Bytes(payload.to_string().into_bytes().into())
        }
        Body::FormUrlencoded { fields } => {
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Content-Type",
                "application/x-www-form-urlencoded",
            );
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for f in fields.iter().filter(|f| f.enabled) {
                ser.append_pair(&i(&f.key), &i(&f.value));
            }
            PreparedBody::Bytes(ser.finish().into_bytes().into())
        }
        Body::Multipart { parts } => {
            let mut out = Vec::new();
            for p in parts.iter().filter(|p| p.enabled) {
                let ct = p.content_type.as_deref().map(&i).filter(|c| !c.is_empty());
                let headers: Vec<(String, String)> = p
                    .headers
                    .iter()
                    .filter(|h| h.enabled && !h.key.trim().is_empty())
                    .map(|h| (i(&h.key), i(&h.value)))
                    .collect();
                let mut files = p.all_files().peekable();
                if files.peek().is_none() {
                    out.push(PreparedPart {
                        key: i(&p.key),
                        value: i(&p.value).into_bytes().into(),
                        content_type: ct,
                        headers,
                        ..PreparedPart::default()
                    });
                    continue;
                }
                let override_name = p.file_name.as_deref().map(&i).filter(|n| !n.is_empty());
                for file in files {
                    let path =
                        resolve_upload(base_dir, &i(file), allow_outside_files, allowed).await?;
                    let len = tokio::fs::metadata(&path)
                        .await
                        .map_err(|e| {
                            HttpError::Invalid(format!("cannot read {}: {e}", path.display()))
                        })?
                        .len();
                    let file_name = override_name
                        .clone()
                        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()));
                    out.push(PreparedPart {
                        key: i(&p.key),
                        value: Bytes::new(),
                        file_name,
                        content_type: ct.clone(),
                        headers: headers.clone(),
                        path: Some(path),
                        len,
                    });
                }
            }
            PreparedBody::Multipart(out)
        }
        Body::Binary { path, content_type } => {
            let path = resolve_upload(base_dir, &i(path), allow_outside_files, allowed).await?;
            let ct = content_type
                .as_deref()
                .map(&i)
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            set_default_header(
                &mut headers,
                &req.settings.disabled_auto_headers,
                "Content-Type",
                &ct,
            );
            let len = tokio::fs::metadata(&path)
                .await
                .map_err(|e| HttpError::Invalid(format!("cannot read {}: {e}", path.display())))?
                .len();
            PreparedBody::File { path, len }
        }
    };

    Ok((
        PreparedRequest {
            method: i(&view.method).to_uppercase(),
            url,
            headers,
            body,
        },
        display_url,
    ))
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// Sends prepared requests. Cheap to clone; shares connection pools and
/// one cookie jar across all requests (like a browser session).
#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Inner>,
}

/// A resolver table that answers aliased names first, then asks `next`.
fn alias_override(
    aliases: rigel_model::hosts::HostAliases,
    next: Option<crate::net::HostOverride>,
) -> crate::net::HostOverride {
    Arc::new(move |host: &str| match aliases.lookup(host) {
        Some(ip) => Some(vec![ip]),
        None => next.as_ref().and_then(|n| n(host)),
    })
}

struct Inner {
    jar: Arc<dyn reqwest::cookie::CookieStore>,
    clients: tokio::sync::Mutex<crate::net::ClientCache>,
    /// HTTP/3 clients, keyed like `clients` (each pools its own QUIC connections).
    h3_clients: tokio::sync::Mutex<crate::net::ClientCache<Arc<crate::net::h3::H3Client>>>,
    /// Origins that advertised `Alt-Svc: h3`: (host, port) to (UDP port, expiry). In memory only.
    alt_svc: Mutex<std::collections::HashMap<(String, u16), (u16, Instant)>>,
    /// Origins whose advertised HTTP/3 failed to connect: not retried (nor re-learned from
    /// `Alt-Svc`) until the instant passes.
    h3_broken: Mutex<std::collections::HashMap<(String, u16), Instant>>,
    network: Mutex<Arc<NetworkSettings>>,
    base_dir: Mutex<PathBuf>,
    max_response_bytes: std::sync::atomic::AtomicU64,
    connect_timeout_ms: std::sync::atomic::AtomicU64,
    default_timeout: Option<Duration>,
    user_agent: String,
    /// Client-wide resolve-time address policy (see [`HttpClient::with_address_filter`]).
    address_filter: Mutex<Option<Arc<dyn crate::net::AddressFilter>>>,
    host_override: Mutex<Option<crate::net::HostOverride>>,
    /// The active environment's `[hosts]` aliases. Each distinct set gets its own client and
    /// connection pool (the fingerprint is part of the client cache key). Shared with forks.
    aliases: Arc<std::sync::RwLock<rigel_model::hosts::HostAliases>>,
    /// Loaded PAC scripts by source (and file stamp).
    pacs: tokio::sync::Mutex<std::collections::HashMap<String, Arc<crate::net::pac::Pac>>>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(None)
    }
}

impl HttpClient {
    pub fn new(default_timeout: Option<Duration>) -> Self {
        Self::with_cookie_store(default_timeout, Arc::new(reqwest::cookie::Jar::default()))
    }

    /// A client whose requests share the given cookie store (e.g. an editable app jar).
    pub fn with_cookie_store(
        default_timeout: Option<Duration>,
        jar: Arc<dyn reqwest::cookie::CookieStore>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                jar,
                clients: tokio::sync::Mutex::new(crate::net::ClientCache::default()),
                h3_clients: tokio::sync::Mutex::default(),
                alt_svc: Mutex::default(),
                h3_broken: Mutex::default(),
                network: Mutex::new(Arc::new(NetworkSettings::default())),
                base_dir: Mutex::new(PathBuf::from(".")),
                max_response_bytes: std::sync::atomic::AtomicU64::new(DEFAULT_MAX_RESPONSE_BYTES),
                connect_timeout_ms: std::sync::atomic::AtomicU64::new(
                    DEFAULT_CONNECT_TIMEOUT.as_millis() as u64,
                ),
                default_timeout,
                user_agent: format!("Rigel/{}", env!("CARGO_PKG_VERSION")),
                address_filter: Mutex::new(None),
                host_override: Mutex::new(None),
                aliases: Arc::default(),
                pacs: tokio::sync::Mutex::default(),
            }),
        }
    }

    /// A sibling client with the same settings and cookie jar but its own
    /// connection pools. Load workers use one each so no pool or client cache
    /// is shared between threads.
    pub fn fork(&self) -> Self {
        let i = &self.inner;
        Self {
            inner: Arc::new(Inner {
                jar: i.jar.clone(),
                clients: tokio::sync::Mutex::new(crate::net::ClientCache::default()),
                h3_clients: tokio::sync::Mutex::default(),
                alt_svc: Mutex::default(),
                h3_broken: Mutex::default(),
                network: Mutex::new(i.network.lock().unwrap_or_else(|e| e.into_inner()).clone()),
                base_dir: Mutex::new(i.base_dir.lock().unwrap_or_else(|e| e.into_inner()).clone()),
                max_response_bytes: std::sync::atomic::AtomicU64::new(
                    i.max_response_bytes
                        .load(std::sync::atomic::Ordering::Relaxed),
                ),
                connect_timeout_ms: std::sync::atomic::AtomicU64::new(
                    i.connect_timeout_ms
                        .load(std::sync::atomic::Ordering::Relaxed),
                ),
                default_timeout: i.default_timeout,
                user_agent: i.user_agent.clone(),
                address_filter: Mutex::new(
                    i.address_filter
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                ),
                host_override: Mutex::new(
                    i.host_override
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                ),
                aliases: i.aliases.clone(),
                pacs: tokio::sync::Mutex::default(),
            }),
        }
    }

    /// Use this environment's `[hosts]` aliases for every host name that follows: a
    /// matching name connects to the mapped address while the URL, the `Host` header and the
    /// TLS server name keep the original name. Empty aliases switch the feature off.
    pub fn set_host_aliases(&self, aliases: rigel_model::hosts::HostAliases) {
        *self
            .inner
            .aliases
            .write()
            .unwrap_or_else(|e| e.into_inner()) = aliases;
    }

    /// Refuse every connection whose resolved (or literal) address `filter`
    /// rejects, on every request this client sends. The checked address is
    /// the one connected to, so DNS rebinding cannot slip past it.
    pub fn with_address_filter(self, filter: Arc<dyn crate::net::AddressFilter>) -> Self {
        *self
            .inner
            .address_filter
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(filter);
        self
    }

    /// Answer these host names from a static table instead of DNS (like
    /// `curl --resolve`); names the table does not know use the system resolver.
    pub fn with_host_override(self, table: crate::net::HostOverride) -> Self {
        *self
            .inner
            .host_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(table);
        self
    }

    /// Set the default proxy/TLS/protocol settings (e.g. from the collection).
    /// A request's own `settings.network` replaces them.
    pub fn set_network(&self, network: NetworkSettings) {
        *self.inner.network.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(network);
    }

    /// Directory that relative CA/certificate/key paths resolve against
    /// (the collection root). Defaults to the current directory.
    pub fn set_base_dir(&self, dir: PathBuf) {
        *self
            .inner
            .base_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = dir;
    }

    /// Cap on the (decoded) response body size; larger bodies fail the
    /// request. Default 512 MiB.
    pub fn set_max_response_bytes(&self, max: u64) {
        self.inner
            .max_response_bytes
            .store(max, std::sync::atomic::Ordering::Relaxed);
    }

    /// TCP connect timeout for clients built from now on. Default 30 s.
    pub fn set_connect_timeout(&self, t: Duration) {
        self.inner
            .connect_timeout_ms
            .store(t.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// The `User-Agent` this client sends unless a request sets its own.
    pub fn user_agent(&self) -> &str {
        &self.inner.user_agent
    }

    /// The cookie jar shared by every request this client sends.
    pub fn cookie_jar(&self) -> &Arc<dyn reqwest::cookie::CookieStore> {
        &self.inner.jar
    }

    /// Store one `Set-Cookie` header value as if `url` had sent it.
    pub fn add_cookie_str(&self, set_cookie: &str, url: &url::Url) {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(set_cookie) {
            self.inner.jar.set_cookies(&mut std::iter::once(&v), url);
        }
    }

    /// The loaded PAC script when `net` selects one.
    async fn pac_for(
        &self,
        net: &NetworkSettings,
    ) -> Result<Option<Arc<crate::net::pac::Pac>>, HttpError> {
        use crate::net::pac::{Pac, Source};
        if net.proxy.mode != rigel_model::ProxyMode::Custom {
            return Ok(None);
        }
        let Some(src) = crate::net::pac::parse_source(&net.proxy.url) else {
            return Ok(None);
        };
        let fail = |m: String| HttpError::Transport(format!("proxy auto-config: {m}"));
        let mut cache = self.inner.pacs.lock().await;
        let (key, path) = match &src {
            Source::Url(u) => (u.clone(), None),
            Source::File(f) => {
                let base = self
                    .inner
                    .base_dir
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let path = crate::net::resolve_path(&base, f);
                let stamp = tokio::fs::metadata(&path)
                    .await
                    .ok()
                    .map(|m| (m.len(), m.modified().ok()));
                (format!("{path:?}{stamp:?}"), Some(path))
            }
        };
        if let Some(p) = cache.get(&key) {
            return Ok(Some(p.clone()));
        }
        let text = match (&src, path) {
            (_, Some(path)) => tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| fail(format!("cannot read {}: {e}", path.display())))?,
            (Source::Url(u), None) => {
                let url = reqwest::Url::parse(u).map_err(|e| fail(format!("bad PAC URL: {e}")))?;
                let direct = NetworkSettings {
                    proxy: rigel_model::ProxySettings {
                        mode: rigel_model::ProxyMode::None,
                        ..Default::default()
                    },
                    ..NetworkSettings::default()
                };
                // The PAC download is not part of the request being timed or filtered.
                let scope = Arc::new(crate::net::timing::Recorder::default());
                crate::net::timing::CURRENT
                    .scope(scope, async {
                        let client = self.client(true, &direct, &url, false).await?;
                        let resp = client
                            .get(url.clone())
                            .timeout(Duration::from_secs(10))
                            .send()
                            .await
                            .map_err(|e| fail(error_chain(&e.without_url())))?;
                        if !resp.status().is_success() {
                            return Err(fail(format!("PAC download returned {}", resp.status())));
                        }
                        let (bytes, _) = read_capped(resp, 1 << 20, &Default::default()).await?;
                        Ok(String::from_utf8_lossy(&bytes).into_owned())
                    })
                    .await?
            }
            (Source::File(_), None) => unreachable!("files always carry a path"),
        };
        let pac = Arc::new(Pac::new(text));
        cache.insert(key, pac.clone());
        Ok(Some(pac))
    }

    async fn client(
        &self,
        verify_tls: bool,
        net: &NetworkSettings,
        url: &reqwest::Url,
        filtered: bool,
    ) -> Result<reqwest::Client, HttpError> {
        let base_dir = self
            .inner
            .base_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let cert = crate::net::select_cert(net, url);
        let mut key = crate::net::cache_key(verify_tls, net, cert, &base_dir).await;
        key.filtered = filtered;
        let aliases = self
            .inner
            .aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        key.aliases = aliases.fingerprint();
        // Held across the build so concurrent misses build once.
        let mut clients = self.inner.clients.lock().await;
        if let Some(c) = clients.get(&key) {
            return Ok(c);
        }
        let host_override = self
            .inner
            .host_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let host_override = Some(alias_override(aliases, host_override));
        let connect_timeout = Duration::from_millis(
            self.inner
                .connect_timeout_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let client = crate::net::build_client(
            self.inner.jar.clone(),
            &self.inner.user_agent,
            verify_tls,
            net,
            cert,
            &base_dir,
            connect_timeout,
            host_override,
        )
        .await
        .map_err(HttpError::Transport)?;
        clients.insert(key, client.clone());
        Ok(client)
    }

    /// The HTTP/3 client for these settings (built once per distinct configuration).
    async fn h3_client(
        &self,
        verify_tls: bool,
        net: &NetworkSettings,
        url: &reqwest::Url,
        filtered: bool,
    ) -> Result<Arc<crate::net::h3::H3Client>, HttpError> {
        let base_dir = self
            .inner
            .base_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let net = crate::net::h3::h3_net(net);
        let cert = crate::net::select_cert(&net, url);
        let mut key = crate::net::cache_key(verify_tls, &net, cert, &base_dir).await;
        key.filtered = filtered;
        let aliases = self
            .inner
            .aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        key.aliases = aliases.fingerprint();
        let mut clients = self.inner.h3_clients.lock().await;
        if let Some(c) = clients.get(&key) {
            return Ok(c);
        }
        let host_override = self
            .inner
            .host_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let connect_timeout = Duration::from_millis(
            self.inner
                .connect_timeout_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let client = crate::net::build_h3_client(
            self.inner.jar.clone(),
            &self.inner.user_agent,
            verify_tls,
            &net,
            cert,
            &base_dir,
            connect_timeout,
            Some(alias_override(aliases, host_override)),
        )
        .await
        .map_err(HttpError::Transport)?;
        let client = Arc::new(client);
        clients.insert(key, client.clone());
        Ok(client)
    }

    /// The UDP port an origin advertised for HTTP/3 (unexpired).
    fn alt_h3_port(&self, url: &reqwest::Url) -> Option<u16> {
        let key = (
            url.host_str()?.to_ascii_lowercase(),
            url.port_or_known_default()?,
        );
        if self.h3_is_broken(&key) {
            return None;
        }
        let mut map = self.inner.alt_svc.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key) {
            Some((port, until)) if *until > Instant::now() => Some(*port),
            Some(_) => {
                map.remove(&key);
                None
            }
            None => None,
        }
    }

    /// The advertised HTTP/3 of this origin did not connect: forget it and do not try (or
    /// learn it again) for [`H3_BROKEN_FOR`].
    fn forget_alt_svc(&self, url: &reqwest::Url) {
        if let (Some(h), Some(p)) = (url.host_str(), url.port_or_known_default()) {
            let key = (h.to_ascii_lowercase(), p);
            self.inner
                .alt_svc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            self.inner
                .h3_broken
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Instant::now() + H3_BROKEN_FOR);
        }
    }

    fn h3_is_broken(&self, key: &(String, u16)) -> bool {
        let mut map = self
            .inner
            .h3_broken
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match map.get(key) {
            Some(until) if *until > Instant::now() => true,
            Some(_) => {
                map.remove(key);
                false
            }
            None => false,
        }
    }

    /// Remember (or forget) what a response's `Alt-Svc` header says about HTTP/3.
    fn learn_alt_svc(&self, url: &reqwest::Url, headers: &reqwest::header::HeaderMap) {
        use crate::net::h3::{AltSvc, parse_alt_svc};
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return;
        };
        if url.scheme() != "https" {
            return;
        }
        let Some(adv) = headers
            .get_all("alt-svc")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|v| parse_alt_svc(v, host))
        else {
            return;
        };
        let key = (host.to_ascii_lowercase(), port);
        if self.h3_is_broken(&key) {
            return;
        }
        let mut map = self.inner.alt_svc.lock().unwrap_or_else(|e| e.into_inner());
        match adv {
            AltSvc::Clear => {
                map.remove(&key);
            }
            AltSvc::H3 { port, max_age } => {
                let now = Instant::now();
                if map.len() >= 256 && !map.contains_key(&key) {
                    map.retain(|_, (_, until)| *until > now);
                    // Still full: drop the entry that expires first.
                    if map.len() >= 256
                        && let Some(oldest) = map
                            .iter()
                            .min_by_key(|(_, (_, until))| *until)
                            .map(|(k, _)| k.clone())
                    {
                        map.remove(&oldest);
                    }
                }
                // `ma` is clamped by the parser; a clock that cannot add it just skips.
                if let Some(until) = now.checked_add(max_age) {
                    map.insert(key, (port, until));
                }
            }
        }
    }

    /// Whether this hop uses HTTP/3: forced, tried because the origin advertised it (`Auto`),
    /// or not at all.
    fn h3_mode(&self, net: &NetworkSettings, url: &reqwest::Url) -> Result<H3Mode, HttpError> {
        use rigel_model::HttpVersion;
        match net.http_version {
            HttpVersion::Http3 => {
                if url.scheme() != "https" {
                    return Err(HttpError::Invalid(
                        "HTTP/3 needs an https:// URL (QUIC is always encrypted)".into(),
                    ));
                }
                if crate::net::proxy_applies(net, url) {
                    return Err(HttpError::Invalid(
                        "HTTP/3 cannot go through a proxy. Turn the proxy off for this \
                         request, or set the HTTP version to Auto."
                            .into(),
                    ));
                }
                Ok(H3Mode::Forced)
            }
            // Only with the proxy explicitly off: QUIC cannot use a proxy, and a system or
            // manual proxy (Fiddler, Charles, a corporate one) must not be silently skipped.
            HttpVersion::Auto
                if url.scheme() == "https" && net.proxy.mode == rigel_model::ProxyMode::None =>
            {
                match self.alt_h3_port(url) {
                    Some(p) => Ok(H3Mode::Try(p)),
                    None => Ok(H3Mode::Off),
                }
            }
            _ => Ok(H3Mode::Off),
        }
    }

    /// One hop over HTTP/3 when the mode says so: `Ok(Some)` is the response, `Ok(None)` means
    /// use TCP (HTTP/3 not wanted here, or `Auto` could not reach the origin over QUIC).
    #[allow(clippy::too_many_arguments)]
    async fn try_h3(
        &self,
        req: &PreparedRequest,
        method: &reqwest::Method,
        url: &reqwest::Url,
        headers: &[Header],
        drop_body: bool,
        hop_net: &NetworkSettings,
        verify_tls: bool,
        filtered: bool,
        transfer: &crate::spool::Transfer,
    ) -> Result<Option<reqwest::Response>, HttpError> {
        let mode = self.h3_mode(hop_net, url)?;
        let (port, budget, forced) = match mode {
            H3Mode::Off => return Ok(None),
            H3Mode::Try(p) => (p, Duration::from_secs(3), false),
            H3Mode::Forced => (
                url.port_or_known_default().unwrap_or(443),
                Duration::MAX,
                true,
            ),
        };
        let h3 = self.h3_client(verify_tls, hop_net, url, filtered).await?;
        let mut h3_headers = headers.to_vec();
        let body = if drop_body {
            crate::net::h3::H3Body::None
        } else {
            match &req.body {
                PreparedBody::None => crate::net::h3::H3Body::None,
                PreparedBody::Bytes(b) => crate::net::h3::H3Body::Bytes(b.clone()),
                PreparedBody::File { path, len } => {
                    set_h3_length(&mut h3_headers, *len);
                    crate::net::h3::H3Body::Stream(
                        vec![crate::multipart::Segment::File(path.clone())],
                        transfer.progress.clone(),
                    )
                }
                PreparedBody::Multipart(parts) => {
                    let user_ct = headers
                        .iter()
                        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
                        .and_then(|h| crate::multipart::boundary_of(&h.value));
                    let boundary = user_ct.unwrap_or_else(crate::multipart::new_boundary);
                    let (segs, len) = crate::multipart::layout(&boundary, parts);
                    h3_headers.retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
                    h3_headers.push(Header {
                        key: "content-type".into(),
                        value: format!("multipart/form-data; boundary={boundary}"),
                    });
                    set_h3_length(&mut h3_headers, len);
                    crate::net::h3::H3Body::Stream(segs, transfer.progress.clone())
                }
            }
        };
        match h3.send(method, url, &h3_headers, body, port, budget).await {
            Ok(r) => {
                // Counted once, and only when h3 carried it (a fallback to TCP counts its own).
                if let (Some(p), PreparedBody::Bytes(b), false) =
                    (&transfer.progress, &req.body, drop_body)
                {
                    p.add_sent(b.len() as u64);
                }
                Ok(Some(r))
            }
            Err(crate::net::h3::H3Error::Connect(_)) if !forced => {
                // Not reachable over QUIC: forget the advertisement and use TCP, as `Auto`
                // allows.
                self.forget_alt_svc(url);
                Ok(None)
            }
            Err(e @ crate::net::h3::H3Error::Invalid(_)) => {
                Err(HttpError::Invalid(e.message().to_owned()))
            }
            Err(e) => Err(HttpError::Transport(e.message().to_owned())),
        }
    }

    pub async fn send(
        &self,
        req: &PreparedRequest,
        settings: &RequestSettings,
    ) -> Result<HttpResponse, HttpError> {
        self.send_hooked(req, settings, &|_, _, _| Ok(())).await
    }

    /// Like [`send`](Self::send), calling `hook(method, url, headers)` before
    /// every network send, redirect hops included (with the headers that hop
    /// will carry). An `Err` aborts the send with that reason.
    pub async fn send_hooked(
        &self,
        req: &PreparedRequest,
        settings: &RequestSettings,
        hook: &HopHook<'_>,
    ) -> Result<HttpResponse, HttpError> {
        self.send_filtered(req, settings, hook, None).await
    }

    /// Like [`send_hooked`](Self::send_hooked), also refusing connections to
    /// addresses `filter` rejects (in addition to the client-wide filter).
    pub async fn send_filtered(
        &self,
        req: &PreparedRequest,
        settings: &RequestSettings,
        hook: &HopHook<'_>,
        filter: Option<Arc<dyn crate::net::AddressFilter>>,
    ) -> Result<HttpResponse, HttpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|_| HttpError::Invalid(format!("invalid method {:?}", req.method)))?;
        let url = reqwest::Url::parse(&req.url)
            .map_err(|e| HttpError::Invalid(format!("invalid URL {:?}: {e}", req.url)))?;
        let default_net = self
            .inner
            .network
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let net = settings.network.as_ref().unwrap_or(&default_net);
        let timeout = settings
            .timeout_ms
            .map(Duration::from_millis)
            .or(self.inner.default_timeout);

        let mut filters: Vec<Arc<dyn crate::net::AddressFilter>> = Vec::new();
        filters.extend(
            self.inner
                .address_filter
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        );
        filters.extend(filter);
        let filtered = !filters.is_empty();
        let recorder = Arc::new(crate::net::timing::Recorder::with_filters(filters));
        let start = Instant::now();
        let rec = recorder.clone();
        let max_bytes = self
            .inner
            .max_response_bytes
            .load(std::sync::atomic::Ordering::Relaxed);
        // A tighter cap for this send only (script-initiated sends, see `BODY_CAP`).
        let max_bytes = BODY_CAP
            .try_with(|c| *c)
            .map_or(max_bytes, |c| c.min(max_bytes));
        let transfer = crate::spool::current();
        if let Some(p) = &transfer.progress {
            p.set_upload(match &req.body {
                PreparedBody::None => 0,
                PreparedBody::Bytes(b) => b.len() as u64,
                PreparedBody::File { len, .. } => *len,
                PreparedBody::Multipart(parts) => parts.iter().map(PreparedPart::size).sum(),
            });
        }
        let fut = crate::net::timing::CURRENT.scope(rec, async {
            let mut method = method;
            let mut url = url;
            let mut headers = req.headers.clone();
            let mut drop_body = false;
            let mut hops = 0usize;
            let resp = loop {
                // Per-hop client: the mTLS identity is chosen for this hop's
                // host only, so it is never offered to a foreign redirect target.
                hook(method.as_str(), url.as_str(), &headers)
                    .map_err(|e| HttpError::Invalid(format!("blocked by send policy: {e}")))?;
                // IP-literal hosts never reach the resolver: check them here.
                let literal = match url.host() {
                    Some(url::Host::Ipv4(ip)) => Some(std::net::IpAddr::V4(ip)),
                    Some(url::Host::Ipv6(ip)) => Some(std::net::IpAddr::V6(ip)),
                    _ => None,
                };
                if let Some(ip) = literal {
                    recorder.check_addr(&ip.to_string(), ip).map_err(|e| {
                        HttpError::Invalid(format!("blocked by address policy: {e}"))
                    })?;
                }
                let pac = self.pac_for(net).await?;
                let pac_list =
                    match &pac {
                        Some(p) => Some(p.candidates(&url).await.map_err(|e| {
                            HttpError::Transport(format!("proxy auto-config: {e}"))
                        })?),
                        None => None,
                    };
                let mut tried: Vec<String> = Vec::new();
                let resp = loop {
                    // With a PAC file, each attempt uses the next entry of its answer.
                    let (hop_net, pick) = match (&pac, &pac_list) {
                        (Some(p), Some(list)) => {
                            let Some(c) = p.pick(list, &tried) else {
                                return Err(HttpError::Transport(
                                    "every entry returned by the PAC file failed to connect".into(),
                                ));
                            };
                            (
                                std::borrow::Cow::Owned(crate::net::with_candidate(net, &c)),
                                Some(c),
                            )
                        }
                        _ => (std::borrow::Cow::Borrowed(net), None),
                    };
                    // Boxed: keeps the HTTP/3 state machine off the (small) stack of load workers.
                    if let Some(r) = Box::pin(self.try_h3(
                        req,
                        &method,
                        &url,
                        &headers,
                        drop_body,
                        &hop_net,
                        settings.verify_tls,
                        filtered,
                        &transfer,
                    ))
                    .await?
                    {
                        break r;
                    }
                    let client = self
                        .client(settings.verify_tls, &hop_net, &url, filtered)
                        .await?;
                    let mut builder = client.request(method.clone(), url.clone());
                    for h in &headers {
                        builder = builder.header(h.key.as_str(), h.value.as_str());
                    }
                    if !drop_body {
                        builder = match &req.body {
                            PreparedBody::None => builder,
                            PreparedBody::Bytes(b) => {
                                if let Some(p) = &transfer.progress {
                                    p.add_sent(b.len() as u64);
                                }
                                builder.body(b.clone())
                            }
                            PreparedBody::File { path, len } => builder
                                .header(reqwest::header::CONTENT_LENGTH, *len)
                                .body(crate::multipart::file_body(path.clone())),
                            PreparedBody::Multipart(parts) => {
                                let user_ct = headers
                                    .iter()
                                    .find(|h| h.key.eq_ignore_ascii_case("content-type"))
                                    .and_then(|h| crate::multipart::boundary_of(&h.value));
                                let boundary =
                                    user_ct.unwrap_or_else(crate::multipart::new_boundary);
                                let (segs, len) = crate::multipart::layout(&boundary, parts);
                                builder
                                    .header(
                                        reqwest::header::CONTENT_TYPE,
                                        format!("multipart/form-data; boundary={boundary}"),
                                    )
                                    .header(reqwest::header::CONTENT_LENGTH, len)
                                    .body(crate::multipart::body(segs))
                            }
                        };
                    }
                    match builder.send().await {
                        Ok(r) => break r,
                        Err(e) => match (&pac, pick) {
                            (Some(p), Some(c)) if e.is_connect() => {
                                p.mark_dead(&c);
                                tried.push(c.key());
                            }
                            _ => return Err(transport(e)),
                        },
                    }
                };
                if net.http_version == rigel_model::HttpVersion::Auto {
                    self.learn_alt_svc(&url, resp.headers());
                }
                let status = resp.status();
                let location = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok());
                let next = match (
                    settings.follow_redirects && status.is_redirection(),
                    location,
                ) {
                    (true, Some(loc)) if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) => {
                        Some(
                            url.join(loc).map_err(|e| {
                                HttpError::Transport(format!("invalid redirect: {e}"))
                            })?,
                        )
                    }
                    _ => None,
                };
                let Some(next) = next else { break resp };
                hops += 1;
                if hops > MAX_REDIRECTS {
                    return Err(HttpError::Transport("too many redirects".into()));
                }
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(HttpError::Transport(format!(
                        "redirect to unsupported scheme {}",
                        next.scheme()
                    )));
                }
                if !same_origin(&url, &next) {
                    let had_credentials = !url.username().is_empty()
                        || headers.iter().any(|h| is_credential_header(&h.key));
                    if url.scheme() == "https" && next.scheme() == "http" && had_credentials {
                        return Err(HttpError::Transport(
                            "refusing to follow a redirect from https to http while \
                             credentials are attached"
                                .into(),
                        ));
                    }
                    headers.retain(|h| !is_credential_header(&h.key));
                }
                let s = status.as_u16();
                if (s == 303 && method != reqwest::Method::HEAD)
                    || (matches!(s, 301 | 302) && method == reqwest::Method::POST)
                {
                    method = reqwest::Method::GET;
                    drop_body = true;
                    headers.retain(|h| {
                        ![
                            "content-type",
                            "content-length",
                            "content-encoding",
                            "transfer-encoding",
                        ]
                        .iter()
                        .any(|n| h.key.eq_ignore_ascii_case(n))
                    });
                }
                url = next;
            };
            let headers_d = start.elapsed();
            let headers_ms = headers_d.as_millis() as u64;
            let status = resp.status();
            let http_version = crate::netlog::http_version(&format!("{:?}", resp.version()));
            let final_url = url.to_string();
            let resp_headers: Vec<Header> = resp
                .headers()
                .iter()
                .map(|(k, v)| Header {
                    key: k.as_str().to_owned(),
                    value: String::from_utf8_lossy(v.as_bytes()).into_owned(),
                })
                .collect();
            if let Some(p) = &transfer.progress {
                p.set_head(status.as_u16(), &resp_headers, resp.content_length());
            }
            let (body, spool) = read_capped(resp, max_bytes, &transfer).await?;
            let total = start.elapsed();
            let ph = recorder.phases();
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let connect = ph.dns + ph.tcp + ph.tls;
            Ok::<_, HttpError>(HttpResponse {
                status: status.as_u16(),
                status_text: status.canonical_reason().unwrap_or("").to_owned(),
                http_version,
                final_url,
                headers: resp_headers,
                body,
                spool,
                request: None,
                timing: Timing {
                    headers_ms,
                    total_ms: total.as_millis() as u64,
                    total_us: total.as_micros() as u64,
                    dns_ms: ms(ph.dns),
                    connect_ms: ms(ph.tcp),
                    tls_ms: ms(ph.tls),
                    ttfb_ms: ms(headers_d.saturating_sub(connect)),
                    download_ms: ms(total.saturating_sub(headers_d)),
                    connection_reused: ph.reused,
                },
            })
        });

        match timeout {
            Some(t) => tokio::time::timeout(t, fut)
                .await
                .map_err(|_| HttpError::Timeout(t.as_millis() as u64))?,
            None => fut.await,
        }
    }
}

/// How long an origin whose advertised HTTP/3 failed to connect is left on TCP.
const H3_BROKEN_FOR: Duration = Duration::from_secs(300);

/// How one hop uses HTTP/3.
enum H3Mode {
    /// TCP only (HTTP/1.1 or HTTP/2).
    Off,
    /// The user forced HTTP/3: QUIC or an error.
    Forced,
    /// `Auto` and the origin advertised h3 on this UDP port: try it, fall back to TCP.
    Try(u16),
}

/// Set `Content-Length` for a streamed HTTP/3 upload.
fn set_h3_length(headers: &mut Vec<Header>, len: u64) {
    headers.retain(|h| !h.key.eq_ignore_ascii_case("content-length"));
    headers.push(Header {
        key: "content-length".into(),
        value: len.to_string(),
    });
}

/// Callback run before each network send: `(method, url, headers)`.
pub type HopHook<'a> = dyn Fn(&str, &str, &[Header]) -> Result<(), String> + Sync + 'a;

tokio::task_local! {
    /// Response-body cap that applies to every send made inside its scope, on top of the
    /// client-wide limit (the smaller wins).
    pub(crate) static BODY_CAP: u64;
}

/// Default cap on a response body.
const DEFAULT_MAX_RESPONSE_BYTES: u64 = 512 * 1024 * 1024;
/// Default TCP connect timeout.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Redirects followed before giving up.
const MAX_REDIRECTS: usize = 10;

/// `without_url`: the URL may carry query credentials (API key, JWT, OAuth 1.0).
fn transport(e: reqwest::Error) -> HttpError {
    HttpError::Transport(error_chain(&e.without_url()))
}

/// Stream the body, failing as soon as it exceeds `max` bytes. With a spool
/// in `t`, a body past its threshold goes to a file as it arrives and only its
/// first page stays in memory; with progress, received bytes and the first
/// page are published.
async fn read_capped(
    mut resp: reqwest::Response,
    max: u64,
    t: &crate::spool::Transfer,
) -> Result<(Bytes, Option<Arc<crate::spool::SpooledBody>>), HttpError> {
    use crate::spool::PREVIEW_BYTES;
    let too_big = || HttpError::Transport(format!("response body exceeds the {max} byte limit"));
    let spool_err =
        |e: std::io::Error| HttpError::Transport(format!("cannot write the response body: {e}"));
    let len = resp.content_length();
    if len.is_some_and(|n| n > max) {
        return Err(too_big());
    }
    let threshold = t.spool.as_ref().map(|s| s.threshold);
    // A known length is reserved up front: growing by doubling would briefly
    // hold 1.5x the body and leave up to 2x capacity behind (a 200 MB body
    // peaked at ~384 MB). Untouched capacity is never committed, so a server
    // that announces more than it sends costs address space, not memory.
    // A body that will be spooled only reserves its first page.
    let reserve = match (len, threshold) {
        (Some(n), Some(th)) if n > th => PREVIEW_BYTES as u64,
        (n, _) => n.unwrap_or(0).min(max),
    };
    let mut buf = bytes::BytesMut::with_capacity(reserve as usize);
    let mut file: Option<crate::spool::Writer> = None;
    let mut total = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(transport)? {
        total += chunk.len() as u64;
        if total > max {
            return Err(too_big());
        }
        if let Some(w) = file.as_mut() {
            w.write(&chunk).await.map_err(spool_err)?;
            if buf.len() < PREVIEW_BYTES {
                let take = (PREVIEW_BYTES - buf.len()).min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
            }
        } else {
            buf.extend_from_slice(&chunk);
            if let (Some(th), Some(sp)) = (threshold, t.spool.as_ref())
                && total > th
            {
                let w = crate::spool::Writer::start(&sp.dir, &buf)
                    .await
                    .map_err(spool_err)?;
                file = Some(w);
                // A fresh buffer: truncating would keep the large allocation.
                buf = bytes::BytesMut::from(&buf[..PREVIEW_BYTES.min(buf.len())]);
            }
        }
        if let Some(p) = &t.progress {
            let first_growing = total as usize - chunk.len() < PREVIEW_BYTES;
            p.add_received(chunk.len() as u64, first_growing.then_some(&buf[..]));
        }
    }
    match file {
        Some(w) => {
            debug_assert_eq!(w.size(), total);
            let spooled = w.finish().await.map_err(spool_err)?;
            Ok((buf.freeze(), Some(spooled)))
        }
        None => Ok((buf.freeze(), None)),
    }
}

fn same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Headers that carry credentials (added by auth or by the user): these are
/// never forwarded to a different origin on redirect.
fn is_credential_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("x-amz-")
        || [
            "auth",
            "token",
            "key",
            "secret",
            "password",
            "passwd",
            "signature",
            "credential",
            "session",
            "cookie",
        ]
        .iter()
        .any(|w| n.contains(w))
}

/// Flatten an error and its sources into one readable line.
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let s_msg = s.to_string();
        if !msg.contains(&s_msg) {
            msg.push_str(": ");
            msg.push_str(&s_msg);
        }
        src = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{KeyValue, MultipartPart};

    fn vars() -> VariableScopes {
        let mut v = VariableScopes::default();
        v.environment
            .insert("base".into(), "https://api.example.com".into());
        v.environment.insert("token".into(), "t0k".into());
        v.environment.insert("name".into(), "Ada Lovelace".into());
        v
    }

    async fn prep(req: &Request, auth: &Auth) -> PreparedRequest {
        prepare(req, &script_view(req), auth, &vars(), Path::new("."), false)
            .await
            .unwrap()
            .0
    }

    #[tokio::test]
    async fn upload_paths_saved_on_windows_resolve_everywhere_and_stay_inside() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("files")).unwrap();
        std::fs::write(d.path().join("files").join("a.txt"), "x").unwrap();
        let p = resolve_upload(d.path(), r"files\a.txt", false, &AllowedFiles::default())
            .await
            .unwrap();
        assert!(
            p.ends_with(Path::new("files").join("a.txt")),
            "{}",
            p.display()
        );
        let p2 = resolve_upload(d.path(), "files/a.txt", false, &AllowedFiles::default())
            .await
            .unwrap();
        assert_eq!(p, p2);
        for bad in [
            r"..\secret.txt",
            r"files\..\..\x",
            "../x",
            r"C:\Windows\win.ini",
        ] {
            assert!(
                resolve_upload(d.path(), bad, false, &AllowedFiles::default())
                    .await
                    .is_err(),
                "{bad} was allowed"
            );
        }
    }

    #[tokio::test]
    async fn url_params_headers_and_bearer() {
        let mut r = Request::new("x", "get", "{{base}}/users");
        r.params = vec![
            KeyValue::new("q", "{{name}}"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("off", "1")
            },
        ];
        r.headers = vec![KeyValue::new("X-Trace", "1")];
        let p = prep(
            &r,
            &Auth::Bearer {
                token: "{{token}}".into(),
            },
        )
        .await;
        assert_eq!(p.method, "GET");
        assert_eq!(p.url, "https://api.example.com/users?q=Ada Lovelace");
        assert_eq!(
            p.headers,
            vec![
                Header {
                    key: "X-Trace".into(),
                    value: "1".into()
                },
                Header {
                    key: "Authorization".into(),
                    value: "Bearer t0k".into()
                },
            ]
        );
    }

    #[tokio::test]
    async fn explicit_header_beats_auth_and_api_key_in_query() {
        let mut r = Request::new("x", "GET", "example.com/a?x=1");
        r.headers = vec![KeyValue::new("authorization", "Custom")];
        let p = prep(
            &r,
            &Auth::Basic {
                username: "u".into(),
                password: "p".into(),
            },
        )
        .await;
        assert_eq!(p.headers.len(), 1);
        assert_eq!(p.url, "http://example.com/a?x=1");

        let p = prep(
            &Request::new("x", "GET", "{{base}}"),
            &Auth::ApiKey {
                key: "api key".into(),
                value: "{{token}}".into(),
                location: ApiKeyLocation::Query,
            },
        )
        .await;
        assert_eq!(p.url, "https://api.example.com?api+key=t0k");
    }

    #[tokio::test]
    async fn bodies() {
        let mut r = Request::new("x", "POST", "{{base}}");
        r.body = Body::Json {
            text: r#"{"name": "{{name}}"}"#.into(),
        };
        let p = prep(&r, &Auth::None).await;
        assert_eq!(
            p.body,
            PreparedBody::Bytes(Bytes::from_static(br#"{"name": "Ada Lovelace"}"#))
        );
        assert!(p.headers.iter().any(|h| h.value == "application/json"));

        r.body = Body::FormUrlencoded {
            fields: vec![KeyValue::new("n", "{{name}}"), KeyValue::new("a&b", "c=d")],
        };
        assert_eq!(
            prep(&r, &Auth::None).await.body,
            PreparedBody::Bytes(Bytes::from_static(b"n=Ada+Lovelace&a%26b=c%3Dd"))
        );

        r.body = Body::Graphql {
            query: "{ me { id } }".into(),
            variables: Some(r#"{"n": "{{name}}"}"#.into()),
        };
        let PreparedBody::Bytes(b) = prep(&r, &Auth::None).await.body else {
            panic!()
        };
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["variables"]["n"], "Ada Lovelace");

        r.body = Body::Multipart {
            parts: vec![MultipartPart::text("k", "{{token}}")],
        };
        assert_eq!(
            prep(&r, &Auth::None).await.body,
            PreparedBody::Multipart(vec![PreparedPart {
                key: "k".into(),
                value: Bytes::from_static(b"t0k"),
                ..PreparedPart::default()
            }])
        );
    }

    #[tokio::test]
    async fn script_modified_body_wins() {
        let mut r = Request::new("x", "POST", "{{base}}");
        r.body = Body::Json { text: "{}".into() };
        let mut view = script_view(&r);
        view.body = Some(r#"{"changed": "{{token}}"}"#.into());
        let p = prepare(&r, &view, &Auth::None, &vars(), Path::new("."), false)
            .await
            .unwrap()
            .0;
        assert_eq!(
            p.body,
            PreparedBody::Bytes(Bytes::from_static(br#"{"changed": "t0k"}"#))
        );
    }

    async fn prep_files(
        dir: &Path,
        body: Body,
        allow: bool,
    ) -> Result<(PreparedRequest, String), HttpError> {
        let mut r = Request::new("x", "POST", "http://h");
        r.body = body;
        prepare(&r, &script_view(&r), &Auth::None, &vars(), dir, allow).await
    }

    fn multipart_file(f: &str) -> Body {
        Body::Multipart {
            parts: vec![MultipartPart::file("f", f)],
        }
    }

    #[tokio::test]
    async fn upload_path_traversal_rejected() {
        let outer = tempfile::tempdir().unwrap();
        let base = outer.path().join("coll");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("ok.txt"), "fine").unwrap();
        std::fs::write(outer.path().join("secret.txt"), "nope").unwrap();

        // inside: ok
        let (p, _) = prep_files(&base, multipart_file("ok.txt"), false)
            .await
            .unwrap();
        let PreparedBody::Multipart(parts) = p.body else {
            panic!()
        };
        assert_eq!(parts[0].len, 4);
        assert_eq!(parts[0].file_name.as_deref(), Some("ok.txt"));

        // parent traversal, absolute path, binary body: all rejected
        let abs = outer
            .path()
            .join("secret.txt")
            .to_string_lossy()
            .into_owned();
        for f in ["../secret.txt", abs.as_str()] {
            let e = prep_files(&base, multipart_file(f), false)
                .await
                .unwrap_err();
            assert!(matches!(e, HttpError::Invalid(_)), "{f}");
            let e = prep_files(
                &base,
                Body::Binary {
                    path: f.into(),
                    content_type: None,
                },
                false,
            )
            .await
            .unwrap_err();
            assert!(matches!(e, HttpError::Invalid(_)), "{f}");
        }

        // override allows it
        let (p, _) = prep_files(
            &base,
            Body::Binary {
                path: abs,
                content_type: None,
            },
            true,
        )
        .await
        .unwrap();
        assert!(matches!(p.body, PreparedBody::File { len: 4, .. }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_symlink_escape_rejected() {
        let outer = tempfile::tempdir().unwrap();
        let base = outer.path().join("coll");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(outer.path().join("secret.txt"), "nope").unwrap();
        std::os::unix::fs::symlink(outer.path().join("secret.txt"), base.join("link")).unwrap();
        let e = prep_files(
            &base,
            Body::Binary {
                path: "link".into(),
                content_type: None,
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(e, HttpError::Invalid(_)));
    }

    #[tokio::test]
    async fn display_url_excludes_query_api_key() {
        let r = Request::new("x", "GET", "{{base}}/a");
        let (p, display) = prepare(
            &r,
            &script_view(&r),
            &Auth::ApiKey {
                key: "k".into(),
                value: "{{token}}".into(),
                location: ApiKeyLocation::Query,
            },
            &vars(),
            Path::new("."),
            false,
        )
        .await
        .unwrap();
        assert!(p.url.contains("t0k"));
        assert_eq!(display, "https://api.example.com/a");
    }

    fn alt_headers(v: &str) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("alt-svc", v.parse().unwrap());
        h
    }

    #[test]
    fn alt_svc_with_a_huge_max_age_neither_panics_nor_overflows() {
        let c = HttpClient::default();
        let url = reqwest::Url::parse("https://a.test/").unwrap();
        c.learn_alt_svc(&url, &alt_headers("h3=\":443\"; ma=18446744073709551615"));
        assert_eq!(c.alt_h3_port(&url), Some(443));
    }

    #[test]
    fn a_failed_h3_dial_is_remembered_and_not_relearned() {
        let c = HttpClient::default();
        let url = reqwest::Url::parse("https://a.test/").unwrap();
        let adv = alt_headers("h3=\":8443\"");
        c.learn_alt_svc(&url, &adv);
        assert_eq!(c.alt_h3_port(&url), Some(8443));
        c.forget_alt_svc(&url);
        assert_eq!(c.alt_h3_port(&url), None);
        c.learn_alt_svc(&url, &adv);
        assert_eq!(c.alt_h3_port(&url), None, "not re-learned while broken");
        // Another origin is unaffected.
        let other = reqwest::Url::parse("https://b.test/").unwrap();
        c.learn_alt_svc(&other, &adv);
        assert_eq!(c.alt_h3_port(&other), Some(8443));
    }

    #[test]
    fn a_full_alt_svc_map_evicts_the_entry_that_expires_first() {
        let c = HttpClient::default();
        for i in 0..256 {
            let u = reqwest::Url::parse(&format!("https://h{i}.test/")).unwrap();
            c.learn_alt_svc(&u, &alt_headers(&format!("h3=\":443\"; ma={}", 1000 + i)));
        }
        let new = reqwest::Url::parse("https://new.test/").unwrap();
        c.learn_alt_svc(&new, &alt_headers("h3=\":443\"; ma=5000"));
        assert_eq!(c.alt_h3_port(&new), Some(443));
        let first = reqwest::Url::parse("https://h0.test/").unwrap();
        assert_eq!(c.alt_h3_port(&first), None);
        let second = reqwest::Url::parse("https://h1.test/").unwrap();
        assert_eq!(c.alt_h3_port(&second), Some(443));
    }

    #[test]
    fn auto_uses_an_advertised_h3_only_when_the_proxy_is_explicitly_off() {
        use rigel_model::{HttpVersion, ProxyMode, ProxySettings};
        let c = HttpClient::default();
        let url = reqwest::Url::parse("https://a.test/").unwrap();
        c.learn_alt_svc(&url, &alt_headers("h3=\":443\""));
        let net = |mode| NetworkSettings {
            proxy: ProxySettings {
                mode,
                url: "http://proxy.local:3128".into(),
                ..ProxySettings::default()
            },
            http_version: HttpVersion::Auto,
            ..NetworkSettings::default()
        };
        assert!(matches!(
            c.h3_mode(&net(ProxyMode::None), &url),
            Ok(H3Mode::Try(443))
        ));
        assert!(matches!(
            c.h3_mode(&net(ProxyMode::System), &url),
            Ok(H3Mode::Off)
        ));
        assert!(matches!(
            c.h3_mode(&net(ProxyMode::Custom), &url),
            Ok(H3Mode::Off)
        ));
        // Forced HTTP/3 with the system proxy mode is the user's choice.
        let mut forced = net(ProxyMode::System);
        forced.http_version = HttpVersion::Http3;
        assert!(matches!(c.h3_mode(&forced, &url), Ok(H3Mode::Forced)));
    }
}
