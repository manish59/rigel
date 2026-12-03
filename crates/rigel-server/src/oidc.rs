//! OIDC single sign-on (authorization code flow with PKCE, state, nonce).
//!
//! The ID token is validated by the `openidconnect` crate: signature against the
//! provider's JWKS, issuer, audience, expiry and nonce. We additionally verify
//! `at_hash`, require a verified email and enforce the org's domain allow-list.
//!
//! Identity binding rules (an org's IdP is controlled by the org, so it is never trusted
//! to speak for accounts it does not own):
//! * an existing account is **never** linked by email from the login callback; linking
//!   happens only through [`connect`], an explicit action by a logged-in user;
//! * just-in-time provisioning only works for domains the org proved it owns (DNS TXT);
//! * sessions record the issuer that authenticated them, and SSO-enforced orgs accept
//!   only credentials minted by their own issuer.
//!
//! Outbound IdP traffic (discovery, JWKS, token exchange) goes through [`Guarded`],
//! which requires https and refuses private, loopback and link-local destinations.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use openidconnect::core::{CoreClient, CoreProviderMetadata, CoreResponseType};
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthenticationFlow, AuthorizationCode, ClientId,
    ClientSecret, CsrfToken, HttpRequest, HttpResponse, IssuerUrl, Nonce, OAuth2TokenResponse,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::{AuditSlot, ClientIp, Shared};
use crate::auth::{self, AuthCtx, build_cookie, cookie_value};
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, ResourceRef};

const BINDING_COOKIE: &str = "rigel_oidc";
/// Budget of audit records one org's chain accepts from the (anonymous) callback per minute;
/// beyond it the records land on the platform chain instead.
static ORG_CALLBACK_AUDIT: std::sync::LazyLock<crate::ratelimit::Throttle> =
    std::sync::LazyLock::new(|| crate::ratelimit::Throttle::new(120, Duration::from_secs(60)));
const FLOW_TTL_SECS: f64 = 600.0;
/// Live (unexpired) SSO flows allowed per org: bounds table growth from anonymous hits.
const MAX_LIVE_FLOWS_PER_ORG: i64 = 500;
/// How long a discovery document (and JWKS) is reused.
const IDP_CACHE_TTL: Duration = Duration::from_secs(600);

/// Whether `ip` is a globally routable unicast address (not private, loopback, link-local…).
pub fn ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_unspecified()
                || v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_broadcast()
                || v.is_multicast()
                || v.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || o[0] >= 240)
        }
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return ip_is_public(IpAddr::V4(m));
            }
            let s = v.segments();
            // 6to4 (2002::/16) embeds an IPv4 address: judge that one.
            if s[0] == 0x2002 {
                let embedded = std::net::Ipv4Addr::new(
                    (s[1] >> 8) as u8,
                    s[1] as u8,
                    (s[2] >> 8) as u8,
                    s[2] as u8,
                );
                return ip_is_public(IpAddr::V4(embedded));
            }
            !(v.is_unspecified()
                || v.is_loopback()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link local
                || (s[0] & 0xffc0) == 0xfec0 // site local (deprecated)
                || s[..6].iter().all(|x| *x == 0) // ::a.b.c.d (IPv4-compatible)
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x2001 && s[1] == 0) // Teredo
                || (s[0] == 0x64 && s[1] == 0xff9b) // NAT64
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)) // discard
        }
    }
}

/// Accept https issuers on public hosts; http loopback only when `allow_loopback_http`
/// (development / tests).
pub fn issuer_ok(s: &str, allow_loopback_http: bool) -> bool {
    issuer_ok_with(s, allow_loopback_http, &[])
}

/// Does an `RIGEL_OUTBOUND_ALLOW` entry (exact IP or CIDR) cover `ip`?
fn entry_contains(entry: &str, ip: IpAddr) -> bool {
    let Some((net, prefix)) = entry.split_once('/') else {
        return entry.parse::<IpAddr>().is_ok_and(|a| a == ip);
    };
    let (Ok(net), Ok(p)) = (net.parse::<IpAddr>(), prefix.parse::<u32>()) else {
        return false;
    };
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) if p <= 32 => {
            let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
            u32::from(n) & mask == u32::from(i) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(i)) if p <= 128 => {
            let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
            u128::from(n) & mask == u128::from(i) & mask
        }
        _ => false,
    }
}

/// Public, or explicitly allowed by the operator (exact IP / CIDR match only).
fn ip_permitted(ip: IpAddr, allow: &[String]) -> bool {
    ip_is_public(ip) || allow.iter().any(|e| entry_contains(e, ip))
}

fn host_allowed(host: &str, allow: &[String]) -> bool {
    allow.iter().any(|e| e.eq_ignore_ascii_case(host))
}

/// [`issuer_ok`] honouring the operator's `RIGEL_OUTBOUND_ALLOW` list.
pub fn issuer_ok_with(s: &str, allow_loopback_http: bool, allow: &[String]) -> bool {
    let Ok(u) = url::Url::parse(s) else {
        return false;
    };
    if u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() {
        return false;
    }
    match (u.scheme(), u.host()) {
        ("https", Some(url::Host::Domain(d))) => {
            !d.eq_ignore_ascii_case("localhost") || host_allowed(d, allow)
        }
        ("https", Some(url::Host::Ipv4(ip))) => ip_permitted(IpAddr::V4(ip), allow),
        ("https", Some(url::Host::Ipv6(ip))) => ip_permitted(IpAddr::V6(ip), allow),
        ("http", Some(url::Host::Domain("localhost"))) => allow_loopback_http,
        ("http", Some(url::Host::Ipv4(ip))) => allow_loopback_http && ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => allow_loopback_http && ip.is_loopback(),
        _ => false,
    }
}

