//! Operator-configured sign-in providers (GitHub, Google, Microsoft), the identity
//! model, and access rules mapped from GitHub organizations/teams.
//!
//! Accounts are keyed by the provider's stable subject (GitHub's numeric user id, the
//! OIDC `sub`), never by email: an existing account is never linked from a login
//! callback. Linking an additional identity needs a session ("connect").

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use openidconnect::core::CoreResponseType;
use openidconnect::{AuthenticationFlow, CsrfToken, Nonce, PkceCodeChallenge, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::{AuditSlot, ClientIp, Shared};
use crate::auth::{self, AuthCtx, LoginResp, UserOut, build_cookie, cookie_value};
use crate::config::ProviderCreds;
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::oidc::{self, OrgOidc, deny};
use crate::rbac::{self, Action, OrgRole, ResourceRef};

const LOGIN_COOKIE: &str = "rigel_login";
const FLOW_TTL_SECS: f64 = 600.0;
const MAX_LIVE_FLOWS: i64 = 5000;
const GH_SCOPES: &str = "read:user user:email read:org";

/// A platform login provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// GitHub (OAuth web flow + REST API).
    Github,
    /// Google (OIDC, fixed issuer).
    Google,
    /// Microsoft Entra ID (OIDC, fixed per-tenant issuer).
    Microsoft,
}

impl Provider {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "github" => Some(Self::Github),
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            _ => None,
        }
    }

    /// Wire / database name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Google => "google",
            Self::Microsoft => "microsoft",
        }
    }

    fn creds(self, st: &Shared) -> Option<&ProviderCreds> {
        match self {
            Self::Github => st.cfg.github.as_ref(),
            Self::Google => st.cfg.google.as_ref(),
            Self::Microsoft => st.cfg.microsoft.as_ref(),
        }
    }

    /// Cache key for the provider's discovery document.
    fn cache_key(self) -> Uuid {
        Uuid::from_u128(match self {
            Self::Github => 0x676974687562,
            Self::Google => 0x676f6f676c65,
            Self::Microsoft => 0x6d6963726f,
        })
    }
}

fn enabled(st: &Shared, p: &str) -> ApiResult<Provider> {
    let prov = Provider::parse(p).ok_or(AppError::NotFound)?;
    prov.creds(st).ok_or(AppError::NotFound)?;
    Ok(prov)
}

fn redirect_uri(st: &Shared, p: Provider) -> String {
    format!(
        "{}/api/v1/auth/{}/callback",
        st.cfg.public_url.trim_end_matches('/'),
        p.as_str()
    )
}

fn oidc_cfg(st: &Shared, p: Provider) -> ApiResult<OrgOidc> {
    let creds = p.creds(st).ok_or(AppError::NotFound)?;
    let issuer = match p {
        Provider::Google => st.cfg.google_issuer.clone(),
        Provider::Microsoft => st.cfg.microsoft_issuer.clone(),
        Provider::Github => return Err(AppError::NotFound),
    };
    Ok(OrgOidc {
        issuer,
        client_id: creds.client_id.clone(),
        client_secret: creds.client_secret.0.clone(),
        jit_role: OrgRole::Viewer,
        jit_enabled: false,
    })
}

// ------------------------------------------------------------ GitHub HTTP

fn gh_api(st: &Shared) -> String {
    if st.cfg.github_url == "https://github.com" {
        "https://api.github.com".into()
    } else {
        format!("{}/api/v3", st.cfg.github_url)
    }
}

/// One guarded GitHub request; returns the status and the JSON body (`Null` if not JSON).
async fn gh_call(
    st: &Shared,
    url: &str,
    bearer: Option<&str>,
    form: Option<String>,
) -> ApiResult<(u16, Value)> {
    let base = url::Url::parse(&st.cfg.github_url)
        .map_err(|_| AppError::Internal("bad RIGEL_GITHUB_URL".into()))?;
    oidc::check_outbound(
        url,
        &base,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    )
    .await
    .map_err(|e| {
        tracing::warn!(error = %e, "github request blocked");
        AppError::Internal("github endpoint not allowed".into())
    })?;
    let mut req = match form {
        Some(body) => st
            .http
            .post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body),
        None => st.http.get(url),
    }
    .header("accept", "application/json")
    .header("user-agent", "rigel-server")
    .header("x-github-api-version", "2022-11-28");
    if let Some(t) = bearer {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = req.send().await.map_err(|e| {
        tracing::warn!(error = %e, "github request failed");
        AppError::Internal("github request failed".into())
    })?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| AppError::Internal("github response unreadable".into()))?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(AppError::Internal("github response too large".into()));
    }
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// Ask GitHub whether `token` was issued to *this server's* OAuth app (and is still valid):
/// `POST <api>/applications/{client_id}/token` with the app's basic auth. Returns the
/// token's user `(id, login)`, or `None` for tokens of other apps, revoked or unknown tokens.
async fn gh_check_token(st: &Shared, token: &str) -> ApiResult<Option<(u64, String)>> {
    let creds = st.cfg.github.as_ref().ok_or(AppError::NotFound)?;
    let url = format!("{}/applications/{}/token", gh_api(st), creds.client_id);
    let base = url::Url::parse(&st.cfg.github_url)
        .map_err(|_| AppError::Internal("bad RIGEL_GITHUB_URL".into()))?;
    oidc::check_outbound(
        &url,
        &base,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    )
    .await
    .map_err(|e| {
        tracing::warn!(error = %e, "github request blocked");
        AppError::Internal("github endpoint not allowed".into())
    })?;
    let body = serde_json::json!({ "access_token": token }).to_string();
    let resp = st
        .http
        .post(&url)
        .basic_auth(&creds.client_id, Some(&creds.client_secret.0))
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("user-agent", "rigel-server")
        .header("x-github-api-version", "2022-11-28")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "github check-token failed");
            AppError::Internal("github request failed".into())
        })?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| AppError::Internal("github response unreadable".into()))?;
    if status != 200 || bytes.len() > 1024 * 1024 {
        // 404 = not a token of this app (or revoked); anything else is treated as "no".
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(v["user"]["id"]
        .as_u64()
        .zip(v["user"]["login"].as_str())
        .map(|(id, l)| (id, l.to_string())))
}

