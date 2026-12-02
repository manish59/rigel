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
use crate::dns::{DnsResolver, UnconfiguredResolver};
use crate::error::AppError;
use crate::ratelimit::{FailureLimiter, Throttle};
use crate::{auth, jobs, oidc, openapi, orgs, providers, rbac};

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
    /// DNS TXT resolver used for domain ownership checks.
    pub dns: Arc<dyn DnsResolver>,
    /// Per-IP budget for starting SSO logins.
    pub sso_throttle: Throttle,
    /// Per-actor budget for audit records of failed/unauthenticated requests.
    pub audit_throttle: Throttle,
    /// Global budget for the same.
    pub audit_global: Throttle,
    /// Cached IdP discovery documents.
    pub idp_cache: oidc::IdpCache,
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

/// Set once the "X-Forwarded-For seen but not trusted" warning has been logged.
pub static XFF_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Client address as determined by the audit middleware.
#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

/// Best-effort client address.
pub fn client_ip(trust_proxy: bool, headers: &HeaderMap, ext: &axum::http::Extensions) -> String {
    if !trust_proxy
        && headers.contains_key("x-forwarded-for")
        && !XFF_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        tracing::warn!(
            "X-Forwarded-For received while RIGEL_TRUST_PROXY=false: behind a reverse proxy \
             every client shares the proxy's address, so the per-IP login limiter acts as a \
             global lockout. Set RIGEL_TRUST_PROXY=true if (and only if) a proxy you control \
             appends the header."
        );
    }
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

/// Per-actor budget of audit records for failed / unauthenticated requests per minute.
const AUDIT_FAIL_PER_MINUTE: u32 = 20;
/// Server-wide budget of such records per minute.
const AUDIT_FAIL_GLOBAL_PER_MINUTE: u32 = 600;

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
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
    // Handler and audit run in one detached task: a client that disconnects mid-request
    // can neither abort a half-finished mutation nor make us skip its audit record.
    let task = tokio::spawn(async move {
        let resp = next.run(req).await;
        let mutating = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
        let info = slot
            .0
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        if !(mutating || info.force) {
            return resp;
        }
        match write_audit(
            &st,
            info,
            &method,
            &route,
            &path,
            &ip,
            resp.status().as_u16(),
        )
        .await
        {
            Ok(()) => resp,
            Err(e) => {
                // Fail closed: the caller must not believe an unaudited action is clean.
                tracing::error!(error = ?e, "FAILED TO WRITE AUDIT RECORD");
                AppError::Internal("audit log write failed".into()).into_response()
            }
        }
    });
    task.await
        .unwrap_or_else(|_| AppError::Internal("handler task failed".into()).into_response())
}