/// Error from the guarded HTTP client.
#[derive(Debug)]
pub struct GuardError(String);

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GuardError {}

/// Decide whether the server may contact `target` while talking to the IdP at `issuer`.
pub async fn check_outbound(
    target: &str,
    issuer: &url::Url,
    allow_insecure_idp: bool,
    allow: &[String],
) -> Result<(), String> {
    let u = url::Url::parse(target).map_err(|_| "unparsable IdP endpoint".to_string())?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("IdP endpoint must not carry credentials".into());
    }
    if allow_insecure_idp && issuer.scheme() == "http" {
        // Dev/test IdP on loopback: every endpoint must stay on the issuer's origin.
        return if u.origin() == issuer.origin() {
            Ok(())
        } else {
            Err("IdP endpoint is not on the issuer's origin".into())
        };
    }
    if u.scheme() != "https" {
        return Err("IdP endpoints must use https".into());
    }
    let port = u.port_or_known_default().unwrap_or(443);
    match u.host() {
        Some(url::Host::Ipv4(ip)) if ip_permitted(IpAddr::V4(ip), allow) => Ok(()),
        Some(url::Host::Ipv6(ip)) if ip_permitted(IpAddr::V6(ip), allow) => Ok(()),
        // An exactly-listed host name is trusted whatever it resolves to (internal GHE/IdP).
        Some(url::Host::Domain(d)) if host_allowed(d, allow) => Ok(()),
        Some(url::Host::Domain(d)) => {
            let addrs: Vec<_> = tokio::net::lookup_host((d, port))
                .await
                .map_err(|_| "IdP host did not resolve".to_string())?
                .collect();
            if !addrs.is_empty() && addrs.iter().all(|a| ip_permitted(a.ip(), allow)) {
                Ok(())
            } else {
                Err("IdP host resolves to a non-public address".into())
            }
        }
        _ => Err("IdP endpoint host is not allowed".into()),
    }
}

/// DNS resolver for the outbound HTTP client: the address the connection is made to is the
/// one that was vetted here (no second, attacker-controllable lookup between check and use).
#[derive(Clone)]
struct VettedResolver {
    allow: Vec<String>,
    allow_loopback: bool,
}

impl openidconnect::reqwest::dns::Resolve for VettedResolver {
    fn resolve(
        &self,
        name: openidconnect::reqwest::dns::Name,
    ) -> openidconnect::reqwest::dns::Resolving {
        let me = self.clone();
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs: Vec<std::net::SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let exempt = host_allowed(&host, &me.allow);
            let ok = |a: &std::net::SocketAddr| {
                ip_permitted(a.ip(), &me.allow) || (me.allow_loopback && a.ip().is_loopback())
            };
            if addrs.is_empty() || !(exempt || addrs.iter().all(ok)) {
                let e: Box<dyn std::error::Error + Send + Sync> =
                    "host resolves to a non-public address".into();
                return Err(e);
            }
            let it: openidconnect::reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(it)
        })
    }
}

/// The server's outbound HTTP client: no redirects, a timeout, and connections that only
/// ever go to addresses [`ip_permitted`] vetted at connect time (DNS-rebinding safe).
pub fn build_http(cfg: &crate::config::Config) -> anyhow::Result<openidconnect::reqwest::Client> {
    Ok(openidconnect::reqwest::ClientBuilder::new()
        .redirect(openidconnect::reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .dns_resolver(std::sync::Arc::new(VettedResolver {
            allow: cfg.outbound_allow.clone(),
            allow_loopback: cfg.allow_insecure_idp,
        }))
        .build()?)
}

/// HTTP client that vets every destination before sending anything.
pub struct Guarded {
    inner: openidconnect::reqwest::Client,
    issuer: url::Url,
    allow_insecure_idp: bool,
    outbound_allow: Vec<String>,
}

impl<'c> AsyncHttpClient<'c> for Guarded {
    type Error = GuardError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, GuardError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            check_outbound(
                &request.uri().to_string(),
                &self.issuer,
                self.allow_insecure_idp,
                &self.outbound_allow,
            )
            .await
            .map_err(GuardError)?;
            self.inner
                .call(request)
                .await
                .map_err(|e| GuardError(e.to_string()))
        })
    }
}

pub(crate) fn guard(st: &Shared, cfg: &OrgOidc) -> ApiResult<Guarded> {
    Ok(Guarded {
        inner: st.http.clone(),
        issuer: url::Url::parse(&cfg.issuer)
            .map_err(|_| AppError::Internal("bad issuer".into()))?,
        allow_insecure_idp: st.cfg.allow_insecure_idp,
        outbound_allow: st.cfg.outbound_allow.clone(),
    })
}

/// Per-org cache of IdP discovery documents (with their JWKS).
#[derive(Default)]
pub struct IdpCache(Mutex<HashMap<Uuid, (Instant, String, CoreProviderMetadata)>>);

impl IdpCache {
    fn get(&self, org: Uuid, issuer: &str) -> Option<CoreProviderMetadata> {
        let m = self.0.lock().ok()?;
        let (at, iss, meta) = m.get(&org)?;
        (iss == issuer && at.elapsed() < IDP_CACHE_TTL).then(|| meta.clone())
    }

    fn put(&self, org: Uuid, issuer: &str, meta: &CoreProviderMetadata) {
        if let Ok(mut m) = self.0.lock() {
            m.insert(org, (Instant::now(), issuer.to_string(), meta.clone()));
        }
    }