/// A provider-asserted identity.
struct Ident {
    subject: String,
    login: Option<String>,
    email: Option<String>,
    email_verified: bool,
    display: String,
    /// GitHub access token (kept encrypted for rule sync).
    token: Option<String>,
}

/// Resolve the GitHub user behind an access token (`GET /user`, `GET /user/emails`).
async fn gh_identity(st: &Shared, token: &str) -> ApiResult<Option<Ident>> {
    let api = gh_api(st);
    let (code, user) = gh_call(st, &format!("{api}/user"), Some(token), None).await?;
    let Some(id) = (code == 200).then(|| user["id"].as_u64()).flatten() else {
        return Ok(None);
    };
    let login = user["login"].as_str().map(str::to_string);
    let (code, emails) = gh_call(st, &format!("{api}/user/emails"), Some(token), None).await?;
    let email = (code == 200)
        .then(|| {
            emails.as_array().and_then(|a| {
                a.iter()
                    .find(|e| e["primary"] == true && e["verified"] == true)
                    .and_then(|e| e["email"].as_str().map(str::to_string))
            })
        })
        .flatten();
    let display = user["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string)
        .or_else(|| login.clone())
        .unwrap_or_else(|| format!("github-{id}"));
    Ok(Some(Ident {
        subject: id.to_string(),
        login,
        email_verified: email.is_some(),
        email,
        display,
        token: Some(token.to_string()),
    }))
}

// ------------------------------------------------------------ flow start

fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn start_flow(
    st: &Shared,
    ip: &str,
    p: Provider,
    connect_user: Option<Uuid>,
) -> ApiResult<(String, String)> {
    if !st.sso_throttle.allow(&format!("ip:{ip}")) {
        return Err(AppError::TooManyRequests);
    }
    sqlx::query("DELETE FROM login_flows WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM login_flows")
        .fetch_one(&st.db)
        .await?;
    if live >= MAX_LIVE_FLOWS {
        return Err(AppError::TooManyRequests);
    }
    let creds = p.creds(st).ok_or(AppError::NotFound)?;
    let redirect = redirect_uri(st, p);
    let (url, state, nonce, verifier) = match p {
        Provider::Github => {
            let state = crypto::random_token(32);
            let verifier = crypto::random_token(32);
            let mut u = url::Url::parse(&format!("{}/login/oauth/authorize", st.cfg.github_url))
                .map_err(|_| AppError::Internal("bad RIGEL_GITHUB_URL".into()))?;
            u.query_pairs_mut()
                .append_pair("client_id", &creds.client_id)
                .append_pair("redirect_uri", &redirect)
                .append_pair("scope", GH_SCOPES)
                .append_pair("state", &state)
                .append_pair("code_challenge", &pkce_challenge(&verifier))
                .append_pair("code_challenge_method", "S256");
            (u.to_string(), state, String::new(), verifier)
        }
        Provider::Google | Provider::Microsoft => {
            let cfg = oidc_cfg(st, p)?;
            let client = oidc::build_client(st, p.cache_key(), &cfg, redirect).await?;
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
            (
                url.to_string(),
                state.secret().clone(),
                nonce.secret().clone(),
                verifier.secret().clone(),
            )
        }
    };
    let binding = crypto::random_token(32);
    sqlx::query(
        "INSERT INTO login_flows (state_hash, provider, nonce, pkce_verifier, binding_hash, connect_user_id, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6, now() + make_interval(secs => $7))",
    )
    .bind(crypto::sha256(&state))
    .bind(p.as_str())
    .bind(&nonce)
    .bind(&verifier)
    .bind(crypto::sha256(&binding))
    .bind(connect_user)
    .bind(FLOW_TTL_SECS)
    .execute(&st.db)
    .await?;
    Ok((url, binding))
}

fn binding_cookie(st: &Shared, value: &str, max_age: i64) -> HeaderValue {
    build_cookie(
        LOGIN_COOKIE,
        value,
        max_age,
        st.cfg.cookie_secure,
        "Lax",
        "/api/v1/auth",
    )
}

/// Which sign-in methods this server offers.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProvidersOut {
    /// GitHub sign-in enabled.
    pub github: bool,
    /// Google sign-in enabled.
    pub google: bool,
    /// Microsoft sign-in enabled.
    pub microsoft: bool,
    /// Email + password login enabled.
    pub password: bool,
    /// Per-org OIDC (enterprise) enabled.
    pub org_sso: bool,
    /// GitHub OAuth client id (the desktop starts its device flow with this id).
    pub github_client_id: Option<String>,
}

