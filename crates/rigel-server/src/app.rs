//! Application state, router assembly, audit middleware and server bootstrap.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::audit::{self, NewEvent, PLATFORM_CHAIN};
use crate::config::Config;
use crate::ratelimit::FailureLimiter;
use crate::{auth, oidc, openapi, orgs};

/// Shared server state.
pub struct AppState {
    /// Database pool.
    pub db: PgPool,
    /// Configuration.
    pub cfg: Config,
    /// Failed-login limiter.
    pub limiter: FailureLimiter,
    /// HTTP client for IdP calls (no redirects: SSRF hardening).
    pub http: openidconnect::reqwest::Client,
}

/// Shared handle to [`AppState`].
pub type Shared = Arc<AppState>;

/// Mutable audit context filled in by extractors and handlers during a request.
#[derive(Debug, Default)]
pub struct AuditInfo {
    /// Authenticated user.
    pub actor_id: Option<Uuid>,
    /// Display name of the actor.
    pub actor: Option<String>,
    /// Overrides the default `METHOD /route` action name.
    pub action: Option<String>,
    /// Chains to record into (empty = platform chain).
    pub chains: Vec<Uuid>,
    /// Structured, secret-free detail.
    pub detail: Option<serde_json::Value>,
    /// Record even for non-mutating methods (logins, exports).
    pub force: bool,
}

/// Cheap handle to the per-request [`AuditInfo`].
#[derive(Clone, Default, Debug)]
pub struct AuditSlot(pub Arc<Mutex<AuditInfo>>);

impl AuditSlot {
    /// Mutate the audit info (no-op if the lock is poisoned).
    pub fn update(&self, f: impl FnOnce(&mut AuditInfo)) {
        if let Ok(mut g) = self.0.lock() {
            f(&mut g);
        }
    }
}

/// Client address as determined by the audit middleware.
#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

/// Best-effort client address.
pub fn client_ip(trust_proxy: bool, headers: &HeaderMap, ext: &axum::http::Extensions) -> String {
    if trust_proxy {
        // The last hop is appended by our own proxy; earlier entries are client-controlled.
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() < 64)
        {
            return ip;
        }
    }
    ext.get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

async fn audit_mw(State(st): State<Shared>, mut req: Request, next: Next) -> Response {
    let slot = AuditSlot::default();
    req.extensions_mut().insert(slot.clone());
    let ip = client_ip(st.cfg.trust_proxy, req.headers(), req.extensions());
    req.extensions_mut().insert(ClientIp(ip.clone()));
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| path.clone(), |m| m.as_str().to_string());
    let resp = next.run(req).await;

    let info = slot
        .0
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    let mutating = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    if mutating || info.force {
        let chains = if info.chains.is_empty() {
            vec![PLATFORM_CHAIN]
        } else {
            info.chains
        };
        let status = i32::from(resp.status().as_u16());
        for chain in chains {
            let ev = NewEvent {
                chain_id: chain,
                actor_id: info.actor_id,
                actor: info.actor.clone().unwrap_or_else(|| "anonymous".into()),
                action: info
                    .action
                    .clone()
                    .unwrap_or_else(|| format!("{method} {route}")),
                method: method.to_string(),
                path: path.clone(),
                status,
                ip: ip.clone(),
                detail: info
                    .detail
                    .as_ref()
                    .map_or_else(|| "{}".into(), ToString::to_string),
            };
            if let Err(e) = audit::append(&st.db, ev).await {
                tracing::error!(error = ?e, "FAILED TO WRITE AUDIT RECORD");
            }
        }
    }
    resp
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(st): State<Shared>) -> Response {
    match sqlx::query("SELECT 1").execute(&st.db).await {
        Ok(_) => "ready".into_response(),
        Err(_) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "database unavailable",
        )
            .into_response(),
    }
}

