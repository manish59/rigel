//! Mock server: serves the saved examples of a collection over HTTP.
//!
//! A request matches an example when the method equals the request's method
//! and the path matches the request's URL path. `:param` and `{{var}}`
//! segments are wildcards; the scheme/host (or a leading `{{base}}`) is
//! ignored. An example may additionally require query parameters
//! (`match_query`) and headers (`match_headers`) and delay its reply
//! (`delay_ms`). Anything else gets a `404` with a JSON hint listing near
//! matches.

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

/// A compiled set of routes built from a collection's examples.
#[derive(Debug)]
pub struct Mock {
    routes: Vec<Route>,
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
            if s.starts_with(':') || s.contains("{{") {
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
        Self { routes }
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
        self.routes
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case(method) && seg_match(&r.segs, path))
            .filter(|r| {
                r.example
                    .match_query
                    .iter()
                    .filter(|m| m.enabled)
                    .all(|m| q.iter().any(|(k, v)| *k == m.key && *v == m.value))
            })
            .filter(|r| {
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
            // Most specific wins: more matchers, then more literal segments.
            .max_by_key(|r| {
                (
                    r.example.match_query.len() + r.example.match_headers.len(),
                    r.segs.iter().filter(|s| matches!(s, Seg::Lit(_))).count(),
                )
            })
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

fn collect(items: &[Item], root: &Path, out: &mut Vec<Route>) {
    for item in items {
        match item {
            Item::Folder(f) => collect(&f.items, root, out),
            Item::Request(r) => {
                let req = &r.request;
                let display_path = url_path(&req.url);
                for e in &req.examples {
                    let body = match &e.body_file {
                        Some(f) => std::fs::read(root.join(f)).unwrap_or_default(),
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

async fn handle(
    State(mock): State<Arc<Mock>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path();
    let Some(route) = mock.find(method.as_str(), path, uri.query().unwrap_or(""), &headers) else {
        let body = json!({
            "error": "no mock example matches this request",
            "method": method.as_str(),
            "path": path,
            "near_matches": mock.near(method.as_str(), path),
        });
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap_or_default();
    };
    if let Some(ms) = route.example.delay_ms {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let mut b = Response::builder()
        .status(StatusCode::from_u16(route.example.status).unwrap_or(StatusCode::OK));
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
    b.body(Body::from(route.body.clone())).unwrap_or_default()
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
                variables: vec![],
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
}