    /// Forget an org's cached document (its IdP configuration changed).
    pub fn invalidate(&self, org: Uuid) {
        if let Ok(mut m) = self.0.lock() {
            m.remove(&org);
        }
    }
}

pub(crate) fn redirect_uri(st: &Shared) -> String {
    format!(
        "{}/api/v1/auth/oidc/callback",
        st.cfg.public_url.trim_end_matches('/')
    )
}

/// Stored OIDC settings of an org.
pub(crate) struct OrgOidc {
    pub(crate) issuer: String,
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) jit_role: OrgRole,
    pub(crate) jit_enabled: bool,
}

async fn load_cfg(st: &Shared, org: Uuid) -> ApiResult<OrgOidc> {
    let r = sqlx::query("SELECT issuer, client_id, client_secret_enc, jit_role, jit_enabled FROM org_oidc WHERE org_id = $1")
        .bind(org)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let enc: Vec<u8> = r.try_get("client_secret_enc")?;
    Ok(OrgOidc {
        issuer: r.try_get("issuer")?,
        client_id: r.try_get("client_id")?,
        client_secret: crypto::decrypt(&st.cfg.secret_key, org.as_bytes(), &enc)?,
        jit_role: OrgRole::parse(&r.try_get::<String, _>("jit_role")?).unwrap_or(OrgRole::Viewer),
        jit_enabled: r.try_get("jit_enabled")?,
    })
}

pub(crate) type ConfiguredClient = openidconnect::core::CoreClient<
    openidconnect::EndpointSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointMaybeSet,
    openidconnect::EndpointMaybeSet,
>;

pub(crate) async fn build_client(
    st: &Shared,
    org: Uuid,
    cfg: &OrgOidc,
    redirect_to: String,
) -> ApiResult<ConfiguredClient> {
    let meta = match st.idp_cache.get(org, &cfg.issuer) {
        Some(m) => m,
        None => {
            let issuer = IssuerUrl::new(cfg.issuer.clone())
                .map_err(|_| AppError::Internal("bad issuer".into()))?;
            let g = guard(st, cfg)?;
            // Discovery verifies that the document's `issuer` equals the configured one;
            // every URL it fetches (discovery, JWKS) is vetted by `Guarded` first.
            let m = CoreProviderMetadata::discover_async(issuer, &g)
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e, "oidc discovery failed");
                    AppError::Internal("oidc discovery failed".into())
                })?;
            st.idp_cache.put(org, &cfg.issuer, &m);
            m
        }
    };
    let redirect =
        RedirectUrl::new(redirect_to).map_err(|_| AppError::Internal("bad redirect uri".into()))?;
    Ok(CoreClient::from_provider_metadata(
        meta,
        ClientId::new(cfg.client_id.clone()),
        Some(ClientSecret::new(cfg.client_secret.clone())),
    )
    .set_redirect_uri(redirect))
}

/// Create the flow row and authorization URL. Bounded: per-IP budget and a cap on live
/// flows per org keep anonymous callers from growing the table or hammering IdPs.
async fn start_flow(
    st: &Shared,
    ip: &str,
    org: Uuid,
    connect_user: Option<Uuid>,
) -> ApiResult<(url::Url, String)> {
    if !st
        .sso_throttle
        .allow(&format!("ip:{}", auth::throttle_key(ip)))
    {
        return Err(AppError::TooManyRequests);
    }
    sqlx::query("DELETE FROM oidc_flows WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM oidc_flows WHERE org_id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    if live >= MAX_LIVE_FLOWS_PER_ORG {
        return Err(AppError::TooManyRequests);
    }
    let cfg = load_cfg(st, org).await?;
    let client = build_client(st, org, &cfg, redirect_uri(st)).await?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = client
        .authorize_url(
            AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("email".into()))
        .add_scope(Scope::new("profile".into()))
        .set_pkce_challenge(challenge)
        .url();
    let binding = crypto::random_token(32);
    sqlx::query(
        "INSERT INTO oidc_flows (state_hash, org_id, nonce, pkce_verifier, binding_hash, expires_at, connect_user_id)
         VALUES ($1,$2,$3,$4,$5, now() + make_interval(secs => $6), $7)",
    )
    .bind(crypto::sha256(state.secret()))
    .bind(org)
    .bind(nonce.secret())
    .bind(verifier.secret())
    .bind(crypto::sha256(&binding))
    .bind(FLOW_TTL_SECS)
    .bind(connect_user)
    .execute(&st.db)
    .await?;
    Ok((url, binding))
}

fn binding_cookie_name(st: &Shared) -> String {
    auth::binding_cookie_name(st.cfg.cookie_secure, BINDING_COOKIE)
}

fn binding_cookie(st: &Shared, binding: &str, max_age: i64) -> HeaderValue {
    // Lax: the IdP redirects back with a cross-site top-level navigation. Secure
    // deployments use a `__Host-` cookie (Path=/), which a sibling subdomain cannot plant.
    build_cookie(
        &binding_cookie_name(st),
        binding,
        max_age,
        st.cfg.cookie_secure,
        "Lax",
        if st.cfg.cookie_secure {
            "/"
        } else {
            "/api/v1/auth/oidc"
        },
    )
}

/// Start the login: redirect to the IdP with state, nonce and a PKCE challenge.
#[utoipa::path(get, path = "/api/v1/auth/oidc/{org_slug}/login", tag = "auth",
    params(("org_slug" = String, Path, description = "Org slug")), responses((status = 302), (status = 404), (status = 429)))]
