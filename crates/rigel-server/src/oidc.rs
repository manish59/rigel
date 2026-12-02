//! OIDC single sign-on (authorization code flow with PKCE, state, nonce).
//!
//! The ID token is validated by the `openidconnect` crate: signature against the
//! provider's JWKS, issuer, audience, expiry and nonce. We additionally verify
//! `at_hash`, require a verified email, enforce the org's domain allow-list and
//! never link an OIDC identity to an account of a different org by email.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use openidconnect::core::{CoreClient, CoreProviderMetadata, CoreResponseType};
use openidconnect::{
    AccessTokenHash, AuthenticationFlow, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::{AuditSlot, Shared};
use crate::auth::{self, AuthCtx, build_cookie, cookie_value};
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{Action, OrgRole};

const BINDING_COOKIE: &str = "rigel_oidc";
const FLOW_TTL_SECS: f64 = 600.0;

/// Accept https issuers, and http only for loopback (local development / tests).
pub fn issuer_ok(s: &str) -> bool {
    let Ok(u) = url::Url::parse(s) else {
        return false;
    };
    if u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() {
        return false;
    }
    match (u.scheme(), u.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain("localhost"))) => true,
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

fn redirect_uri(st: &Shared) -> String {
    format!(
        "{}/api/v1/auth/oidc/callback",
        st.cfg.public_url.trim_end_matches('/')
    )
}

/// Stored OIDC settings of an org.
struct OrgOidc {
    issuer: String,
    client_id: String,
    client_secret: String,
    jit_role: OrgRole,
    jit_enabled: bool,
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

type ConfiguredClient = openidconnect::core::CoreClient<
    openidconnect::EndpointSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointMaybeSet,
    openidconnect::EndpointMaybeSet,
>;

async fn build_client(st: &Shared, cfg: &OrgOidc) -> ApiResult<ConfiguredClient> {
    let issuer =
        IssuerUrl::new(cfg.issuer.clone()).map_err(|_| AppError::Internal("bad issuer".into()))?;
    // Discovery verifies that the document's `issuer` equals the configured issuer.
    let meta = CoreProviderMetadata::discover_async(issuer, &st.http)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "oidc discovery failed");
            AppError::Internal("oidc discovery failed".into())
        })?;
    let redirect = RedirectUrl::new(redirect_uri(st))
        .map_err(|_| AppError::Internal("bad redirect uri".into()))?;
    Ok(CoreClient::from_provider_metadata(
        meta,
        ClientId::new(cfg.client_id.clone()),
        Some(ClientSecret::new(cfg.client_secret.clone())),
    )
    .set_redirect_uri(redirect))
}

/// Start the login: redirect to the IdP with state, nonce and a PKCE challenge.
#[utoipa::path(get, path = "/api/v1/auth/oidc/{org_slug}/login", tag = "auth",
    params(("org_slug" = String, Path, description = "Org slug")), responses((status = 302), (status = 404)))]