/// Enabled sign-in providers (for the web UI and the desktop app).
#[utoipa::path(get, path = "/api/v1/auth/providers", tag = "auth", responses((status = 200, body = ProvidersOut)))]
pub async fn providers(State(st): State<Shared>) -> Json<ProvidersOut> {
    Json(ProvidersOut {
        github: st.cfg.github.is_some(),
        google: st.cfg.google.is_some(),
        microsoft: st.cfg.microsoft.is_some(),
        password: st.cfg.password_login,
        org_sso: st.cfg.enterprise_org_sso,
        github_client_id: st.cfg.github.as_ref().map(|g| g.client_id.clone()),
    })
}

/// Start sign-in: redirect to the provider.
#[utoipa::path(get, path = "/api/v1/auth/{provider}/login", tag = "auth",
    params(("provider" = String, Path, description = "github, google or microsoft")),
    responses((status = 302), (status = 404), (status = 429)))]
pub async fn login(
    State(st): State<Shared>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Path(p): Path<String>,
) -> ApiResult<Response> {
    let prov = enabled(&st, &p)?;
    let (url, binding) = start_flow(&st, &ip, prov, None).await?;
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut().insert(
        header::LOCATION,
        HeaderValue::from_str(&url).map_err(|_| AppError::Internal("bad auth url".into()))?,
    );
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, &binding, 600));
    Ok(resp)
}

/// Where to send the browser to link a provider identity to the caller's account.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectOut {
    /// Navigate the browser here.
    pub authorization_url: String,
}

/// Start "Connect": link a provider identity to the logged-in account.
#[utoipa::path(post, path = "/api/v1/auth/{provider}/connect", tag = "auth",
    params(("provider" = String, Path, description = "github, google or microsoft")),
    responses((status = 200, body = ConnectOut), (status = 401), (status = 404)))]
pub async fn connect(
    State(st): State<Shared>,
    ctx: AuthCtx,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Path(p): Path<String>,
) -> ApiResult<Response> {
    ctx.require_session()?;
    let prov = enabled(&st, &p)?;
    let (url, binding) = start_flow(&st, &ip, prov, Some(ctx.user_id)).await?;
    let mut resp = Json(ConnectOut {
        authorization_url: url,
    })
    .into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, &binding, 600));
    Ok(resp)
}

/// Provider callback parameters.
#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    /// Authorization code.
    pub code: Option<String>,
    /// State issued by the login/connect start.
    pub state: Option<String>,
    /// Error reported by the provider.
    pub error: Option<String>,
}

/// Finish sign-in or connect.
#[utoipa::path(get, path = "/api/v1/auth/{provider}/callback", tag = "auth",
    params(("provider" = String, Path, description = "github, google or microsoft")),
    responses((status = 302), (status = 401), (status = 403)))]
