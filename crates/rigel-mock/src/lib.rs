//! Mock server: serves the saved examples of a collection over HTTP.
//!
//! A request matches an example when the method equals the request's method
//! and the path matches the request's URL path. `:param` and `{{var}}`
//! segments are wildcards; the scheme/host (or a leading `{{base}}`) is
//! ignored. An example may additionally require query parameters
//! (`match_query`) and headers (`match_headers`) and delay its reply
//! (`delay_ms`). Anything else gets a `404` with a JSON hint listing near
//! matches.
//!
//! When several examples match equally well, a success (2xx) example wins,
//! then the one declared first. Clients pick another one with
//! `Prefer: code=404` and/or `Prefer: example=<name>` (as Prism does), or
//! `x-rigel-example: <name>`.
//!
//! [`source`] loads a mock straight from a file: OpenAPI, Postman, HAR or a
//! Rigel collection directory.
//! With a [`RequestValidator`] set, requests that break the API contract get
//! a `400 application/problem+json` instead (see [`validate`]).
//!
//! [`record`] fills a collection with examples recorded from the real API.

pub mod record;
mod service;
pub mod source;
mod traffic;
pub mod validate;

pub use service::MockHandler;
pub use traffic::{Call, Expect, Fault, FaultRule, Outcome, Times, Traffic, path_matches};
pub use validate::RequestValidator;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use rigel_model::{Collection, Example, Item};
use serde_json::json;

/// Errors starting the mock server.
#[derive(Debug, thiserror::Error)]
pub enum MockError {
    /// Binding or serving failed.
    #[error("mock server: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Lit(String),
    Wild,
}

#[derive(Debug)]
struct Route {
    method: String,
    segs: Vec<Seg>,
    display_path: String,
    request_name: String,
    example: Example,
    body: Vec<u8>,
}

/// One served route, for listings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteInfo {
    /// Upper-case method.
    pub method: String,
    /// Path with `:param` segments.
    pub path: String,
    /// Name of the request the example belongs to.
    pub request: String,
    /// Example name.
    pub example: String,
    /// Status the example answers with.
    pub status: u16,
    /// Delay before answering, in milliseconds.
    pub delay_ms: Option<u64>,
}

/// A compiled set of routes built from a collection's examples.
#[derive(Debug)]
pub struct Mock {
    routes: Vec<Route>,
    traffic: Arc<Traffic>,
    validator: Option<RequestValidator>,
}

/// The path part of a request URL: scheme/host/`{{base}}` and query removed.
fn url_path(url: &str) -> String {
    let mut rest = url;
    if let Some((_, after)) = rest.split_once("://") {
        rest = after.find('/').map_or("", |i| &after[i..]);
    } else if rest.starts_with("{{") {
        // A leading variable stands for the base URL.
        rest = rest.find("}}").map_or(rest, |i| &rest[i + 2..]);
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    format!("/{}", rest.trim_matches('/'))
}

fn segments(path: &str) -> Vec<Seg> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            // `:id`, `{{var}}` and OpenAPI-style `{id}` segments match any segment.
            if s.starts_with(':') || s.contains("{{") || (s.starts_with('{') && s.ends_with('}')) {
                Seg::Wild
            } else {
                Seg::Lit(s.to_owned())
            }
        })
        .collect()
}

fn seg_match(segs: &[Seg], path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    parts.len() == segs.len()
        && segs.iter().zip(&parts).all(|(s, p)| match s {
            Seg::Wild => true,
            Seg::Lit(l) => l == p,
        })
}

fn query_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|s| !s.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

impl Mock {
    /// Build routes from every example in `collection`; `root` resolves `body_file`s.
    pub fn new(collection: &Collection, root: &Path) -> Self {
        let mut routes = Vec::new();
        collect(&collection.root.items, root, &mut routes);
        Self {
            routes,
            traffic: Arc::new(Traffic::default()),
            validator: None,
        }
    }

    /// Reject requests that break `validator`'s contract with `400` problem details.
    pub fn with_validator(mut self, validator: RequestValidator) -> Self {
        self.validator = Some(validator);
        self
    }

    /// True when incoming requests are validated against a spec.
    pub fn validates(&self) -> bool {
        self.validator.is_some()
    }