async fn write_audit(
    st: &Shared,
    info: AuditInfo,
    method: &Method,
    route: &str,
    path: &str,
    ip: &str,
    status: u16,
) -> Result<(), AppError> {
    let platform = info.chains.is_empty();
    let status = i32::from(status);
    // Records caused by anonymous or failed requests are attacker-driven: bound them.
    if status >= 400 && (platform || info.actor_id.is_none()) {
        let key = info
            .actor_id
            .map_or_else(|| format!("ip:{ip}"), |u| format!("user:{u}"));
        if !st.audit_throttle.allow(&key) || !st.audit_global.allow("global") {
            tracing::warn!(%key, status, "audit record dropped: failure throttle");
            return Ok(());
        }
    }
    let chains = if platform {
        vec![PLATFORM_CHAIN]
    } else {
        info.chains
    };
    for chain in chains {
        let ev = NewEvent {
            chain_id: chain,
            actor_id: info.actor_id,
            actor: clip(info.actor.as_deref().unwrap_or("anonymous"), 254),
            action: clip(
                &info
                    .action
                    .clone()
                    .unwrap_or_else(|| format!("{method} {route}")),
                200,
            ),
            method: method.to_string(),
            path: clip(path, 512),
            status,
            ip: clip(ip, 64),
            detail: info
                .detail
                .as_ref()
                .map_or_else(|| "{}".into(), ToString::to_string),
        };
        audit::append(&st.db, ev)
            .await
            .map_err(|e| AppError::Internal(format!("{e:?}")))?;
    }
    Ok(())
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
        .route("/auth/providers", get(providers::providers))
        .route("/auth/identities", get(providers::list_identities))
        .route("/auth/identities/{id}", delete(providers::unlink_identity))
        .route("/auth/github/token", post(providers::github_token))
        .route("/auth/{provider}/login", get(providers::login))
        .route("/auth/{provider}/connect", post(providers::connect))
        .route("/auth/{provider}/callback", get(providers::callback))
        .route(
            "/orgs/{org_id}/github-rules",
            get(providers::list_rules).post(providers::create_rule),
        )
        .route(
            "/orgs/{org_id}/github-rules/sync",
            post(providers::sync_rules),
        )
        .route(
            "/orgs/{org_id}/github-rules/{id}",
            delete(providers::delete_rule),
        )
        .route("/auth/oidc/callback", get(oidc::callback))
        .route("/auth/oidc/{org_slug}/login", get(oidc::login))
        .route("/auth/oidc/{org_slug}/connect", post(oidc::connect))
        .route("/invitations", get(orgs::my_invitations))
        .route("/invitations/accept", post(orgs::accept_invitation))
        .route("/invitations/{id}/decline", post(orgs::decline_invitation))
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
        .route("/orgs/{org_id}/leave", post(orgs::leave_org))
        .route("/orgs/{org_id}/invitations", get(orgs::list_invitations))
        .route(
            "/orgs/{org_id}/invitations/{id}",
            delete(orgs::revoke_invitation),
        )
        .route(
            "/orgs/{org_id}/domains",
            get(orgs::list_domains).post(orgs::add_domain),
        )
        .route(
            "/orgs/{org_id}/domains/{domain}",
            delete(orgs::delete_domain),
        )
        .route(
            "/orgs/{org_id}/domains/{domain}/verify",
            post(orgs::verify_domain),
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
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}",
            get(rbac::grants::list_resource_grants),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}",
            put(rbac::grants::put_resource_grant).delete(rbac::grants::delete_resource_grant),
        )
        .route(
            "/orgs/{org_id}/runners/{runner_id}/grants",
            get(rbac::grants::list_runner_grants),
        )
        .route(
            "/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}",
            put(rbac::grants::put_runner_grant).delete(rbac::grants::delete_runner_grant),
        )
        .route("/orgs/{org_id}/audit", get(orgs::list_audit))
        .route("/orgs/{org_id}/audit/verify", get(orgs::verify_audit))
        .route("/orgs/{org_id}/audit/export", get(orgs::export_audit))
        .merge(jobs::routes())
        .layer(from_fn_with_state(st.clone(), audit_mw))
        // Runner credentials, outside the per-request audit layer (polling would flood it).
        .merge(jobs::runner_routes());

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

/// Connect, migrate and build the shared state (no DNS resolver is configured).
pub async fn build_state(cfg: Config) -> anyhow::Result<Shared> {
    build_state_with(cfg, Arc::new(UnconfiguredResolver)).await
}

/// Like [`build_state`] with an explicit DNS resolver for domain verification.
pub async fn build_state_with(cfg: Config, dns: Arc<dyn DnsResolver>) -> anyhow::Result<Shared> {
    if let Some(url) = &cfg.migrate_database_url {
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect(&url.0)
            .await?;
        sqlx::migrate!("./migrations").run(&admin).await?;
        admin.close().await;
    }
    let db = PgPoolOptions::new()
        .max_connections(20)
        .connect(&cfg.database_url.0)
        .await?;
    if cfg.migrate_database_url.is_none() {
        sqlx::migrate!("./migrations").run(&db).await?;
    }
    let http = openidconnect::reqwest::ClientBuilder::new()
        .redirect(openidconnect::reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let limiter = FailureLimiter::new(cfg.login_max_attempts, cfg.login_window);
    let minute = std::time::Duration::from_secs(60);
    Ok(Arc::new(AppState {
        db,
        cfg,
        limiter,
        http,
        dns,
        sso_throttle: Throttle::new(30, minute),
        audit_throttle: Throttle::new(AUDIT_FAIL_PER_MINUTE, minute),
        audit_global: Throttle::new(AUDIT_FAIL_GLOBAL_PER_MINUTE, minute),
        idp_cache: oidc::IdpCache::default(),
    }))
}

/// Run the server until Ctrl-C / SIGTERM.
pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let bind = cfg.bind;
    let st = build_state(cfg).await?;
    jobs::maintenance::spawn(st.clone());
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
