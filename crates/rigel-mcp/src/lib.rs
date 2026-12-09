//! Rigel's AI-native MCP server.
//!
//! Makes agents cheaper (compact results + on-demand slicing), safer (secrets
//! are applied inside Rigel and masked from all output; policy guardrails)
//! and observable (JSONL audit log of every call).

pub mod audit;
pub mod authoring;
pub mod policy;
pub mod redact;
pub mod server;
pub mod shape;

use std::net::SocketAddr;

use anyhow::{Context, Result};
use axum::extract::Request as HttpRequest;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
pub use server::{McpConfig, RigelMcp};
use tokio_util::sync::CancellationToken;

/// Serve over stdio until the client disconnects.
pub async fn serve_stdio(cfg: McpConfig) -> Result<()> {
    let service = RigelMcp::new(cfg)
        .serve(rmcp::transport::stdio())
        .await
        .context("starting MCP stdio server")?;
    service.waiting().await.context("MCP session")?;
    Ok(())
}

/// Constant-time byte comparison.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Axum router serving MCP at `/mcp`, protected by a bearer token.
pub fn http_router(cfg: McpConfig, token: String, ct: CancellationToken) -> axum::Router {
    let mut http_cfg = StreamableHttpServerConfig::default();
    http_cfg.cancellation_token = ct;
    // One rate limiter for the whole process, not one per MCP session.
    let limiter: std::sync::Arc<std::sync::Mutex<policy::RateLimiter>> = Default::default();
    let service: StreamableHttpService<RigelMcp, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(RigelMcp::with_limiter(cfg.clone(), limiter.clone())),
        Default::default(),
        http_cfg,
    );
    let expected = format!("Bearer {token}");
    axum::Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(move |req: HttpRequest, next: Next| {
            let expected = expected.clone();
            async move {
                let ok = req
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| ct_eq(v.as_bytes(), expected.as_bytes()));
                if ok {
                    next.run(req).await
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        [(header::WWW_AUTHENTICATE, "Bearer")],
                        "missing or invalid bearer token",
                    )
                        .into_response()
                }
            }
        }))
}

/// Serve streamable HTTP on `addr` (bearer-protected) until Ctrl-C.
pub async fn serve_http(cfg: McpConfig, addr: SocketAddr, token: String) -> Result<()> {
    let ct = CancellationToken::new();
    let router = http_router(cfg, token, ct.clone());
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    eprintln!("rigel mcp listening on http://{addr}/mcp");
    let shutdown = ct.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown.cancel();
    });
    axum::serve(listener, router)
        .with_graceful_shutdown(async move { ct.cancelled_owned().await })
        .await
        .context("HTTP server")?;
    Ok(())
}