pub async fn login(State(st): State<Shared>, Path(slug): Path<String>) -> ApiResult<Response> {
    let org: Uuid = sqlx::query_scalar("SELECT id FROM orgs WHERE slug = $1")
        .bind(&slug)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let cfg = load_cfg(&st, org).await?;
    let client = build_client(&st, &cfg).await?;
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
    sqlx::query("DELETE FROM oidc_flows WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    sqlx::query(
        "INSERT INTO oidc_flows (state_hash, org_id, nonce, pkce_verifier, binding_hash, expires_at)
         VALUES ($1,$2,$3,$4,$5, now() + make_interval(secs => $6))",
    )
    .bind(crypto::sha256(state.secret()))
    .bind(org)
    .bind(nonce.secret())
    .bind(verifier.secret())
    .bind(crypto::sha256(&binding))
    .bind(FLOW_TTL_SECS)
    .execute(&st.db)
    .await?;
    let mut resp = StatusCode::FOUND.into_response();
    let loc = HeaderValue::from_str(url.as_str())
        .map_err(|_| AppError::Internal("bad auth url".into()))?;
    resp.headers_mut().insert(header::LOCATION, loc);
    // Lax: the IdP redirects back with a cross-site top-level navigation.
    resp.headers_mut().append(
        header::SET_COOKIE,
        build_cookie(
            BINDING_COOKIE,
            &binding,
            600,
            st.cfg.cookie_secure,
            "Lax",
            "/api/v1/auth/oidc",
        ),
    );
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

fn deny(slot: &AuditSlot, reason: &str, forbidden: bool) -> AppError {
    tracing::warn!(reason, "oidc login denied");
    slot.update(|a| a.detail = Some(serde_json::json!({ "reason": reason })));
    if forbidden {
        AppError::forbidden("SSO login is not permitted for this account")
    } else {
        AppError::Unauthorized
    }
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
         RETURNING org_id, nonce, pkce_verifier, binding_hash, (expires_at > now()) AS live",
    )
    .bind(crypto::sha256(&state))
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| deny(&slot, "unknown_state", false))?;
    if !flow.try_get::<bool, _>("live")? {
        return Err(deny(&slot, "flow_expired", false));
    }
    let org: Uuid = flow.try_get("org_id")?;
    slot.update(|a| a.chains = vec![org]);

    // The browser that started the flow must be the one finishing it (login CSRF).
    let binding = cookie_value(&headers, BINDING_COOKIE)
        .ok_or_else(|| deny(&slot, "missing_binding_cookie", false))?;
    let expected: Vec<u8> = flow.try_get("binding_hash")?;
    if !crypto::ct_eq(
        &hex::encode(crypto::sha256(&binding)),
        &hex::encode(expected),
    ) {
        return Err(deny(&slot, "binding_mismatch", false));
    }

    let cfg = load_cfg(&st, org).await?;
    let client = build_client(&st, &cfg).await?;
    let verifier = PkceCodeVerifier::new(flow.try_get::<String, _>("pkce_verifier")?);
    let nonce = Nonce::new(flow.try_get::<String, _>("nonce")?);

    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|_| AppError::Internal("token endpoint missing".into()))?
        .set_pkce_verifier(verifier)
        .request_async(&st.http)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "oidc token exchange failed");
            deny(&slot, "token_exchange_failed", false)
        })?;
    let id_token = tokens
        .id_token()
        .ok_or_else(|| deny(&slot, "no_id_token", false))?;
    let id_verifier = client.id_token_verifier();
    let claims = id_token.claims(&id_verifier, &nonce).map_err(|e| {
        tracing::warn!(error = %e, "id token rejected");
        deny(&slot, "id_token_invalid", false)
    })?;
    if let Some(expected_hash) = claims.access_token_hash() {
        let alg = id_token
            .signing_alg()
            .map_err(|_| deny(&slot, "at_hash_alg", false))?;
        let key = id_token
            .signing_key(&id_verifier)
            .map_err(|_| deny(&slot, "at_hash_key", false))?;
        let actual = AccessTokenHash::from_token(tokens.access_token(), alg, key)
            .map_err(|_| deny(&slot, "at_hash_compute", false))?;
        if actual != *expected_hash {
            return Err(deny(&slot, "at_hash_mismatch", false));
        }
    }

    let sub = claims.subject().as_str().to_string();
    let email_raw = claims
        .email()
        .map(|e| e.as_str().to_string())
        .ok_or_else(|| deny(&slot, "no_email", true))?;
    if claims.email_verified() != Some(true) {
        return Err(deny(&slot, "email_not_verified", true));
    }
    let email = auth::normalize_email(&email_raw).map_err(|_| deny(&slot, "bad_email", true))?;
    let display = claims
        .name()
        .and_then(|n| n.get(None))
        .map(|n| n.as_str().to_string())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| email.clone());
    slot.update(|a| a.actor = Some(email.clone()));

    let domains: Vec<String> = sqlx::query_scalar("SELECT allowed_domains FROM orgs WHERE id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    if !domains.is_empty()
        && !email
            .rsplit('@')
            .next()
            .is_some_and(|d| domains.iter().any(|x| x == d))
    {
        return Err(deny(&slot, "domain_not_allowed", true));
    }

    let uid = provision(
        &st,
        &slot,
        org,
        &cfg,
        &sub,
        &email,
        &display,
        !domains.is_empty(),
    )
    .await?;
    let (sid, _csrf) = auth::create_session(&st, uid, "oidc").await?;
    slot.update(|a| {
        a.action = Some("auth.login.oidc".into());
        a.actor_id = Some(uid);
        a.detail = Some(serde_json::json!({ "issuer": cfg.issuer }));
    });
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    resp.headers_mut()
        .append(header::SET_COOKIE, auth::session_cookie(&st, &sid));
    resp.headers_mut().append(
        header::SET_COOKIE,
        build_cookie(
            BINDING_COOKIE,
            "",
            0,
            st.cfg.cookie_secure,
            "Lax",
            "/api/v1/auth/oidc",
        ),
    );
    Ok(resp)
}

