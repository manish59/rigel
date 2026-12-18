//! Rigel's AI-native MCP server.
//!
//! Makes agents cheaper (compact results + on-demand slicing), safer (secrets
//! are applied inside Rigel and masked from all output; policy guardrails)
//! and observable (JSONL audit log of every call).

pub mod audit;
pub mod authoring;
pub mod connections;
mod fixtures;
pub mod guide;
pub mod install;
pub mod policy;
pub mod protocol;
pub mod redact;
pub mod report;
pub mod server;
pub mod shape;
pub mod validation;
pub mod writes;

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
pub use server::{McpConfig, RigelMcp, ToolProfile};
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

/// Axum router serving MCP at `/mcp`, protected by a bearer token. A token that fails
/// [`check_token`] protects nothing, so every request is then refused.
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
    let expected = check_token(&token)
        .is_ok()
        .then(|| format!("Bearer {token}"));
    axum::Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(move |req: HttpRequest, next: Next| {
            let expected = expected.clone();
            async move {
                let ok = req
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .zip(expected.as_deref())
                    .is_some_and(|(v, e)| ct_eq(v.as_bytes(), e.as_bytes()));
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

/// Resolve a `--http` address (`host:port`, hostnames allowed) and refuse a
/// non-loopback one unless `allow_remote` is set. Every resolved address must be
/// loopback: `localhost` passes; `0.0.0.0`, `::` and LAN addresses do not.
pub async fn resolve_bind(addr: &str, allow_remote: bool) -> Result<SocketAddr> {
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host(addr)
        .await
        .with_context(|| {
            format!("cannot resolve {addr:?} (expected host:port, e.g. 127.0.0.1:8808)")
        })?
        .collect();
    let first = *resolved
        .first()
        .with_context(|| format!("{addr:?} resolves to no address"))?;
    if !allow_remote
        && let Some(bad) = resolved
            .iter()
            .find(|a| !a.ip().to_canonical().is_loopback())
    {
        anyhow::bail!(
            "refusing to listen on {bad}: it is not a loopback address, and the MCP HTTP \
             transport is plain HTTP protected only by a bearer token. Use 127.0.0.1 (or \
             localhost), or pass --allow-remote to accept that risk."
        );
    }
    Ok(first)
}

/// Shortest bearer token `serve_http` accepts.
pub const MIN_TOKEN_LEN: usize = 32;

/// Refuse a bearer token that does not protect the endpoint: empty, containing whitespace
/// (an empty token makes the expected header `Bearer `), or shorter than
/// [`MIN_TOKEN_LEN`] characters (RIGEL-AUDIT-062).
pub fn check_token(token: &str) -> Result<()> {
    if token.chars().any(char::is_whitespace) || token.chars().count() < MIN_TOKEN_LEN {
        anyhow::bail!(
            "the --http bearer token must be at least {MIN_TOKEN_LEN} characters with no \
             spaces (leave --token and RIGEL_MCP_TOKEN unset to generate one)"
        );
    }
    Ok(())
}

/// Serve streamable HTTP on `addr` (bearer-protected) until Ctrl-C.
pub async fn serve_http(cfg: McpConfig, addr: SocketAddr, token: String) -> Result<()> {
    check_token(&token)?;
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

#[cfg(test)]
mod tests {
    use super::resolve_bind;

    /// RIGEL-AUDIT-062: an empty, spaced or short token is refused before listening.
    #[test]
    fn weak_bearer_tokens_are_refused() {
        let short = "x".repeat(31);
        for bad in [
            "",
            " ",
            "abc",
            "a b c d e f g h i j k l m n o p q r s",
            &short,
        ] {
            assert!(super::check_token(bad).is_err(), "{bad:?}");
        }
        assert!(super::check_token(&"x".repeat(32)).is_ok());
    }

    #[tokio::test]
    async fn loopback_is_accepted() {
        for a in ["127.0.0.1:0", "localhost:0", "[::1]:0", "127.0.0.2:8808"] {
            assert!(resolve_bind(a, false).await.is_ok(), "{a}");
        }
    }

    #[tokio::test]
    async fn non_loopback_is_refused_without_allow_remote() {
        for a in [
            "0.0.0.0:8808",
            "[::]:8808",
            "192.168.1.20:8808",
            "10.0.0.5:1",
            "8.8.8.8:80",
        ] {
            let e = resolve_bind(a, false).await.unwrap_err().to_string();
            assert!(e.contains("--allow-remote"), "{a}: {e}");
            assert!(
                resolve_bind(a, true).await.is_ok(),
                "{a} with --allow-remote"
            );
        }
    }

    #[tokio::test]
    async fn bad_address_is_an_error() {
        assert!(resolve_bind("not-an-address", false).await.is_err());
    }
}