pub async fn login(
    State(st): State<Shared>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Path(slug): Path<String>,
) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    let org: Uuid = sqlx::query_scalar("SELECT id FROM orgs WHERE slug = $1")
        .bind(&slug)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let (url, binding) = start_flow(&st, &ip, org, None).await?;
    let mut resp = StatusCode::FOUND.into_response();
    let loc = HeaderValue::from_str(url.as_str())
        .map_err(|_| AppError::Internal("bad auth url".into()))?;
    resp.headers_mut().insert(header::LOCATION, loc);
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, &binding, 600));
    Ok(resp)
}

/// Where to send the browser to link an IdP identity to the caller's account.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectOut {
    /// Navigate the browser here to authenticate at the org's IdP.
    pub authorization_url: String,
}

/// Start "connect SSO": link the org's IdP identity to the logged-in user's account.
/// This is the only way an existing account gets an SSO identity.
#[utoipa::path(post, path = "/api/v1/auth/oidc/{org_slug}/connect", tag = "auth",
    params(("org_slug" = String, Path, description = "Org slug")), responses((status = 200, body = ConnectOut), (status = 404)))]
pub async fn connect(
    State(st): State<Shared>,
    ctx: AuthCtx,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Path(slug): Path<String>,
) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    ctx.require_session()?;
    let org: Uuid = sqlx::query_scalar(
        "SELECT o.id FROM orgs o JOIN org_members m ON m.org_id = o.id
         WHERE o.slug = $1 AND m.user_id = $2",
    )
    .bind(&slug)
    .bind(ctx.user_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    ctx.slot.update(|a| a.chains = vec![org]);
    let (url, binding) = start_flow(&st, &ip, org, Some(ctx.user_id)).await?;
    let mut resp = Json(ConnectOut {
        authorization_url: url.to_string(),
    })
    .into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, &binding, 600));
    Ok(resp)
}

/// IdP callback parameters.
#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    /// Authorization code.
    pub code: Option<String>,
    /// State issued by [`login`].
    pub state: Option<String>,
    /// Error reported by the IdP.
    pub error: Option<String>,
}

pub(crate) fn deny(slot: &AuditSlot, reason: &str, forbidden: bool) -> AppError {
    tracing::warn!(reason, "oidc login denied");
    slot.update(|a| a.detail = Some(serde_json::json!({ "reason": reason })));
    if forbidden {
        AppError::forbidden("SSO login is not permitted for this account")
    } else {
        AppError::Unauthorized
    }
}

fn email_domain(email: &str) -> &str {
    email.rsplit('@').next().unwrap_or_default()
}

/// Complete the login: validate everything, provision the user, start a session.
#[utoipa::path(get, path = "/api/v1/auth/oidc/callback", tag = "auth",
    responses((status = 302), (status = 401), (status = 403)))]
pub async fn callback(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    slot.update(|a| {
        a.force = true;
        a.action = Some("auth.login.oidc.failed".into());
    });
    if q.error.is_some() {
        return Err(deny(&slot, "idp_returned_error", false));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Err(deny(&slot, "missing_code_or_state", false));
    };

    // Single-use flow record, deleted on first lookup.
    let flow = sqlx::query(
        "DELETE FROM oidc_flows WHERE state_hash = $1
         RETURNING org_id, nonce, pkce_verifier, binding_hash, connect_user_id, (expires_at > now()) AS live",
    )
    .bind(crypto::sha256(&state))
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| deny(&slot, "unknown_state", false))?;
    if !flow.try_get::<bool, _>("live")? {
        return Err(deny(&slot, "flow_expired", false));
    }
    let org: Uuid = flow.try_get("org_id")?;
    let connect_user: Option<Uuid> = flow.try_get("connect_user_id")?;

    // The browser that started the flow must be the one finishing it (login CSRF). Nothing
    // is written to the org's audit chain before this holds: anyone can start a flow for
    // any org slug, so earlier failures belong on the platform chain.
    let binding = cookie_value(&headers, &binding_cookie_name(&st))
        .ok_or_else(|| deny(&slot, "missing_binding_cookie", false))?;
    let expected: Vec<u8> = flow.try_get("binding_hash")?;
    if !crypto::ct_eq(
        &hex::encode(crypto::sha256(&binding)),
        &hex::encode(expected),
    ) {
        return Err(deny(&slot, "binding_mismatch", false));
    }
    if ORG_CALLBACK_AUDIT.allow(&org.to_string()) {
        slot.update(|a| a.chains = vec![org]);
    }

    let cfg = load_cfg(&st, org).await?;
    let client = build_client(&st, org, &cfg, redirect_uri(&st)).await?;
    let g = guard(&st, &cfg)?;
    let (entra, tenant) = entra_tenant(&cfg.issuer, false);
    let verified = exchange_and_verify(
        &st,
        &slot,
        &client,
        &g,
        code,
        flow.try_get::<String, _>("pkce_verifier")?,
        flow.try_get::<String, _>("nonce")?,
        &VerifyPolicy { entra, tenant },
    )
    .await?;
    idp_binding_ok(&cfg.issuer, &verified).map_err(|r| deny(&slot, r, true))?;
    let Verified {
        sub,
        email,
        display,
        claims,
        ..
    } = verified;

    let uid = if let Some(uid) = connect_user {
        finish_connect(&st, &slot, org, &cfg, uid, &sub, &email).await?;
        slot.update(|a| a.action = Some("auth.sso.connect".into()));
        uid
    } else {
        let domains: Vec<String> =
            sqlx::query_scalar("SELECT allowed_domains FROM orgs WHERE id = $1")
                .bind(org)
                .fetch_one(&st.db)
                .await?;
        if !domains.is_empty() && !domains.iter().any(|x| x == email_domain(&email)) {
            return Err(deny(&slot, "domain_not_allowed", true));
        }
        // JIT / membership grants need proof that the org owns the email's domain.
        let verified: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM org_domains WHERE org_id = $1 AND domain = $2 AND verified_at IS NOT NULL",
        )
        .bind(org)
        .bind(email_domain(&email))
        .fetch_optional(&st.db)
        .await?;
        let uid = provision(
            &st,
            &slot,
            org,
            &cfg,
            &sub,
            &email,
            &display,
            verified.is_some(),
        )
        .await?;
        slot.update(|a| a.action = Some("auth.login.oidc".into()));
        // Group sync from the verified ID-token claims (login only, never connect).
        if let Some(path) = crate::identity::oidc_presets::groups_claim(&st, org).await? {
            let names = crate::identity::oidc_presets::extract_groups(&claims, &path);
            crate::identity::groups::sync_external(&st.db, org, uid, "oidc", &names).await?;
        }
        uid
    };
    let (sid, _csrf) =
        auth::create_session_for(&st, uid, "oidc", Some(&cfg.issuer), Some(org)).await?;
    slot.update(|a| {
        a.actor_id = Some(uid);
        a.detail = Some(serde_json::json!({ "issuer": cfg.issuer }));
    });
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    resp.headers_mut()
        .append(header::SET_COOKIE, auth::session_cookie(&st, &sid));
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, "", 0));
    Ok(resp)
}