pub async fn callback(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    headers: HeaderMap,
    Path(p): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let prov = enabled(&st, &p)?;
    slot.update(|a| {
        a.force = true;
        a.action = Some(format!("auth.login.{}.failed", prov.as_str()));
    });
    if q.error.is_some() {
        return Err(deny(&slot, "provider_returned_error", false));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Err(deny(&slot, "missing_code_or_state", false));
    };
    // Single-use flow record, deleted on first lookup (replay, forgery and expiry all fail).
    let flow = sqlx::query(
        "DELETE FROM login_flows WHERE state_hash = $1 AND provider = $2
         RETURNING nonce, pkce_verifier, binding_hash, connect_user_id, (expires_at > now()) AS live",
    )
    .bind(crypto::sha256(&state))
    .bind(prov.as_str())
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| deny(&slot, "unknown_state", false))?;
    if !flow.try_get::<bool, _>("live")? {
        return Err(deny(&slot, "flow_expired", false));
    }
    let binding = cookie_value(&headers, LOGIN_COOKIE)
        .ok_or_else(|| deny(&slot, "missing_binding_cookie", false))?;
    let expected: Vec<u8> = flow.try_get("binding_hash")?;
    if !crypto::ct_eq(
        &hex::encode(crypto::sha256(&binding)),
        &hex::encode(expected),
    ) {
        return Err(deny(&slot, "binding_mismatch", false));
    }
    let verifier: String = flow.try_get("pkce_verifier")?;
    let connect_user: Option<Uuid> = flow.try_get("connect_user_id")?;

    let ident = match prov {
        Provider::Github => {
            let creds = prov.creds(&st).ok_or(AppError::NotFound)?;
            let form = {
                let mut f = url::form_urlencoded::Serializer::new(String::new());
                f.append_pair("client_id", &creds.client_id)
                    .append_pair("client_secret", &creds.client_secret.0)
                    .append_pair("code", &code)
                    .append_pair("redirect_uri", &redirect_uri(&st, prov))
                    .append_pair("code_verifier", &verifier);
                f.finish()
            };
            let url = format!("{}/login/oauth/access_token", st.cfg.github_url);
            let (_, body) = gh_call(&st, &url, None, Some(form)).await?;
            let token = body["access_token"]
                .as_str()
                .ok_or_else(|| deny(&slot, "token_exchange_failed", false))?
                .to_string();
            gh_identity(&st, &token)
                .await?
                .ok_or_else(|| deny(&slot, "github_user_unavailable", false))?
        }
        Provider::Google | Provider::Microsoft => {
            let cfg = oidc_cfg(&st, prov)?;
            let client =
                oidc::build_client(&st, prov.cache_key(), &cfg, redirect_uri(&st, prov)).await?;
            let g = oidc::guard(&st, &cfg)?;
            let v = oidc::exchange_and_verify(
                &st,
                &slot,
                &client,
                &g,
                code,
                verifier,
                flow.try_get("nonce")?,
            )
            .await?;
            Ident {
                subject: v.sub,
                login: None,
                email: Some(v.email),
                email_verified: true,
                display: v.display,
                token: None,
            }
        }
    };
    if let Some(e) = &ident.email {
        slot.update(|a| a.actor = Some(e.clone()));
    }
    let uid = match connect_user {
        Some(u) => {
            connect_identity(&st, &slot, prov, u, &ident).await?;
            slot.update(|a| a.action = Some(format!("auth.connect.{}", prov.as_str())));
            u
        }
        None => {
            let uid = login_identity(&st, &slot, prov, &ident).await?;
            slot.update(|a| a.action = Some(format!("auth.login.{}", prov.as_str())));
            uid
        }
    };
    after_github(&st, uid, &ident).await;
    let (sid, _csrf) = auth::create_session(&st, uid, prov.as_str(), None).await?;
    slot.update(|a| a.actor_id = Some(uid));
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    resp.headers_mut()
        .append(header::SET_COOKIE, auth::session_cookie(&st, &sid));
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, "", 0));
    Ok(resp)
}

/// Store the GitHub token and apply access rules (best effort: never blocks sign-in).
async fn after_github(st: &Shared, uid: Uuid, ident: &Ident) {
    let Some(token) = &ident.token else { return };
    if let Err(e) = store_token(st, uid, token).await {
        tracing::warn!(error = ?e, "could not store github token");
        return;
    }
    if let Err(e) = sync_user(st, uid, token, ident.login.as_deref().unwrap_or("")).await {
        tracing::warn!(error = ?e, "github rule sync failed");
    }
}

// ------------------------------------------------------- identity logic

fn connect_first() -> AppError {
    AppError::forbidden(
        "account_exists_connect_first: an account with this email already exists; sign in with \
         your existing method and use Connect to link this identity",
    )
}

