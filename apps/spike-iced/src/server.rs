//! A tiny in-process HTTP server used for the demo collection and the benchmark.

use std::collections::HashMap;
use std::time::Duration;

use axum::{
    Router,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};

use crate::doc::generate_json;

fn json(body: String) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], body)
}

async fn users() -> impl IntoResponse {
    let list: Vec<String> = (1..=12)
        .map(|i| {
            format!(
                "{{\"id\":{i},\"name\":\"User {i}\",\"email\":\"user{i}@example.com\",\"active\":{},\"company\":{{\"name\":\"Acme {i}\",\"city\":\"Springfield\"}}}}",
                i % 3 != 0
            )
        })
        .collect();
    json(format!("[{}]", list.join(",")))
}

async fn user(Path(id): Path<u32>) -> impl IntoResponse {
    json(format!(
        "{{\"id\":{id},\"name\":\"User {id}\",\"email\":\"user{id}@example.com\",\"roles\":[\"admin\",\"editor\"],\"address\":{{\"street\":\"1 Main St\",\"geo\":{{\"lat\":37.77,\"lng\":-122.41}}}}}}"
    ))
}

async fn echo(headers: HeaderMap, body: String) -> impl IntoResponse {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let escaped = body.replace('\\', "\\\\").replace('"', "\\\"");
    (
        StatusCode::CREATED,
        json(format!(
            "{{\"ok\":true,\"content_type\":\"{ct}\",\"received\":\"{escaped}\"}}"
        )),
    )
}

async fn token() -> impl IntoResponse {
    json("{\"access_token\":\"eyJhbGciOiJIUzI1NiJ9.demo\",\"token_type\":\"Bearer\",\"expires_in\":3600}".into())
}

async fn large(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let mb: usize = q.get("mb").and_then(|v| v.parse().ok()).unwrap_or(5);
    let body = generate_json(mb * 1024 * 1024);
    ([(header::CONTENT_TYPE, "application/json")], body)
}

async fn slow() -> impl IntoResponse {
    tokio::time::sleep(Duration::from_millis(400)).await;
    (
        [(header::CONTENT_TYPE, "application/json")],
        generate_json(512 * 1024),
    )
}

/// Start the server on a background thread; returns the bound port.
pub fn start() -> u16 {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async move {
            let app = Router::new()
                .route("/users", get(users))
                .route("/users/{id}", get(user))
                .route("/echo", post(echo).put(echo).patch(echo))
                .route("/token", post(token))
                .route("/large", get(large))
                .route("/slow", get(slow));
            let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:0").await else {
                return;
            };
            if let Ok(addr) = listener.local_addr() {
                let _ = tx.send(addr.port());
            }
            let _ = axum::serve(listener, app).await;
        });
    });
    rx.recv().unwrap_or(0)
}