/// Identity asserted by a validated ID token.
pub(crate) struct Verified {
    pub(crate) sub: String,
    pub(crate) email: String,
    pub(crate) display: String,
    /// Google Workspace domain (`hd`), if the token carries one.
    pub(crate) hd: Option<String>,
    /// The verified ID-token payload (for group claims).
    pub(crate) claims: serde_json::Value,
}

/// How an Entra ID (Microsoft) token's email is judged.
pub(crate) struct VerifyPolicy {
    /// The issuer is Entra ID: honour `xms_edov` and (below) the tenant-issued rule.
    pub(crate) entra: bool,
    /// The configured tenant id; the token's `tid` must equal it, and its email is then
    /// accepted as verified (Entra tokens carry no `email_verified` by default).
    pub(crate) tenant: Option<String>,
}

pub(crate) fn is_guid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// `(is Entra, tenant id)` for an issuer like `https://login.microsoftonline.com/{tid}/v2.0`.
/// `force` marks the operator-configured Microsoft provider (whose authority may be custom).
pub(crate) fn entra_tenant(issuer: &str, force: bool) -> (bool, Option<String>) {
    let Ok(u) = url::Url::parse(issuer) else {
        return (false, None);
    };
    let entra = force || u.host_str() == Some("login.microsoftonline.com");
    let tenant = u
        .path_segments()
        .and_then(|mut p| p.next())
        .filter(|t| is_guid(t))
        .map(str::to_lowercase);
    (entra, if entra { tenant } else { None })
}

/// Per-org IdP checks beyond the ID token: Google accounts must belong to a Workspace domain
/// equal to the email's domain (a personal Gmail has no `hd`), so a shared multi-tenant issuer
/// does not stand for "this organization's directory".
pub(crate) fn idp_binding_ok(issuer: &str, v: &Verified) -> Result<(), &'static str> {
    let host = url::Url::parse(issuer)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string));
    if host.as_deref() == Some("accounts.google.com") {
        return match &v.hd {
            Some(hd) if hd.eq_ignore_ascii_case(email_domain(&v.email)) => Ok(()),
            _ => Err("workspace_domain_required"),
        };
    }
    Ok(())
}

/// The (already signature-verified) JWT payload as JSON, for claims the typed API drops.
fn jwt_payload(id_token: &openidconnect::core::CoreIdToken) -> serde_json::Value {
    use base64::Engine;
    serde_json::to_value(id_token)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .and_then(|jwt| jwt.split('.').nth(1).map(str::to_string))
        .and_then(|p| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(p)
                .ok()
        })
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::Value::Null)
}