/// Log in (or first-time create) the account for a provider identity. Never links by email.
async fn login_identity(st: &Shared, slot: &AuditSlot, p: Provider, id: &Ident) -> ApiResult<Uuid> {
    if let Some(r) = sqlx::query(
        "SELECT i.user_id, u.disabled FROM identities i JOIN users u ON u.id = i.user_id
         WHERE i.provider = $1 AND i.subject = $2",
    )
    .bind(p.as_str())
    .bind(&id.subject)
    .fetch_optional(&st.db)
    .await?
    {
        if r.try_get::<bool, _>("disabled")? {
            return Err(deny(slot, "user_disabled", true));
        }
        // The login name may change; the subject is the key. Refresh display data.
        sqlx::query(
            "UPDATE identities SET login = $3, email = COALESCE($4, email), email_verified = $5
             WHERE provider = $1 AND subject = $2",
        )
        .bind(p.as_str())
        .bind(&id.subject)
        .bind(&id.login)
        .bind(&id.email)
        .bind(id.email_verified)
        .execute(&st.db)
        .await?;
        let uid: Uuid = r.try_get("user_id")?;
        if let (Some(e), true) = (&id.email, id.email_verified) {
            capture_domain(st, uid, e).await?;
        }
        return Ok(uid);
    }
    let email = id
        .email
        .as_deref()
        .filter(|_| id.email_verified)
        .ok_or_else(|| deny(slot, "no_verified_email", true))
        .and_then(|e| auth::normalize_email(e).map_err(|_| deny(slot, "bad_email", true)))?;
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&st.db)
        .await?;
    if exists.is_some() {
        slot.update(|a| {
            a.detail = Some(serde_json::json!({ "reason": "account_exists_connect_first" }))
        });
        return Err(connect_first());
    }
    let uid = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(auth::SIGNUP_LOCK)
        .execute(&mut *tx)
        .await?;
    if !st.cfg.allow_signup {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&mut *tx)
            .await?;
        if n > 0 {
            let invited: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM org_invitations WHERE email = $1 AND status = 'pending' AND expires_at > now() LIMIT 1",
            )
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?;
            let ruled: Option<i32> = if p == Provider::Github {
                sqlx::query_scalar("SELECT 1 FROM github_rules LIMIT 1")
                    .fetch_optional(&mut *tx)
                    .await?
            } else {
                None
            };
            if invited.is_none() && ruled.is_none() {
                return Err(deny(slot, "signup_disabled", true));
            }
        }
    }
    sqlx::query("INSERT INTO users (id, email, name, email_verified) VALUES ($1,$2,$3,true)")
        .bind(uid)
        .bind(&email)
        .bind(id.display.chars().take(100).collect::<String>())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified)
         VALUES ($1,$2,$3,$4,$5,$6,true)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&id.login)
    .bind(&email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    capture_domain(st, uid, &email).await?;
    Ok(uid)
}

/// Domain capture (enterprise org SSO): a provider-verified email on an org's verified
/// domain joins that org as a viewer if the org enabled capture.
async fn capture_domain(st: &Shared, uid: Uuid, email: &str) -> ApiResult<()> {
    if !st.cfg.enterprise_org_sso {
        return Ok(());
    }
    let domain = email.rsplit('@').next().unwrap_or_default().to_lowercase();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role)
         SELECT o.id, $1, 'viewer' FROM org_domains d JOIN orgs o ON o.id = d.org_id
         WHERE d.domain = $2 AND d.verified_at IS NOT NULL AND o.domain_capture
         ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(&domain)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Attach a provider identity to an existing account (the caller started it logged in).
async fn connect_identity(
    st: &Shared,
    slot: &AuditSlot,
    p: Provider,
    uid: Uuid,
    id: &Ident,
) -> ApiResult<()> {
    let disabled: Option<bool> = sqlx::query_scalar("SELECT disabled FROM users WHERE id = $1")
        .bind(uid)
        .fetch_optional(&st.db)
        .await?;
    if disabled != Some(false) {
        return Err(deny(slot, "connect_not_permitted", true));
    }
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM identities WHERE provider = $1 AND subject = $2")
            .bind(p.as_str())
            .bind(&id.subject)
            .fetch_optional(&st.db)
            .await?;
    match owner {
        Some(o) if o == uid => return Ok(()),
        Some(_) => return Err(deny(slot, "identity_in_use", true)),
        None => {}
    }
    let r = sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&id.login)
    .bind(&id.email)
    .bind(id.email_verified)
    .execute(&st.db)
    .await;
    match r {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            Err(deny(slot, "account_already_linked", true))
        }
        Err(e) => Err(e.into()),
    }
}

/// A linked sign-in identity.
#[derive(Debug, Serialize, ToSchema)]
pub struct IdentityOut {
    /// Identity id.
    pub id: Uuid,
    /// Provider.
    pub provider: String,
    /// Provider-side login name (display only).
    pub login: Option<String>,
    /// Provider-asserted email (display only).
    pub email: Option<String>,
}

/// The caller's linked identities.
#[utoipa::path(get, path = "/api/v1/auth/identities", tag = "auth", responses((status = 200, body = Vec<IdentityOut>)))]
pub async fn list_identities(
    State(st): State<Shared>,
    ctx: AuthCtx,
) -> ApiResult<Json<Vec<IdentityOut>>> {
    ctx.require_scope(crate::rbac::Scope::Read)?;
    let rows = sqlx::query(
        "SELECT id, provider, login, email FROM identities WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(ctx.user_id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(IdentityOut {
            id: r.try_get("id")?,
            provider: r.try_get("provider")?,
            login: r.try_get("login")?,
            email: r.try_get("email")?,
        });
    }
    Ok(Json(out))
}

/// Unlink an identity; refused when it is the last way to sign in.
#[utoipa::path(delete, path = "/api/v1/auth/identities/{id}", tag = "auth",
    params(("id" = Uuid, Path, description = "Identity id")),
    responses((status = 204), (status = 404), (status = 409)))]