/// Find or create the local user for an OIDC identity.
#[allow(clippy::too_many_arguments)]
async fn provision(
    st: &Shared,
    slot: &AuditSlot,
    org: Uuid,
    cfg: &OrgOidc,
    sub: &str,
    email: &str,
    name: &str,
    domain_controlled: bool,
) -> ApiResult<Uuid> {
    // 1. Known identity.
    if let Some(r) =
        sqlx::query("SELECT id, disabled FROM users WHERE oidc_issuer = $1 AND oidc_sub = $2")
            .bind(&cfg.issuer)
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
        return jit_membership(st, slot, org, cfg, uid, domain_controlled).await;
    }
    // 2. Existing account with this email.
    if let Some(r) = sqlx::query("SELECT id, disabled, oidc_sub FROM users WHERE email = $1")
        .bind(email)
        .fetch_optional(&st.db)
        .await?
    {
        let uid: Uuid = r.try_get("id")?;
        if r.try_get::<bool, _>("disabled")?
            || r.try_get::<Option<String>, _>("oidc_sub")?.is_some()
        {
            return Err(deny(slot, "account_conflict", true));
        }
        // Link by email only if the account already belongs to this org: otherwise an IdP
        // admin of org B could take over accounts that belong to org A.
        let member: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM org_members WHERE org_id = $1 AND user_id = $2")
                .bind(org)
                .bind(uid)
                .fetch_optional(&st.db)
                .await?;
        if member.is_none() {
            return Err(deny(slot, "email_belongs_to_other_account", true));
        }
        sqlx::query(
            "UPDATE users SET oidc_issuer = $2, oidc_sub = $3 WHERE id = $1 AND oidc_sub IS NULL",
        )
        .bind(uid)
        .bind(&cfg.issuer)
        .bind(sub)
        .execute(&st.db)
        .await?;
        return Ok(uid);
    }
    // 3. Just-in-time provisioning (only with an explicit domain allow-list).
    if !cfg.jit_enabled || !domain_controlled {
        return Err(deny(slot, "jit_not_permitted", true));
    }
    let uid = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "INSERT INTO users (id, email, name, oidc_issuer, oidc_sub) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(uid)
    .bind(email)
    .bind(name.chars().take(100).collect::<String>())
    .bind(&cfg.issuer)
    .bind(sub)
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
    domain_controlled: bool,
) -> ApiResult<Uuid> {
    if !cfg.jit_enabled || !domain_controlled {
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
    ctx.authorize(&st, org, Action::OidcManage, None).await?;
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
    ctx.authorize(&st, org, Action::OidcManage, None).await?;
    if !issuer_ok(&req.issuer) {
        return Err(AppError::bad(
            "issuer must be an https URL without query or credentials",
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
    ctx.authorize(&st, org, Action::OidcManage, None).await?;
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
        assert!(issuer_ok("https://login.example.com/realms/acme"));
        assert!(issuer_ok("http://127.0.0.1:9000"));
        assert!(issuer_ok("http://localhost:9000"));
        assert!(!issuer_ok("http://idp.example.com"));
        assert!(!issuer_ok("https://user:pw@idp.example.com"));
        assert!(!issuer_ok("https://idp.example.com/?x=1"));
        assert!(!issuer_ok("javascript:alert(1)"));
        assert!(!issuer_ok("not a url"));
    }
}