    /// Shared call log and fault rules; keep it to verify calls after `router`/`serve`.
    pub fn traffic(&self) -> Arc<Traffic> {
        self.traffic.clone()
    }

    /// Method, path and request/example names of every route, for display.
    pub fn routes(&self) -> Vec<RouteInfo> {
        self.routes
            .iter()
            .map(|r| RouteInfo {
                method: r.method.clone(),
                path: r.display_path.clone(),
                request: r.request_name.clone(),
                example: r.example.name.clone(),
                status: r.example.status,
                delay_ms: r.example.delay_ms,
            })
            .collect()
    }

    /// Number of routes (examples) served.
    pub fn len(&self) -> usize {
        self.routes.len()
    }

    /// True when the collection has no examples.
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    fn find(&self, method: &str, path: &str, query: &str, headers: &HeaderMap) -> Option<&Route> {
        let q = query_pairs(query);
        let prefer = Prefer::from_headers(headers);
        let mut candidates: Vec<(usize, &Route)> = self
            .routes
            .iter()
            .enumerate()
            .filter(|(_, r)| r.method.eq_ignore_ascii_case(method) && seg_match(&r.segs, path))
            .filter(|(_, r)| prefer.code.is_none_or(|c| r.example.status == c))
            .collect();
        if let Some(n) = prefer.example.as_deref() {
            let exact: Vec<_> = candidates
                .iter()
                .copied()
                .filter(|(_, r)| r.example.name == n)
                .collect();
            candidates = if exact.is_empty() {
                // `example=empty` also names `200 empty` (OpenAPI examples are
                // named `<status> <key>`) when only one example has that key.
                let bare: Vec<_> = candidates
                    .iter()
                    .copied()
                    .filter(|(_, r)| bare_key(&r.example.name, r.example.status) == Some(n))
                    .collect();
                if bare.len() == 1 { bare } else { vec![] }
            } else {
                exact
            };
        }
        candidates
            .into_iter()
            .filter(|(_, r)| {
                r.example
                    .match_query
                    .iter()
                    .filter(|m| m.enabled)
                    .all(|m| q.iter().any(|(k, v)| *k == m.key && *v == m.value))
            })
            .filter(|(_, r)| {
                r.example
                    .match_headers
                    .iter()
                    .filter(|m| m.enabled)
                    .all(|m| {
                        headers
                            .get_all(m.key.as_str())
                            .iter()
                            .any(|v| v.to_str().is_ok_and(|v| v == m.value))
                    })
            })
            // Most specific wins: more matchers, then more literal segments,
            // then a success example, then the one declared first.
            .max_by_key(|(i, r)| {
                (
                    r.example.match_query.len() + r.example.match_headers.len(),
                    r.segs.iter().filter(|s| matches!(s, Seg::Lit(_))).count(),
                    (200..300).contains(&r.example.status),
                    std::cmp::Reverse(*i),
                )
            })
            .map(|(_, r)| r)
    }

    fn near(&self, method: &str, path: &str) -> Vec<serde_json::Value> {
        let n = path.split('/').filter(|s| !s.is_empty()).count();
        self.routes
            .iter()
            .filter(|r| {
                seg_match(&r.segs, path)
                    || (r.method.eq_ignore_ascii_case(method) && r.segs.len() == n)
            })
            .take(10)
            .map(|r| {
                json!({
                    "method": r.method,
                    "path": r.display_path,
                    "request": r.request_name,
                    "example": r.example.name,
                })
            })
            .collect()
    }

    /// An axum router serving this mock.
    pub fn router(self) -> Router {
        Router::new().fallback(handle).with_state(Arc::new(self))
    }
}

/// `key` of an example named `<status> <key>`.
fn bare_key(name: &str, status: u16) -> Option<&str> {
    let (code, key) = name.split_once(' ')?;
    (code.parse::<u16>().ok() == Some(status)).then_some(key.trim())
}

/// The `Prefer` request header's `code=` and `example=` preferences.
#[derive(Debug, Default)]
struct Prefer {
    code: Option<u16>,
    example: Option<String>,
}