pub async fn unlink_identity(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.require_session()?;
    let mut tx = st.db.begin().await?;
    // Serialise concurrent unlinks of the same user's identities.
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(ctx.user_id)
        .execute(&mut *tx)
        .await?;
    let provider: String =
        sqlx::query_scalar("SELECT provider FROM identities WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(ctx.user_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    let others: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identities WHERE user_id = $1 AND id <> $2")
            .bind(ctx.user_id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let has_pw: bool =
        sqlx::query_scalar("SELECT password_hash IS NOT NULL FROM users WHERE id = $1")
            .bind(ctx.user_id)
            .fetch_one(&mut *tx)
            .await?;
    let pw_usable = has_pw && st.cfg.password_login;
    if others == 0 && !pw_usable {
        return Err(AppError::Conflict(
            "cannot unlink the last way to sign in".into(),
        ));
    }
    sqlx::query("DELETE FROM identities WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if provider == "github" {
        sqlx::query("DELETE FROM github_tokens WHERE user_id = $1")
            .bind(ctx.user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    ctx.slot.update(|a| {
        a.detail = Some(serde_json::json!({ "identity_id": id, "provider": provider }))
    });
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------ desktop/CLI token exchange

/// GitHub-token exchange request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct GithubTokenReq {
    /// A GitHub access token (e.g. from the device flow).
    pub access_token: String,
}

/// Exchange a GitHub access token for a Rigel session (desktop/CLI sign-in).
#[utoipa::path(post, path = "/api/v1/auth/github/token", request_body = GithubTokenReq, tag = "auth",
    responses((status = 200, body = LoginResp), (status = 401), (status = 403)))]
pub async fn github_token(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Json(req): Json<GithubTokenReq>,
) -> ApiResult<Response> {
    enabled(&st, "github")?;
    slot.update(|a| {
        a.force = true;
        a.action = Some("auth.login.github.failed".into());
    });
    if !st.sso_throttle.allow(&format!("ip:{ip}")) {
        return Err(AppError::TooManyRequests);
    }
    if req.access_token.is_empty() || req.access_token.len() > 512 {
        return Err(AppError::bad("access_token is required"));
    }
    // Only tokens issued to this server's own OAuth app are accepted: a token minted for any
    // other app the user authorized must not become a Rigel session.
    let (gh_id, gh_login) = gh_check_token(&st, &req.access_token)
        .await?
        .ok_or_else(|| deny(&slot, "github_token_rejected", false))?;
    let mut ident = gh_identity(&st, &req.access_token)
        .await?
        .ok_or_else(|| deny(&slot, "github_token_rejected", false))?;
    if ident.subject != gh_id.to_string() {
        return Err(deny(&slot, "github_token_mismatch", false));
    }
    ident.login = Some(gh_login);
    if let Some(e) = &ident.email {
        slot.update(|a| a.actor = Some(e.clone()));
    }
    let uid = login_identity(&st, &slot, Provider::Github, &ident).await?;
    after_github(&st, uid, &ident).await;
    let (sid, csrf) = auth::create_session(&st, uid, "github", None).await?;
    let u = sqlx::query("SELECT email, name FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&st.db)
        .await?;
    slot.update(|a| {
        a.action = Some("auth.login.github".into());
        a.actor_id = Some(uid);
    });
    let mut resp = Json(LoginResp {
        user: UserOut {
            id: uid,
            email: u.try_get("email")?,
            name: u.try_get("name")?,
        },
        csrf_token: csrf,
    })
    .into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, auth::session_cookie(&st, &sid));
    Ok(resp)
}

// ------------------------------------------------------ GitHub rule sync

async fn store_token(st: &Shared, uid: Uuid, token: &str) -> ApiResult<()> {
    let enc = crypto::encrypt(&st.cfg.secret_key, uid.as_bytes(), token)?;
    sqlx::query(
        "INSERT INTO github_tokens (user_id, access_token_enc) VALUES ($1,$2)
         ON CONFLICT (user_id) DO UPDATE SET access_token_enc = EXCLUDED.access_token_enc, updated_at = now()",
    )
    .bind(uid)
    .bind(enc)
    .execute(&st.db)
    .await?;
    Ok(())
}

async fn load_token(st: &Shared, uid: Uuid) -> ApiResult<Option<String>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT access_token_enc FROM github_tokens WHERE user_id = $1")
            .bind(uid)
            .fetch_optional(&st.db)
            .await?;
    enc.map(|e| crypto::decrypt(&st.cfg.secret_key, uid.as_bytes(), &e))
        .transpose()
}