/// Build the full router.
pub fn router(st: Shared) -> Router {
    let api = Router::new()
        .route("/openapi.json", get(openapi::serve))
        .route("/auth/signup", post(auth::signup))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/auth/oidc/callback", get(oidc::callback))
        .route("/auth/oidc/{org_slug}/login", get(oidc::login))
        .route("/tokens", get(auth::list_tokens).post(auth::create_token))
        .route("/tokens/{id}", delete(auth::revoke_token))
        .route("/orgs", get(orgs::list_orgs).post(orgs::create_org))
        .route("/orgs/{org_id}", get(orgs::get_org).patch(orgs::update_org))
        .route(
            "/orgs/{org_id}/oidc",
            get(oidc::get_config)
                .put(oidc::put_config)
                .delete(oidc::delete_config),
        )
        .route(
            "/orgs/{org_id}/members",
            get(orgs::list_members).post(orgs::add_member),
        )
        .route(
            "/orgs/{org_id}/members/{user_id}",
            axum::routing::patch(orgs::set_member_role).delete(orgs::remove_member),
        )
        .route(
            "/orgs/{org_id}/teams",
            get(orgs::list_teams).post(orgs::create_team),
        )
        .route("/orgs/{org_id}/teams/{team_id}", delete(orgs::delete_team))
        .route(
            "/orgs/{org_id}/teams/{team_id}/members/{user_id}",
            put(orgs::add_team_member).delete(orgs::remove_team_member),
        )
        .route(
            "/orgs/{org_id}/workspaces",
            get(orgs::list_workspaces).post(orgs::create_workspace),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}",
            get(orgs::get_workspace)
                .patch(orgs::update_workspace)
                .delete(orgs::delete_workspace),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}",
            put(orgs::grant_workspace_user).delete(orgs::revoke_workspace_user),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}",
            put(orgs::grant_workspace_team).delete(orgs::revoke_workspace_team),
        )
        .route("/orgs/{org_id}/audit", get(orgs::list_audit))
        .route("/orgs/{org_id}/audit/verify", get(orgs::verify_audit))
        .route("/orgs/{org_id}/audit/export", get(orgs::export_audit))
        .layer(from_fn_with_state(st.clone(), audit_mw));

    let mut app = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .nest("/api/v1", api)
        .with_state(st.clone())
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http().make_span_with(|r: &Request<_>| {
            // Path only: query strings can carry OIDC codes/state.
            tracing::info_span!("http", method = %r.method(), path = %r.uri().path())
        }));

    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        (
            "content-security-policy",
            "default-src 'none'; frame-ancestors 'none'",
        ),
    ] {
        app = app.layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        ));
    }
    if st.cfg.cors_origins.is_empty() {
        app
    } else {
        let origins: Vec<HeaderValue> = st
            .cfg
            .cors_origins
            .iter()
            .filter_map(|o| HeaderValue::from_str(o).ok())
            .collect();
        app.layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(origins))
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ])
                .allow_headers([
                    header::CONTENT_TYPE,
                    HeaderName::from_static("x-csrf-token"),
                    header::AUTHORIZATION,
                ])
                .allow_credentials(true),
        )
    }
}

/// Connect, migrate and build the shared state.
pub async fn build_state(cfg: Config) -> anyhow::Result<Shared> {
    let db = PgPoolOptions::new()
        .max_connections(20)
        .connect(&cfg.database_url.0)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;
    let http = openidconnect::reqwest::ClientBuilder::new()
        .redirect(openidconnect::reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let limiter = FailureLimiter::new(cfg.login_max_attempts, cfg.login_window);
    Ok(Arc::new(AppState {
        db,
        cfg,
        limiter,
        http,
    }))
}

/// Run the server until Ctrl-C / SIGTERM.
pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let bind = cfg.bind;
    let st = build_state(cfg).await?;
    let app = router(st).into_make_service_with_connect_info::<SocketAddr>();
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(addr = %listener.local_addr()?, "rigel-server listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