impl Prefer {
    fn from_headers(headers: &HeaderMap) -> Self {
        let mut p = Prefer::default();
        for v in headers
            .get_all("prefer")
            .iter()
            .filter_map(|v| v.to_str().ok())
        {
            for part in v.split([',', ';']) {
                let Some((k, val)) = part.split_once('=') else {
                    continue;
                };
                let val = val.trim().trim_matches('"');
                match k.trim().to_ascii_lowercase().as_str() {
                    "code" => p.code = val.parse().ok(),
                    "example" => p.example = Some(val.to_owned()),
                    _ => {}
                }
            }
        }
        // `x-rigel-example: <name>` wins over `Prefer: example=`.
        if let Some(v) = headers
            .get("x-rigel-example")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            p.example = Some(v.to_owned());
        }
        p
    }
}

fn collect(items: &[Item], root: &Path, out: &mut Vec<Route>) {
    for item in items {
        match item {
            Item::Folder(f) => collect(&f.items, root, out),
            Item::Request(r) => {
                let req = &r.request;
                let display_path = url_path(&req.url);
                for e in &req.examples {
                    let body = match &e.body_file {
                        Some(f) => read_body_file(root, f),
                        None => e.body.clone().into_bytes(),
                    };
                    out.push(Route {
                        method: req.method.to_uppercase(),
                        segs: segments(&display_path),
                        display_path: display_path.clone(),
                        request_name: req.name.clone(),
                        example: e.clone(),
                        body,
                    });
                }
            }
        }
    }
}

/// Read an example's `body_file`, only from inside the collection `root`: a collection
/// from someone else must not be able to serve `../../.ssh/id_rsa` or `/etc/passwd`.
fn read_body_file(root: &Path, file: &str) -> Vec<u8> {
    let path = root.join(file);
    if !rigel_model::portable::is_within(&path, root) {
        return format!(
            "rigel mock: body_file `{file}` is outside the collection and was not read"
        )
        .into_bytes();
    }
    std::fs::read(&path).unwrap_or_default()
}

async fn handle(
    State(mock): State<Arc<Mock>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri.path();
    let query = uri.query().unwrap_or("");
    let problems = mock
        .validator
        .as_ref()
        .and_then(|v| v.check(method.as_str(), path, query, &headers, &body));
    let (route, fault, (response, status)) = match problems {
        Some(p) => (None, None, (p.response(), 400)),
        None => {
            let route = mock.find(method.as_str(), path, query, &headers);
            let fault = mock.traffic.plan(method.as_str(), path);
            let reply = respond(&mock, route, &fault, method.as_str(), path).await;
            (route, fault, reply)
        }
    };
    let hdrs = headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    mock.traffic.record(
        (method.as_str(), path, query),
        hdrs,
        &body,
        Outcome {
            matched: route.map(|r| format!("{} / {}", r.request_name, r.example.name)),
            status,
            fault: fault.as_ref().map(Fault::label),
        },
    );
    response
}

/// Build the reply for a request, applying `fault`; also returns the status sent.
async fn respond(
    mock: &Mock,
    route: Option<&Route>,
    fault: &Option<Fault>,
    method: &str,
    path: &str,
) -> (Response, u16) {
    if let Some(Fault::Latency(d)) = fault {
        tokio::time::sleep(*d).await;
    }
    match fault {
        Some(Fault::Drop) => {
            // The body stream fails at once, so hyper aborts the connection.
            let body = Body::from_stream(futures_util::stream::once(async {
                Err::<axum::body::Bytes, std::io::Error>(std::io::Error::other(
                    "connection dropped",
                ))
            }));
            return (Response::new(body), 0);
        }
        Some(Fault::Status(s)) => {
            let code = StatusCode::from_u16(*s).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut r = Response::new(Body::empty());
            *r.status_mut() = code;
            return (r, code.as_u16());
        }
        Some(Fault::Garbage) => {
            let junk: Vec<u8> = (0..96u32)
                .map(|i| (i.wrapping_mul(167).wrapping_add(13) & 0xff) as u8)
                .collect();
            let r = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(junk))
                .unwrap_or_default();
            return (r, 200);
        }
        _ => {}
    }
    let Some(route) = route else {
        let body = json!({
            "error": "no mock example matches this request",
            "method": method,
            "path": path,
            "near_matches": mock.near(method, path),
        });
        let r = Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap_or_default();
        return (r, 404);
    };
    if let Some(ms) = route.example.delay_ms {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let status = StatusCode::from_u16(route.example.status).unwrap_or(StatusCode::OK);
    let mut b = Response::builder().status(status);
    let mut has_ct = false;
    for h in route.example.headers.iter().filter(|h| h.enabled) {
        let lower = h.key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-length" | "transfer-encoding" | "connection" | "content-encoding"
        ) {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(h.key.as_bytes()),
            HeaderValue::from_str(&h.value),
        ) {
            has_ct |= lower == "content-type";
            b = b.header(n, v);
        }
    }
    if !has_ct && let Some(ct) = &route.example.content_type {
        b = b.header(header::CONTENT_TYPE, ct.as_str());
    }
    let body = match fault {
        Some(Fault::SlowBody(pause)) => slow_body(route.body.clone(), *pause),
        _ => Body::from(route.body.clone()),
    };
    (b.body(body).unwrap_or_default(), status.as_u16())
}