/// The user's active GitHub org memberships (lowercase logins), or `None` if the token
/// is rejected / the API is unavailable (callers must then leave memberships alone).
async fn gh_orgs(st: &Shared, token: &str) -> ApiResult<Option<HashSet<String>>> {
    let api = gh_api(st);
    let mut out = HashSet::new();
    for page in 1..=5 {
        let url = format!("{api}/user/memberships/orgs?state=active&per_page=100&page={page}");
        let (code, body) = gh_call(st, &url, Some(token), None).await?;
        let Some(arr) = (code == 200).then(|| body.as_array()).flatten() else {
            return Ok(None);
        };
        for m in arr {
            if m["state"] == "active"
                && let Some(l) = m["organization"]["login"].as_str()
            {
                out.insert(l.to_lowercase());
            }
        }
        if arr.len() < 100 {
            break;
        }
    }
    Ok(Some(out))
}

async fn gh_in_team(st: &Shared, token: &str, gh_org: &str, team: &str, login: &str) -> bool {
    let url = format!(
        "{}/orgs/{gh_org}/teams/{team}/memberships/{login}",
        gh_api(st)
    );
    matches!(gh_call(st, &url, Some(token), None).await, Ok((200, b)) if b["state"] == "active")
}

struct Rule {
    org_id: Uuid,
    github_org: String,
    team: Option<String>,
    role: OrgRole,
}

async fn load_rules(st: &Shared, only_org: Option<Uuid>) -> ApiResult<Vec<Rule>> {
    let rows = sqlx::query(
        "SELECT org_id, github_org, team, role FROM github_rules WHERE ($1::uuid IS NULL OR org_id = $1)",
    )
    .bind(only_org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        if let Some(role) = OrgRole::parse(&r.try_get::<String, _>("role")?)
            && role != OrgRole::Owner
        {
            out.push(Rule {
                org_id: r.try_get("org_id")?,
                github_org: r.try_get("github_org")?,
                team: r.try_get("team")?,
                role,
            });
        }
    }
    Ok(out)
}

/// Apply every rule (optionally one org's) for one user using their own GitHub token.
async fn sync_with(
    st: &Shared,
    uid: Uuid,
    token: &str,
    login: &str,
    only_org: Option<Uuid>,
) -> ApiResult<()> {
    let rules = load_rules(st, only_org).await?;
    if rules.is_empty() {
        return Ok(());
    }
    let Some(orgs) = gh_orgs(st, token).await? else {
        return Ok(()); // token rejected or API down: leave memberships as they are
    };
    let mut by_org: std::collections::HashMap<Uuid, Option<OrgRole>> = Default::default();
    for r in &rules {
        let best = by_org.entry(r.org_id).or_insert(None);
        if !orgs.contains(&r.github_org) {
            continue;
        }
        let matched = match &r.team {
            None => true,
            Some(t) => gh_in_team(st, token, &r.github_org, t, login).await,
        };
        if matched && best.is_none_or(|b| r.role.rank() > b.rank()) {
            *best = Some(r.role);
        }
    }
    for (org, best) in by_org {
        apply_membership(st, uid, org, best).await?;
    }
    Ok(())
}

async fn sync_user(st: &Shared, uid: Uuid, token: &str, login: &str) -> ApiResult<()> {
    sync_with(st, uid, token, login, None).await
}

async fn apply_membership(
    st: &Shared,
    uid: Uuid,
    org: Uuid,
    best: Option<OrgRole>,
) -> ApiResult<()> {
    let cur: Option<String> =
        sqlx::query_scalar("SELECT source FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(uid)
            .fetch_optional(&st.db)
            .await?;
    match (best, cur.as_deref()) {
        (Some(role), None) => {
            sqlx::query(
                "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'github_rule')
                 ON CONFLICT DO NOTHING",
            )
            .bind(org)
            .bind(uid)
            .bind(role.as_str())
            .execute(&st.db)
            .await?;
        }
        (Some(role), Some("github_rule")) => {
            sqlx::query(
                "UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2 AND source = 'github_rule'",
            )
            .bind(org)
            .bind(uid)
            .bind(role.as_str())
            .execute(&st.db)
            .await?;
        }
        (None, Some("github_rule")) => remove_rule_member(st, org, uid).await?,
        _ => {} // manual memberships are never touched
    }
    Ok(())
}

async fn remove_rule_member(st: &Shared, org: Uuid, uid: Uuid) -> ApiResult<()> {
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM team_members WHERE user_id = $2 AND team_id IN (SELECT id FROM teams WHERE org_id = $1)")
        .bind(org)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM workspace_members WHERE user_id = $2 AND workspace_id IN (SELECT id FROM workspaces WHERE org_id = $1)")
        .bind(org)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM org_members WHERE org_id = $1 AND user_id = $2 AND source = 'github_rule'",
    )
    .bind(org)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Re-sync every user who has a stored GitHub token against one org's rules.
async fn sync_org(st: &Shared, org: Uuid) -> ApiResult<usize> {
    let rows = sqlx::query(
        "SELECT g.user_id, i.login FROM github_tokens g
         JOIN identities i ON i.user_id = g.user_id AND i.provider = 'github'
         ORDER BY g.updated_at DESC LIMIT 1000",
    )
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in &rows {
        let uid: Uuid = r.try_get("user_id")?;
        let login: Option<String> = r.try_get("login")?;
        if let Some(token) = load_token(st, uid).await? {
            sync_with(st, uid, &token, login.as_deref().unwrap_or(""), Some(org)).await?;
            n += 1;
        }
    }
    Ok(n)
}

// ------------------------------------------------------------ rule CRUD

/// A GitHub access rule.
#[derive(Debug, Serialize, ToSchema)]
pub struct RuleOut {
    /// Rule id.
    pub id: Uuid,
    /// GitHub organization login (lowercase).
    pub github_org: String,
    /// Optional team slug.
    pub team: Option<String>,
    /// Role granted (never owner).
    pub role: OrgRole,
}

/// New GitHub access rule.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RuleReq {
    /// GitHub organization login.
    pub github_org: String,
    /// Optional team slug within that GitHub org.
    pub team: Option<String>,
    /// Role to grant (admin, member or viewer).
    pub role: OrgRole,
}

