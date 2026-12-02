//! Tiny in-process HTTP server: the demo API behind the sample collection
//! and the target of the benchmark's concurrent requests.

use std::convert::Infallible;
use std::net::TcpListener;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};

/// Bind `127.0.0.1:0` synchronously so the port is known immediately.
pub fn bind() -> std::io::Result<(TcpListener, u16)> {
    let l = TcpListener::bind("127.0.0.1:0")?;
    l.set_nonblocking(true)?;
    let port = l.local_addr()?.port();
    Ok((l, port))
}

/// Accept loop; run it on the tokio runtime.
pub async fn serve(listener: TcpListener) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        tokio::spawn(async move {
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service_fn(handle))
                .await;
        });
    }
}

fn user(id: u64) -> Value {
    const NAMES: [&str; 8] = [
        "Ada Lovelace",
        "Grace Hopper",
        "Alan Turing",
        "Margaret Hamilton",
        "Linus Torvalds",
        "Barbara Liskov",
        "Dennis Ritchie",
        "Katherine Johnson",
    ];
    let name = NAMES[(id as usize) % NAMES.len()];
    json!({
        "id": id,
        "name": name,
        "email": format!("{}@example.com", name.to_lowercase().replace(' ', ".")),
        "role": if id.is_multiple_of(3) { "admin" } else { "member" },
        "active": !id.is_multiple_of(5),
        "profile": { "city": "Lisbon", "timezone": "Europe/Lisbon", "followers": id * 37 % 1000 },
        "tags": ["beta", "api", "rust"],
        "last_login": null
    })
}

fn to_vec(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

async fn handle(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (parts, body) = req.into_parts();
    let body = body
        .collect()
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
    let query_val = |key: &str| -> Option<u64> {
        parts
            .uri
            .query()?
            .split('&')
            .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
    };
    tokio::time::sleep(Duration::from_millis(query_val("delay").unwrap_or(12))).await;
    let path = parts.uri.path().to_owned();
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let input = || serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let (status, payload): (StatusCode, Vec<u8>) = match (&parts.method, seg.as_slice()) {
        (&Method::GET, ["users"]) => {
            let v: Vec<Value> = (1..=25).map(user).collect();
            (
                StatusCode::OK,
                to_vec(&json!({"data": v, "page": 1, "total": 25})),
            )
        }
        (&Method::GET, ["users", id]) => (StatusCode::OK, to_vec(&user(id.parse().unwrap_or(1)))),
        (&Method::POST, ["users"]) => (
            StatusCode::CREATED,
            to_vec(&json!({"id": 26, "created": true, "input": input()})),
        ),
        (&Method::PUT | &Method::PATCH, ["users", id]) => (
            StatusCode::OK,
            to_vec(&json!({"id": id, "updated": true, "input": input()})),
        ),
        (&Method::DELETE, ["users", _]) => (StatusCode::NO_CONTENT, Vec::new()),
        (&Method::POST, ["auth", "login"]) => (
            StatusCode::OK,
            to_vec(
                &json!({"token": "eyJhbGciOiJIUzI1NiJ9.demo.signature", "expires_in": 3600, "token_type": "Bearer"}),
            ),
        ),
        (&Method::GET, ["auth", "me"]) => (StatusCode::OK, to_vec(&user(1))),
        (&Method::GET, ["big"]) => {
            let mb = query_val("mb").unwrap_or(5).min(100) as usize;
            let doc = tokio::task::spawn_blocking(move || crate::json::generate(mb * 1024 * 1024))
                .await
                .unwrap_or_default();
            (StatusCode::OK, doc.into_bytes())
        }
        (&Method::GET, ["health"]) => (StatusCode::OK, br#"{"status":"ok"}"#.to_vec()),
        _ => (
            StatusCode::NOT_FOUND,
            to_vec(&json!({"error": "not_found", "path": path})),
        ),
    };
    let mut resp = Response::new(Full::new(Bytes::from(payload)));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    Ok(resp)
}