/// Exchange the code (PKCE) and fully validate the ID token; requires a verified email.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn exchange_and_verify(
    _st: &Shared,
    slot: &AuditSlot,
    client: &ConfiguredClient,
    g: &Guarded,
    code: String,
    verifier: String,
    nonce: String,
    policy: &VerifyPolicy,
) -> ApiResult<Verified> {
    let verifier = PkceCodeVerifier::new(verifier);
    let nonce = Nonce::new(nonce);

    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|_| AppError::Internal("token endpoint missing".into()))?
        .set_pkce_verifier(verifier)
        .request_async(g)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "oidc token exchange failed");
            deny(slot, "token_exchange_failed", false)
        })?;
    let id_token = tokens
        .id_token()
        .ok_or_else(|| deny(slot, "no_id_token", false))?;
    let id_verifier = client.id_token_verifier();
    let claims = id_token.claims(&id_verifier, &nonce).map_err(|e| {
        tracing::warn!(error = %e, "id token rejected");
        deny(slot, "id_token_invalid", false)
    })?;
    if let Some(expected_hash) = claims.access_token_hash() {
        let alg = id_token
            .signing_alg()
            .map_err(|_| deny(slot, "at_hash_alg", false))?;
        let key = id_token
            .signing_key(&id_verifier)
            .map_err(|_| deny(slot, "at_hash_key", false))?;
        let actual = AccessTokenHash::from_token(tokens.access_token(), alg, key)
            .map_err(|_| deny(slot, "at_hash_compute", false))?;
        if actual != *expected_hash {
            return Err(deny(slot, "at_hash_mismatch", false));
        }
    }

    let sub = claims.subject().as_str().to_string();
    let email_raw = claims
        .email()
        .map(|e| e.as_str().to_string())
        .ok_or_else(|| deny(slot, "no_email", true))?;
    let extra = jwt_payload(id_token);
    let mut trusted = claims.email_verified() == Some(true);
    if policy.entra {
        let tid = extra["tid"].as_str().map(str::to_lowercase);
        if let Some(want) = &policy.tenant {
            if tid.as_deref() != Some(want.as_str()) {
                return Err(deny(slot, "tenant_mismatch", true));
            }
            // Issued by the configured tenant: its directory vouches for the address.
            trusted = true;
        }
        // Entra's "email domain owner verified" claim.
        trusted |= matches!(&extra["xms_edov"], serde_json::Value::Bool(true))
            || extra["xms_edov"].as_str() == Some("1");
    }
    if !trusted {
        return Err(deny(slot, "email_not_verified", true));
    }
    let hd = extra["hd"].as_str().map(str::to_string);
    let email = auth::normalize_email(&email_raw).map_err(|_| deny(slot, "bad_email", true))?;
    let display = claims
        .name()
        .and_then(|n| n.get(None))
        .map(|n| n.as_str().to_string())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| email.clone());
    slot.update(|a| a.actor = Some(email.clone()));
    Ok(Verified {
        sub,
        email,
        display,
        hd,
        claims: extra,
    })
}

fn oidc_provider(issuer: &str) -> String {
    format!("oidc:{issuer}")
}

/// Bind the IdP identity `(issuer, sub)` to the account that started a connect flow.
/// The identity must come from the org's own directory: its email domain must be on the
/// org's allow-list (when set); the caller has already checked the `hd` / `tid` claims.
async fn finish_connect(
    st: &Shared,
    slot: &AuditSlot,
    org: Uuid,
    cfg: &OrgOidc,
    uid: Uuid,
    sub: &str,
    email: &str,
) -> ApiResult<()> {
    let r = sqlx::query(
        "SELECT u.disabled,
                EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = $2 AND m.user_id = u.id) AS member
         FROM users u WHERE u.id = $1",
    )
    .bind(uid)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| deny(slot, "connect_user_missing", true))?;
    if r.try_get::<bool, _>("disabled")? || !r.try_get::<bool, _>("member")? {
        return Err(deny(slot, "connect_not_permitted", true));
    }
    let domains: Vec<String> = sqlx::query_scalar("SELECT allowed_domains FROM orgs WHERE id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    if !domains.is_empty() && !domains.iter().any(|x| x == email_domain(email)) {
        return Err(deny(slot, "domain_not_allowed", true));
    }
    let provider = oidc_provider(&cfg.issuer);
    let cur: Option<String> =
        sqlx::query_scalar("SELECT subject FROM identities WHERE user_id = $1 AND provider = $2")
            .bind(uid)
            .bind(&provider)
            .fetch_optional(&st.db)
            .await?;
    match cur {
        Some(s) if s == sub => return Ok(()),
        Some(_) => return Err(deny(slot, "account_already_linked", true)),
        None => {}
    }
    let done = sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, email, email_verified)
         VALUES ($1,$2,$3,$4,$5,true)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(&provider)
    .bind(sub)
    .bind(email)
    .execute(&st.db)
    .await;
    match done {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            if e.constraint() == Some("identities_user_provider") {
                Err(deny(slot, "account_already_linked", true))
            } else {
                Err(deny(slot, "identity_in_use", true))
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Find or create the local user for an OIDC identity. Never links by email.
#[allow(clippy::too_many_arguments)]
async fn provision(
    st: &Shared,
    slot: &AuditSlot,
    org: Uuid,
    cfg: &OrgOidc,
    sub: &str,
    email: &str,
    name: &str,
    domain_verified: bool,
) -> ApiResult<Uuid> {
    let provider = oidc_provider(&cfg.issuer);
    // 1. Known identity.
    if let Some(r) = sqlx::query(
        "SELECT u.id, u.disabled FROM identities i JOIN users u ON u.id = i.user_id
         WHERE i.provider = $1 AND i.host = '' AND i.subject = $2",
    )
    .bind(&provider)
    .bind(sub)
    .fetch_optional(&st.db)
    .await?
    {
        if r.try_get::<bool, _>("disabled")? {
            return Err(deny(slot, "user_disabled", true));
        }
        let uid: Uuid = r.try_get("id")?;
        let member: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM org_members WHERE org_id = $1 AND user_id = $2")
                .bind(org)
                .bind(uid)
                .fetch_optional(&st.db)
                .await?;
        if member.is_some() {
            return Ok(uid);
        }
        return jit_membership(st, slot, org, cfg, uid, domain_verified).await;
    }
    // 2. An account with this email exists: the IdP asserting the email proves nothing
    //    about who owns that account, so it is never linked here (use "connect SSO").
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE email = $1")
        .bind(email)
        .fetch_optional(&st.db)
        .await?;
    if exists.is_some() {
        return Err(deny(slot, "account_exists_connect_sso_first", true));
    }
    // 3. Just-in-time provisioning (only for a domain the org has proven it owns).
    if !cfg.jit_enabled || !domain_verified {
        return Err(deny(slot, "jit_not_permitted", true));
    }
    let uid = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO users (id, email, name, email_verified) VALUES ($1,$2,$3,true)")
        .bind(uid)
        .bind(email)
        .bind(name.chars().take(100).collect::<String>())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, email, email_verified)
         VALUES ($1,$2,$3,$4,$5,true)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(&provider)
    .bind(sub)
    .bind(email)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,$3)")
        .bind(org)
        .bind(uid)
        .bind(cfg.jit_role.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(uid)
}

async fn jit_membership(
    st: &Shared,
    slot: &AuditSlot,
    org: Uuid,
    cfg: &OrgOidc,
    uid: Uuid,
    domain_verified: bool,
) -> ApiResult<Uuid> {
    if !cfg.jit_enabled || !domain_verified {
        return Err(deny(slot, "jit_not_permitted", true));
    }
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(uid)
    .bind(cfg.jit_role.as_str())
    .execute(&st.db)
    .await?;
    Ok(uid)
}

// ------------------------------------------------------- config endpoints

/// OIDC configuration request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PutOidcReq {
    /// Issuer URL (https; http allowed for loopback only).
    pub issuer: String,
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret (stored encrypted, never returned).
    pub client_secret: String,
    /// Role for just-in-time provisioned users (admin, member or viewer; default viewer).
    pub jit_role: Option<OrgRole>,
    /// Whether to create users on first SSO login (default true; needs allowed domains).
    pub jit_enabled: Option<bool>,
}