fn gh_name_ok(s: &str, max: usize, extra: &[char]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || extra.contains(&c))
}

/// List the org's GitHub rules (owner only).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/github-rules", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<RuleOut>)))]
pub async fn list_rules(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<RuleOut>>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT id, github_org, team, role FROM github_rules WHERE org_id = $1 ORDER BY created_at",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(RuleOut {
            id: r.try_get("id")?,
            github_org: r.try_get("github_org")?,
            team: r.try_get("team")?,
            role: OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer),
        });
    }
    Ok(Json(out))
}

/// Create a rule. The caller must be an org owner who signed in with GitHub and is an
/// admin of that GitHub organization (so an org cannot claim a GitHub org it does not control).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/github-rules", request_body = RuleReq, tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 201, body = RuleOut), (status = 403)))]
pub async fn create_rule(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<RuleReq>,
) -> ApiResult<(StatusCode, Json<RuleOut>)> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    if st.cfg.github.is_none() {
        return Err(AppError::NotFound);
    }
    if req.role == OrgRole::Owner {
        return Err(AppError::bad("rules cannot grant the owner role"));
    }
    let github_org = req.github_org.trim().to_lowercase();
    let team = req
        .team
        .as_deref()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty());
    if !gh_name_ok(&github_org, 39, &[])
        || team
            .as_deref()
            .is_some_and(|t| !gh_name_ok(t, 100, &['_', '.']))
    {
        return Err(AppError::bad("invalid GitHub organization or team name"));
    }
    let token = load_token(&st, ctx.user_id).await?.ok_or_else(|| {
        AppError::forbidden(
            "sign in with GitHub first: a GitHub identity is required to create rules",
        )
    })?;
    let url = format!("{}/user/memberships/orgs/{github_org}", gh_api(&st));
    let (code, body) = gh_call(&st, &url, Some(&token), None).await?;
    if !(code == 200 && body["role"] == "admin" && body["state"] == "active") {
        return Err(AppError::forbidden(
            "you must be an admin of that GitHub organization",
        ));
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO github_rules (id, org_id, github_org, team, role, created_by) VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(id)
    .bind(org)
    .bind(&github_org)
    .bind(&team)
    .bind(req.role.as_str())
    .bind(ctx.user_id)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.detail = Some(serde_json::json!({ "rule_id": id, "github_org": github_org, "team": team, "role": req.role }))
    });
    Ok((
        StatusCode::CREATED,
        Json(RuleOut {
            id,
            github_org,
            team,
            role: req.role,
        }),
    ))
}

/// Delete a rule; memberships it created are revoked.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/github-rules/{id}", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("id" = Uuid, Path, description = "Rule id")),
    responses((status = 204), (status = 404)))]
pub async fn delete_rule(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let r = sqlx::query("DELETE FROM github_rules WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM github_rules WHERE org_id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    if left == 0 {
        let members: Vec<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM org_members WHERE org_id = $1 AND source = 'github_rule'",
        )
        .bind(org)
        .fetch_all(&st.db)
        .await?;
        for u in members {
            remove_rule_member(&st, org, u).await?;
        }
    } else {
        sync_org(&st, org).await?;
    }
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "rule_id": id })));
    Ok(StatusCode::NO_CONTENT)
}

/// Result of a manual sync.
#[derive(Debug, Serialize, ToSchema)]
pub struct SyncOut {
    /// Users re-evaluated with their stored GitHub token.
    pub users_synced: usize,
}

/// Re-evaluate the org's rules for every user with a stored GitHub token.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/github-rules/sync", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = SyncOut)))]
pub async fn sync_rules(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<SyncOut>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let n = sync_org(&st, org).await?;
    Ok(Json(SyncOut { users_synced: n }))
}