/// The body in 4-byte chunks with `pause` between them (the length stays known).
fn slow_body(data: Vec<u8>, pause: Duration) -> Body {
    const CHUNK: usize = 4;
    let stream = futures_util::stream::unfold((data, 0usize), move |(data, at)| async move {
        if at >= data.len() {
            return None;
        }
        if at > 0 {
            tokio::time::sleep(pause).await;
        }
        let end = (at + CHUNK).min(data.len());
        let chunk = axum::body::Bytes::copy_from_slice(&data[at..end]);
        Some((Ok::<_, std::io::Error>(chunk), (data, end)))
    });
    Body::from_stream(stream)
}

/// Bind `addr` and serve `mock` until the process ends; `ready` gets the bound address.
pub async fn serve(
    mock: Mock,
    addr: SocketAddr,
    ready: impl FnOnce(SocketAddr),
) -> Result<(), MockError> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    ready(listener.local_addr()?);
    axum::serve(listener, mock.router()).await?;
    Ok(())
}

/// Bind `addr` and serve `mock` until `stop` resolves; `ready` gets the bound address. On stop
/// the listener closes and open connections end (idle keep-alive ones at once), so a server
/// started again on the same port starts with fresh state.
pub async fn serve_until(
    mock: Mock,
    addr: SocketAddr,
    ready: impl FnOnce(SocketAddr),
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), MockError> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    ready(listener.local_addr()?);
    axum::serve(listener, mock.router())
        .with_graceful_shutdown(stop)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{
        Auth, CollectionMeta, FORMAT_VERSION, Folder, KeyValue, Request, RequestItem, Scripts,
    };

    fn collection(requests: Vec<Request>) -> Collection {
        Collection {
            meta: CollectionMeta {
                git: Default::default(),
                name: "t".into(),
                format: FORMAT_VERSION,
                description: None,
                auth: Auth::None,
                scripts: Scripts::default(),
                network: None,
            },
            root: Folder {
                name: "t".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::None,
                scripts: Scripts::default(),
                items: requests
                    .into_iter()
                    .map(|request| {
                        Item::Request(RequestItem {
                            path: String::new(),
                            request,
                        })
                    })
                    .collect(),
            },
            environments: vec![],
        }
    }

    fn ex(name: &str, status: u16, body: &str) -> Example {
        Example {
            name: name.into(),
            status,
            body: body.into(),
            content_type: Some("application/json".into()),
            ..Default::default()
        }
    }

    async fn start(c: &Collection) -> String {
        let mock = Mock::new(c, Path::new("."));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, mock.router()).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn matching() {
        let mut list = Request::new("List", "GET", "{{base}}/users");
        list.examples.push(ex("ok", 200, "[]"));
        let mut one = Request::new("One", "GET", "https://api.example.com/users/:id");
        one.examples.push(ex("found", 200, "{\"id\":1}"));
        let mut create = Request::new("Create", "POST", "{{base}}/users");
        create.examples.push(ex("created", 201, "{}"));
        let mut search = Request::new("Search", "GET", "{{base}}/search?x=1");
        let mut a = ex("admin", 200, "admin");
        a.match_query = vec![KeyValue::new("role", "admin")];
        a.delay_ms = Some(5);
        search.examples.push(ex("other", 200, "other"));
        search.examples.push(a);
        let base = start(&collection(vec![list, one, create, search])).await;

        let r = reqwest::get(format!("{base}/users")).await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["content-type"], "application/json");
        assert_eq!(r.text().await.unwrap(), "[]");

        let r = reqwest::get(format!("{base}/users/42")).await.unwrap();
        assert_eq!(r.text().await.unwrap(), "{\"id\":1}");

        let c = reqwest::Client::new();
        let r = c.post(format!("{base}/users")).send().await.unwrap();
        assert_eq!(r.status(), 201);

        // Method mismatch -> 404 with a hint naming the near matches.
        let r = c.delete(format!("{base}/users")).send().await.unwrap();
        assert_eq!(r.status(), 404);
        let v: serde_json::Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
        assert_eq!(v["near_matches"].as_array().unwrap().len(), 2);
        assert_eq!(v["near_matches"][0]["path"], "/users");

        let r = reqwest::get(format!("{base}/nope/x/y")).await.unwrap();
        assert_eq!(r.status(), 404);

        // Query match picks the more specific example, else the fallback one.
        let r = reqwest::get(format!("{base}/search?role=admin"))
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "admin");
        let r = reqwest::get(format!("{base}/search?role=guest"))
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "other");
    }

    #[tokio::test]
    async fn header_match() {
        let mut r = Request::new("H", "GET", "/h");
        r.examples.push(Example {
            name: "x".into(),
            body: "hi".into(),
            status: 200,
            match_headers: vec![KeyValue::new("x-token", "abc")],
            ..Default::default()
        });
        let base = start(&collection(vec![r])).await;
        let cl = reqwest::Client::new();
        let url = format!("{base}/h");
        assert_eq!(cl.get(&url).send().await.unwrap().status(), 404);
        let ok = cl.get(&url).header("X-Token", "abc").send().await.unwrap();
        assert_eq!(ok.text().await.unwrap(), "hi");
    }

    #[test]
    fn paths() {
        assert_eq!(url_path("{{base}}/a/b?x=1"), "/a/b");
        assert_eq!(url_path("https://h.io:8/a/"), "/a");
        assert_eq!(url_path("https://h.io"), "/");
    }

    async fn start_traffic(c: &Collection) -> (String, Arc<Traffic>) {
        let mock = Mock::new(c, Path::new("."));
        let traffic = mock.traffic();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, mock.router()).await.unwrap() });
        (format!("http://{addr}"), traffic)
    }

    fn simple() -> Collection {
        let mut a = Request::new("A", "GET", "/a");
        a.examples
            .push(ex("ok", 200, "hello world, this is a body"));
        let mut b = Request::new("B", "POST", "/b");
        b.examples.push(ex("ok", 201, "{}"));
        collection(vec![a, b])
    }

    #[tokio::test]
    async fn verify_counts_and_order() {
        let (base, t) = start_traffic(&simple()).await;
        let c = reqwest::Client::new();
        c.get(format!("{base}/a?x=1")).send().await.unwrap();
        c.post(format!("{base}/b"))
            .body("payload-1")
            .send()
            .await
            .unwrap();
        c.get(format!("{base}/a")).send().await.unwrap();
        let e = |v: serde_json::Value| Expect::from_json(&v).unwrap();
        assert!(
            t.verify(&[e(json!({"method":"GET","path":"/a","times":2}))])
                .is_ok()
        );
        assert!(
            t.verify(&[e(
                json!({"method":"GET","path":"/a","query":{"x":"1"},"times":1})
            )])
            .is_ok()
        );
        assert!(
            t.verify(&[e(json!({"path":"/b","bodyContains":"payload"}))])
                .is_ok()
        );
        assert!(t.verify(&[e(json!({"path":"/zzz","never":true}))]).is_ok());
        let err = t
            .verify(&[e(json!({"method":"GET","path":"/a","times":3}))])
            .unwrap_err();
        assert!(
            err.contains("exactly 3 time(s), but it was called 2"),
            "{err}"
        );
        assert!(t.verify(&[e(json!({"path":"/a","never":true}))]).is_err());
        assert!(
            t.verify(&[e(json!({"path":"/b","bodyContains":"nope"}))])
                .is_err()
        );
        // Order: a, b, a is a subsequence; b before the first a is not.
        let ord = |names: &[&str]| -> Vec<Expect> {
            names.iter().map(|p| e(json!({"path": p}))).collect()
        };
        assert!(t.verify_in_order(&ord(&["/a", "/b", "/a"])).is_ok());
        assert!(t.verify_in_order(&ord(&["/b", "/a", "/a"])).is_err());
        assert!(t.verify_in_order(&ord(&["/b", "/b"])).is_err());
        t.clear_calls();
        assert!(
            t.verify(&[e(json!({"path":"/a"}))])
                .unwrap_err()
                .contains("no calls")
        );
    }

    #[test]
    fn fault_spec_parsing() {
        let r = FaultRule::parse("GET /users/*=status:503@2").unwrap();
        assert_eq!(r.fault, Fault::Status(503));
        assert_eq!(r.times, Some(2));
        assert_eq!(r.method.as_deref(), Some("GET"));
        assert!(r.matches("GET", "/users/9/x"));
        assert!(!r.matches("POST", "/users/9"));
        assert_eq!(FaultRule::parse("*=drop").unwrap().path, None);
        assert!(FaultRule::parse("/a=latency").is_err());
        assert!(FaultRule::parse("/a=status:99").is_err());
        assert!(FaultRule::parse("/a=wat").is_err());
        assert!(FaultRule::parse("nonsense").is_err());
    }

    #[tokio::test]
    async fn faults_change_the_reply() {
        let (base, t) = start_traffic(&simple()).await;
        let url = format!("{base}/a");
        // Error status, first two calls only.
        t.add_fault(FaultRule::parse("/a=status:503@2").unwrap());
        assert_eq!(reqwest::get(&url).await.unwrap().status(), 503);
        assert_eq!(reqwest::get(&url).await.unwrap().status(), 503);
        assert_eq!(reqwest::get(&url).await.unwrap().status(), 200);
        t.clear_faults();
        // Latency.
        t.add_fault(FaultRule::parse("/a=latency:150").unwrap());
        let start = std::time::Instant::now();
        assert_eq!(reqwest::get(&url).await.unwrap().status(), 200);
        assert!(start.elapsed() >= Duration::from_millis(150));
        t.clear_faults();
        // Garbage body is not the example body.
        t.add_fault(FaultRule::parse("/a=garbage").unwrap());
        let body = reqwest::get(&url).await.unwrap().bytes().await.unwrap();
        assert_ne!(&body[..], b"hello world, this is a body");
        assert!(serde_json::from_slice::<serde_json::Value>(&body).is_err());
        t.clear_faults();
        // Slow body takes at least (chunks - 1) pauses but arrives intact.
        t.add_fault(FaultRule::parse("/a=slow:40").unwrap());
        let start = std::time::Instant::now();
        let body = reqwest::get(&url).await.unwrap().text().await.unwrap();
        assert_eq!(body, "hello world, this is a body");
        assert!(start.elapsed() >= Duration::from_millis(80));
        t.clear_faults();
        // Dropped connection: the client sees an error, not a complete response.
        t.add_fault(FaultRule::parse("/a=drop").unwrap());
        let res = reqwest::get(&url).await;
        let failed = match res {
            Err(_) => true,
            Ok(r) => r.bytes().await.is_err(),
        };
        assert!(failed, "client should see a broken connection");
        let last = t.calls().pop().unwrap();
        assert_eq!(last.fault.as_deref(), Some("drop"));
        assert_eq!(last.status, 0);
    }

    #[test]
    fn body_files_are_read_only_from_inside_the_collection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("col");
        std::fs::create_dir_all(root.join("bodies")).unwrap();
        std::fs::write(root.join("bodies/ok.json"), "{\"ok\":true}").unwrap();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, "TOP SECRET").unwrap();

        assert_eq!(read_body_file(&root, "bodies/ok.json"), b"{\"ok\":true}");
        for escape in [
            "../secret.txt",
            "bodies/../../secret.txt",
            secret.to_str().unwrap(),
        ] {
            let body = String::from_utf8(read_body_file(&root, escape)).unwrap();
            assert!(!body.contains("TOP SECRET"), "{escape} leaked the file");
            assert!(body.contains("outside the collection"), "{body}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, root.join("bodies/link.txt")).unwrap();
            let body = String::from_utf8(read_body_file(&root, "bodies/link.txt")).unwrap();
            assert!(!body.contains("TOP SECRET"), "a symlink must not escape");
        }
    }
}