/// OIDC configuration as returned to owners (no secret).
#[derive(Debug, Serialize, ToSchema)]
pub struct OidcOut {
    /// Issuer URL.
    pub issuer: String,
    /// Client id.
    pub client_id: String,
    /// JIT role.
    pub jit_role: OrgRole,
    /// JIT enabled.
    pub jit_enabled: bool,
    /// Redirect URI to register with the IdP.
    pub redirect_uri: String,
}

fn out(st: &Shared, c: &OrgOidc) -> OidcOut {
    OidcOut {
        issuer: c.issuer.clone(),
        client_id: c.client_id.clone(),
        jit_role: c.jit_role,
        jit_enabled: c.jit_enabled,
        redirect_uri: redirect_uri(st),
    }
}

/// Read the org's OIDC configuration (owner only; the secret is never returned).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/oidc", tag = "sso",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = OidcOut), (status = 404)))]
pub async fn get_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<OidcOut>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    Ok(Json(out(&st, &load_cfg(&st, org).await?)))
}

/// Create or replace the org's OIDC configuration (owner only).
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/oidc", request_body = PutOidcReq, tag = "sso",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = OidcOut), (status = 400)))]
pub async fn put_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<PutOidcReq>,
) -> ApiResult<Json<OidcOut>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    if !issuer_ok_with(
        &req.issuer,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    ) {
        return Err(AppError::bad(
            "issuer must be an https URL on a public host, without query or credentials",
        ));
    }
    if req.client_id.trim().is_empty()
        || req.client_id.len() > 512
        || req.client_secret.is_empty()
        || req.client_secret.len() > 2048
    {
        return Err(AppError::bad("client_id and client_secret are required"));
    }
    let jit_role = req.jit_role.unwrap_or(OrgRole::Viewer);
    if jit_role == OrgRole::Owner {
        return Err(AppError::bad("jit_role cannot be owner"));
    }
    let enc = crypto::encrypt(&st.cfg.secret_key, org.as_bytes(), &req.client_secret)?;
    let jit_enabled = req.jit_enabled.unwrap_or(true);
    sqlx::query(
        "INSERT INTO org_oidc (org_id, issuer, client_id, client_secret_enc, jit_role, jit_enabled)
         VALUES ($1,$2,$3,$4,$5,$6)
         ON CONFLICT (org_id) DO UPDATE SET issuer = EXCLUDED.issuer, client_id = EXCLUDED.client_id,
           client_secret_enc = EXCLUDED.client_secret_enc, jit_role = EXCLUDED.jit_role, jit_enabled = EXCLUDED.jit_enabled",
    )
    .bind(org)
    .bind(&req.issuer)
    .bind(req.client_id.trim())
    .bind(enc)
    .bind(jit_role.as_str())
    .bind(jit_enabled)
    .execute(&st.db)
    .await?;
    st.idp_cache.invalidate(org);
    ctx.slot.update(|a| {
        a.detail =
            Some(serde_json::json!({ "issuer": req.issuer, "client_id": req.client_id.trim() }))
    });
    Ok(Json(out(&st, &load_cfg(&st, org).await?)))
}

/// Remove the org's OIDC configuration (also turns off SSO enforcement).
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/oidc", tag = "sso",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 204), (status = 404)))]
pub async fn delete_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<StatusCode> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query("UPDATE orgs SET enforce_sso = false WHERE id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let r = sqlx::query("DELETE FROM org_oidc WHERE org_id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    st.idp_cache.invalidate(org);
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issuer_rules() {
        assert!(issuer_ok("https://login.example.com/realms/acme", false));
        assert!(issuer_ok("http://127.0.0.1:9000", true));
        assert!(issuer_ok("http://localhost:9000", true));
        // Loopback http is a development flag only.
        assert!(!issuer_ok("http://127.0.0.1:9000", false));
        assert!(!issuer_ok("http://localhost:9000", false));
        assert!(!issuer_ok("https://localhost", false));
        assert!(!issuer_ok("https://10.0.0.5/realms/x", false));
        assert!(!issuer_ok("http://idp.example.com", true));
        assert!(!issuer_ok("https://user:pw@idp.example.com", false));
        assert!(!issuer_ok("https://idp.example.com/?x=1", false));
        assert!(!issuer_ok("javascript:alert(1)", false));
        assert!(!issuer_ok("not a url", false));
    }

    #[test]
    fn extra_non_public_ranges_are_blocked() {
        for bad in [
            "fec0::1",             // site-local
            "::10.0.0.1",          // IPv4-compatible
            "::7f00:1",            // IPv4-compatible loopback
            "2002:0a00:0001::1",   // 6to4 of 10.0.0.1
            "2002:7f00:0001::1",   // 6to4 of 127.0.0.1
            "2002:a9fe:a9fe::1",   // 6to4 of 169.254.169.254
            "2001:0:4136:e378::1", // Teredo
            "64:ff9b::a00:1",      // NAT64
        ] {
            assert!(!ip_is_public(bad.parse().unwrap()), "{bad}");
        }
        // 6to4 of a public address stays public.
        assert!(ip_is_public("2002:0808:0808::1".parse().unwrap()));
    }

    #[test]
    fn entra_issuer_and_workspace_rules() {
        let t = "11111111-2222-3333-4444-555555555555";
        let (e, tid) = entra_tenant(
            &format!("https://login.microsoftonline.com/{t}/v2.0"),
            false,
        );
        assert!(e);
        assert_eq!(tid.as_deref(), Some(t));
        assert_eq!(
            entra_tenant("https://idp.example.com/x/v2.0", false),
            (false, None)
        );
        assert_eq!(
            entra_tenant("https://login.microsoftonline.com/contoso.com/v2.0", true),
            (true, None)
        );
        let v = |email: &str, hd: Option<&str>| Verified {
            sub: "s".into(),
            email: email.into(),
            display: "n".into(),
            hd: hd.map(str::to_string),
            claims: serde_json::Value::Null,
        };
        let g = "https://accounts.google.com";
        assert!(idp_binding_ok(g, &v("a@acme.com", Some("acme.com"))).is_ok());
        assert!(
            idp_binding_ok(g, &v("a@gmail.com", None)).is_err(),
            "personal accounts carry no hd"
        );
        assert!(idp_binding_ok(g, &v("a@acme.com", Some("evil.com"))).is_err());
        assert!(idp_binding_ok("https://idp.corp.example", &v("a@gmail.com", None)).is_ok());
    }

    #[test]
    fn public_address_classification() {
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!ip_is_public(bad.parse().unwrap()), "{bad}");
        }
        for ok in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(ip_is_public(ok.parse().unwrap()), "{ok}");
        }
    }

    #[tokio::test]
    async fn outbound_allow_list_is_exact_only() {
        let iss = url::Url::parse("https://ghe.corp.example").unwrap();
        let allow = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
        // Exact IP and CIDR entries exempt only what they name.
        assert!(
            check_outbound("https://10.1.2.3/api", &iss, false, &allow(&["10.1.2.3"]))
                .await
                .is_ok()
        );
        assert!(
            check_outbound("https://10.1.9.9/api", &iss, false, &allow(&["10.1.2.3"]))
                .await
                .is_err()
        );
        assert!(
            check_outbound(
                "https://10.1.9.9/api",
                &iss,
                false,
                &allow(&["10.1.0.0/16"])
            )
            .await
            .is_ok()
        );
        assert!(
            check_outbound(
                "https://10.2.0.1/api",
                &iss,
                false,
                &allow(&["10.1.0.0/16"])
            )
            .await
            .is_err()
        );
        assert!(
            check_outbound("https://192.168.0.1/", &iss, false, &allow(&["10.0.0.0/8"]))
                .await
                .is_err()
        );
        // A listed host name is exempt from the resolution check; a different name is not.
        assert!(
            check_outbound("https://localhost/x", &iss, false, &[])
                .await
                .is_err()
        );
        assert!(
            check_outbound("https://localhost/x", &iss, false, &allow(&["localhost"]))
                .await
                .is_ok()
        );
        assert!(
            check_outbound(
                "https://localhost/x",
                &iss,
                false,
                &allow(&["otherhost.example"])
            )
            .await
            .is_err()
        );
        // Exemptions never lift the https requirement or the credentials ban.
        assert!(
            check_outbound("http://10.1.2.3/", &iss, false, &allow(&["10.1.2.3"]))
                .await
                .is_err()
        );
        assert!(
            check_outbound("https://u:p@10.1.2.3/", &iss, false, &allow(&["10.1.2.3"]))
                .await
                .is_err()
        );
        assert!(issuer_ok_with(
            "https://10.1.2.3",
            false,
            &allow(&["10.0.0.0/8"])
        ));
        assert!(!issuer_ok_with("https://10.1.2.3", false, &[]));
    }

    #[tokio::test]
    async fn outbound_guard_blocks_internal_targets() {
        let iss = url::Url::parse("https://idp.example.com").unwrap();
        for t in [
            "http://idp.example.com/jwks",
            "https://127.0.0.1/jwks",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/x",
            "https://user:pw@8.8.8.8/x",
        ] {
            assert!(check_outbound(t, &iss, false, &[]).await.is_err(), "{t}");
        }
        assert!(
            check_outbound("https://8.8.8.8/jwks", &iss, false, &[])
                .await
                .is_ok()
        );
        // Dev mode: loopback http IdP, but only on its own origin.
        let dev = url::Url::parse("http://127.0.0.1:9000").unwrap();
        assert!(
            check_outbound("http://127.0.0.1:9000/jwks", &dev, true, &[])
                .await
                .is_ok()
        );
        assert!(
            check_outbound("http://127.0.0.1:9001/jwks", &dev, true, &[])
                .await
                .is_err()
        );
    }
}
