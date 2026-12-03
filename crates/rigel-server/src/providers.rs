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
/// Live (unexpired) login flows allowed per provider, so one provider cannot starve another.
const MAX_LIVE_FLOWS_PER_PROVIDER: i64 = 2000;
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

async fn oidc_cfg(st: &Shared, p: Provider) -> ApiResult<OrgOidc> {
    let creds = p.creds(st).ok_or(AppError::NotFound)?;
    let issuer = match p {
        Provider::Google => st.cfg.google_issuer.clone(),
        Provider::Microsoft => resolve_tenant_issuer(st, &st.cfg.microsoft_issuer).await?,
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

/// Resolved Entra issuers, by configured authority.
static TENANT_ISSUERS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);

/// `RIGEL_MICROSOFT_TENANT` may be a domain name; discovery reports the tenant's GUID issuer,
/// which is what ID tokens carry. Resolve the name once (and cache it) so the issuer check
/// and the `tid` check use the tenant id.
async fn resolve_tenant_issuer(st: &Shared, configured: &str) -> ApiResult<String> {
    let Ok(u) = url::Url::parse(configured) else {
        return Ok(configured.to_string());
    };
    // Only authorities of the form `<base>/{tenant}/v2.0` with a non-GUID tenant need resolving.
    let segs: Vec<&str> = u.path_segments().map(Iterator::collect).unwrap_or_default();
    if segs.len() != 2 || segs[1] != "v2.0" || segs[0].is_empty() || oidc::is_guid(segs[0]) {
        return Ok(configured.to_string());
    }
    if let Some(done) = TENANT_ISSUERS
        .lock()
        .ok()
        .and_then(|m| m.get(configured).cloned())
    {
        return Ok(done);
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        configured.trim_end_matches('/')
    );
    oidc::check_outbound(&url, &u, st.cfg.allow_insecure_idp, &st.cfg.outbound_allow)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "microsoft tenant lookup blocked");
            AppError::Internal("microsoft tenant lookup not allowed".into())
        })?;
    let doc: Value = st
        .http
        .get(&url)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "microsoft tenant lookup failed");
            AppError::Internal("microsoft tenant lookup failed".into())
        })?
        .bytes()
        .await
        .ok()
        .filter(|b| b.len() < 1024 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| AppError::Internal("microsoft tenant lookup unreadable".into()))?;
    let issuer = doc["issuer"].as_str().unwrap_or_default().to_string();
    let ok = url::Url::parse(&issuer).is_ok_and(|i| {
        let segs: Vec<&str> = i.path_segments().map(Iterator::collect).unwrap_or_default();
        i.origin() == u.origin() && segs.len() == 2 && oidc::is_guid(segs[0]) && segs[1] == "v2.0"
    });
    if !ok {
        return Err(AppError::Internal(
            "microsoft tenant did not resolve to a tenant id".into(),
        ));
    }
    if let Ok(mut m) = TENANT_ISSUERS.lock() {
        m.insert(configured.to_string(), issuer.clone());
    }
    Ok(issuer)
}

// ------------------------------------------------------------ GitHub HTTP

fn gh_api(st: &Shared) -> String {
    if st.cfg.github_url == "https://github.com" {
        "https://api.github.com".into()
    } else {
        format!("{}/api/v3", st.cfg.github_url)
    }
}

/// `host[:port]` of the configured GitHub instance: numeric ids are only meaningful per host.
fn gh_host(st: &Shared) -> String {
    url::Url::parse(&st.cfg.github_url)
        .ok()
        .and_then(|u| {
            u.host_str().map(|h| match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
        })
        .unwrap_or_default()
        .to_lowercase()
}

/// Identity namespace host: GitHub ids are scoped to their instance, other providers use ''.
fn identity_host(st: &Shared, p: Provider) -> String {
    if p == Provider::Github {
        gh_host(st)
    } else {
        String::new()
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
    if !st
        .sso_throttle
        .allow(&format!("ip:{}", auth::throttle_key(ip)))
    {
        return Err(AppError::TooManyRequests);
    }
    sqlx::query("DELETE FROM login_flows WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM login_flows WHERE provider = $1")
        .bind(p.as_str())
        .fetch_one(&st.db)
        .await?;
    if live >= MAX_LIVE_FLOWS_PER_PROVIDER {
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
            let cfg = oidc_cfg(st, p).await?;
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

fn login_cookie_name(st: &Shared) -> String {
    auth::binding_cookie_name(st.cfg.cookie_secure, LOGIN_COOKIE)
}

/// The pre-login binding cookie. Secure deployments use `__Host-` (Path=/), which a sibling
/// subdomain cannot plant (cookie tossing would otherwise enable login CSRF / connect hijack).
fn binding_cookie(st: &Shared, value: &str, max_age: i64) -> HeaderValue {
    build_cookie(
        &login_cookie_name(st),
        value,
        max_age,
        st.cfg.cookie_secure,
        "Lax",
        if st.cfg.cookie_secure {
            "/"
        } else {
            "/api/v1/auth"
        },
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
    let binding = cookie_value(&headers, &login_cookie_name(&st))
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
            let cfg = oidc_cfg(&st, prov).await?;
            let client =
                oidc::build_client(&st, prov.cache_key(), &cfg, redirect_uri(&st, prov)).await?;
            let g = oidc::guard(&st, &cfg)?;
            let (entra, tenant) = oidc::entra_tenant(&cfg.issuer, prov == Provider::Microsoft);
            let v = oidc::exchange_and_verify(
                &st,
                &slot,
                &client,
                &g,
                code,
                verifier,
                flow.try_get("nonce")?,
                &oidc::VerifyPolicy { entra, tenant },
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
    if let Err(e) = sync_with(st, uid, token, None).await {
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
    let host = identity_host(st, p);
    if let Some(r) = sqlx::query(
        "SELECT i.user_id, u.disabled FROM identities i JOIN users u ON u.id = i.user_id
         WHERE i.provider = $1 AND i.subject = $2 AND i.host IN ($3, '')",
    )
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&host)
    .fetch_optional(&st.db)
    .await?
    {
        if r.try_get::<bool, _>("disabled")? {
            return Err(deny(slot, "user_disabled", true));
        }
        // The login name may change; the subject is the key. Refresh display data.
        sqlx::query(
            "UPDATE identities SET login = $3, email = COALESCE($4, email), email_verified = $5, host = $6
             WHERE provider = $1 AND subject = $2 AND host IN ($6, '')",
        )
        .bind(p.as_str())
        .bind(&id.subject)
        .bind(&id.login)
        .bind(&id.email)
        .bind(id.email_verified)
        .bind(&host)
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
    // Closed signup admits a GitHub user only if they satisfy at least one rule. Decided
    // before the transaction: it calls GitHub and must not hold the signup lock.
    let ruled = match (&id.token, p) {
        (Some(t), Provider::Github) if !st.cfg.allow_signup => {
            matches_any_rule(st, t, &id.subject).await
        }
        _ => false,
    };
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
            if invited.is_none() && !ruled {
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
        "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified, host)
         VALUES ($1,$2,$3,$4,$5,$6,true,$7)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&id.login)
    .bind(&email)
    .bind(&host)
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
    let host = identity_host(st, p);
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM identities WHERE provider = $1 AND subject = $2 AND host IN ($3, '')",
    )
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&host)
    .fetch_optional(&st.db)
    .await?;
    match owner {
        Some(o) if o == uid => return Ok(()),
        Some(_) => return Err(deny(slot, "identity_in_use", true)),
        None => {}
    }
    let r = sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified, host)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(p.as_str())
    .bind(&id.subject)
    .bind(&id.login)
    .bind(&id.email)
    .bind(id.email_verified)
    .bind(&host)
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
        sqlx::query("DELETE FROM github_user_orgs WHERE user_id = $1")
            .bind(ctx.user_id)
            .execute(&mut *tx)
            .await?;
        // Without a GitHub identity nothing justifies rule-granted access any more.
        revoke_all_tx(&mut tx, ctx.user_id).await?;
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
    if !st
        .sso_throttle
        .allow(&format!("ip:{}", auth::throttle_key(&ip)))
    {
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

/// What GitHub says about a stored token.
enum View {
    /// GitHub definitively rejected the token (revoked grant, deleted account, other user).
    Rejected,
    /// GitHub could not answer (outage, rate limit, network): decide nothing.
    Unavailable,
    /// The user's current standing.
    Ok(GhView),
}

/// A user's active GitHub org and team memberships, by numeric id.
struct GhView {
    orgs: HashSet<i64>,
    teams: HashSet<i64>,
    /// `org/team-slug` names, for group mappings.
    team_names: Vec<String>,
}

/// Fetch every page of a GitHub list endpoint; `Err(true)` = token rejected (401),
/// `Err(false)` = no usable answer (including "too many pages to be sure").
async fn gh_list(st: &Shared, token: &str, path: &str) -> Result<Vec<Value>, bool> {
    let api = gh_api(st);
    let mut out = Vec::new();
    for page in 1..=10 {
        let url = format!("{api}{path}&page={page}");
        let Ok((code, body)) = gh_call(st, &url, Some(token), None).await else {
            return Err(false);
        };
        if code == 401 {
            return Err(true);
        }
        let Some(arr) = (code == 200).then(|| body.as_array()).flatten() else {
            return Err(false);
        };
        out.extend(arr.iter().cloned());
        if arr.len() < 100 {
            return Ok(out);
        }
    }
    Err(false)
}

/// Ask GitHub (with the user's own token) who the token belongs to and where they belong.
/// `subject` is the GitHub user id the token must still belong to.
async fn gh_view(st: &Shared, token: &str, subject: Option<&str>, need_teams: bool) -> View {
    let url = format!("{}/user", gh_api(st));
    let Ok((code, user)) = gh_call(st, &url, Some(token), None).await else {
        return View::Unavailable;
    };
    match code {
        200 => {}
        401 => return View::Rejected,
        _ => return View::Unavailable,
    }
    if let Some(s) = subject
        && user["id"].as_u64().map(|i| i.to_string()).as_deref() != Some(s)
    {
        return View::Rejected;
    }
    let orgs = match gh_list(
        st,
        token,
        "/user/memberships/orgs?state=active&per_page=100",
    )
    .await
    {
        Ok(v) => v
            .iter()
            .filter(|m| m["state"] == "active")
            .filter_map(|m| m["organization"]["id"].as_i64())
            .collect(),
        Err(true) => return View::Rejected,
        Err(false) => return View::Unavailable,
    };
    let (teams, team_names) = if need_teams {
        match gh_list(st, token, "/user/teams?per_page=100").await {
            Ok(v) => {
                let names = v
                    .iter()
                    .filter_map(|t| {
                        Some(format!(
                            "{}/{}",
                            t["organization"]["login"].as_str()?,
                            t["slug"].as_str()?
                        ))
                    })
                    .flat_map(|n| [n.to_lowercase(), n])
                    .collect();
                (v.iter().filter_map(|t| t["id"].as_i64()).collect(), names)
            }
            Err(true) => return View::Rejected,
            Err(false) => return View::Unavailable,
        }
    } else {
        (HashSet::new(), Vec::new())
    };
    View::Ok(GhView {
        orgs,
        teams,
        team_names,
    })
}

/// A rule resolved to GitHub's numeric ids on this server's GitHub host.
struct Rule {
    id: Uuid,
    org_id: Uuid,
    gh_org: i64,
    gh_team: Option<i64>,
    role: OrgRole,
}

impl Rule {
    fn matches(&self, v: &GhView) -> bool {
        v.orgs.contains(&self.gh_org) && self.gh_team.is_none_or(|t| v.teams.contains(&t))
    }
}

/// Resolved rules (optionally one org's). Rules whose GitHub ids are unknown, or were
/// resolved on another GitHub host, match nobody (fail closed).
async fn load_rules(st: &Shared, only_org: Option<Uuid>) -> ApiResult<Vec<Rule>> {
    let rows = sqlx::query(
        "SELECT id, org_id, github_org_id, team_id, role FROM github_rules
         WHERE ($1::uuid IS NULL OR org_id = $1) AND github_org_id IS NOT NULL
           AND github_host = $2 AND (team IS NULL OR team_id IS NOT NULL)",
    )
    .bind(only_org)
    .bind(gh_host(st))
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        if let Some(role) = OrgRole::parse(&r.try_get::<String, _>("role")?)
            && role != OrgRole::Owner
        {
            out.push(Rule {
                id: r.try_get("id")?,
                org_id: r.try_get("org_id")?,
                gh_org: r.try_get("github_org_id")?,
                gh_team: r.try_get("team_id")?,
                role,
            });
        }
    }
    Ok(out)
}

/// Does this GitHub user satisfy at least one rule anywhere? (Gate for closed signup.)
async fn matches_any_rule(st: &Shared, token: &str, subject: &str) -> bool {
    let Ok(rules) = load_rules(st, None).await else {
        return false;
    };
    if rules.is_empty() {
        return false;
    }
    let need_teams = rules.iter().any(|r| r.gh_team.is_some());
    match gh_view(st, token, Some(subject), need_teams).await {
        View::Ok(v) => rules.iter().any(|r| r.matches(&v)),
        _ => false,
    }
}

/// Apply every rule (optionally one org's) for one user using their own GitHub token.
/// A token GitHub rejects revokes the user's rule-granted memberships.
async fn sync_with(st: &Shared, uid: Uuid, token: &str, only_org: Option<Uuid>) -> ApiResult<()> {
    let rules = load_rules(st, only_org).await?;
    let subject: Option<String> = sqlx::query_scalar(
        "SELECT subject FROM identities WHERE user_id = $1 AND provider = 'github' AND host IN ($2, '')",
    )
    .bind(uid)
    .bind(gh_host(st))
    .fetch_optional(&st.db)
    .await?;
    let map_orgs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT org_id FROM org_group_mappings WHERE provider = 'github'",
    )
    .fetch_all(&st.db)
    .await?;
    let need_teams = rules.iter().any(|r| r.gh_team.is_some()) || !map_orgs.is_empty();
    let view = match gh_view(st, token, subject.as_deref(), need_teams).await {
        View::Ok(v) => v,
        View::Unavailable => return Ok(()), // outage: change nothing
        View::Rejected => {
            revoke_all(st, uid).await?;
            sqlx::query("DELETE FROM github_tokens WHERE user_id = $1")
                .bind(uid)
                .execute(&st.db)
                .await?;
            return Ok(());
        }
    };
    record_orgs(st, uid, &view.orgs).await?;
    let mut by_org: std::collections::HashMap<Uuid, Vec<&Rule>> = Default::default();
    for r in &rules {
        by_org.entry(r.org_id).or_default().push(r);
    }
    for (org, rs) in by_org {
        let matched: Vec<&Rule> = rs.into_iter().filter(|r| r.matches(&view)).collect();
        apply_membership(st, uid, org, &matched).await?;
    }
    for org in map_orgs {
        crate::identity::groups::sync_external(&st.db, org, uid, "github", &view.team_names)
            .await?;
    }
    sqlx::query("UPDATE github_tokens SET last_sync_at = now() WHERE user_id = $1")
        .bind(uid)
        .execute(&st.db)
        .await?;
    Ok(())
}

/// Remember which GitHub orgs the user is in (so a sync only evaluates plausible users).
async fn record_orgs(st: &Shared, uid: Uuid, orgs: &HashSet<i64>) -> ApiResult<()> {
    let ids: Vec<i64> = orgs.iter().copied().collect();
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM github_user_orgs WHERE user_id = $1")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO github_user_orgs (user_id, github_org_id) SELECT $1, unnest($2::bigint[])",
    )
    .bind(uid)
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// Remove a rule-granted membership (and the grants hanging off it). Manual memberships and
/// owners are never touched: the `source`/`role` predicates are the last-owner guard, and a
/// concurrent promotion (which flips `source`) makes the delete a no-op.
async fn remove_rule_member_tx(tx: &mut Tx<'_>, org: Uuid, uid: Uuid) -> ApiResult<bool> {
    let gone = sqlx::query(
        "DELETE FROM org_members WHERE org_id = $1 AND user_id = $2
         AND source = 'github_rule' AND role <> 'owner'",
    )
    .bind(org)
    .bind(uid)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    if gone {
        sqlx::query("DELETE FROM team_members WHERE user_id = $2 AND team_id IN (SELECT id FROM teams WHERE org_id = $1)")
            .bind(org)
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM workspace_members WHERE user_id = $2 AND workspace_id IN (SELECT id FROM workspaces WHERE org_id = $1)")
            .bind(org)
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "DELETE FROM github_rule_grants WHERE user_id = $2
             AND rule_id IN (SELECT id FROM github_rules WHERE org_id = $1)",
        )
        .bind(org)
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    }
    Ok(gone)
}

/// Drop every rule-granted membership of a user (GitHub identity unlinked or token rejected).
async fn revoke_all_tx(tx: &mut Tx<'_>, uid: Uuid) -> ApiResult<()> {
    let orgs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT org_id FROM org_members WHERE user_id = $1 AND source = 'github_rule'",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    for org in orgs {
        remove_rule_member_tx(tx, org, uid).await?;
    }
    Ok(())
}

async fn revoke_all(st: &Shared, uid: Uuid) -> ApiResult<()> {
    let mut tx = st.db.begin().await?;
    revoke_all_tx(&mut tx, uid).await?;
    tx.commit().await?;
    Ok(())
}

/// Record which of the org's rules currently justify the user's membership.
async fn set_grants(tx: &mut Tx<'_>, uid: Uuid, org: Uuid, rules: &[Uuid]) -> ApiResult<()> {
    sqlx::query(
        "DELETE FROM github_rule_grants WHERE user_id = $1
         AND rule_id IN (SELECT id FROM github_rules WHERE org_id = $2)",
    )
    .bind(uid)
    .bind(org)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO github_rule_grants (rule_id, user_id) SELECT unnest($1::uuid[]), $2")
        .bind(rules)
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Reconcile one user's rule-granted membership in one org with the rules they match.
async fn apply_membership(st: &Shared, uid: Uuid, org: Uuid, matched: &[&Rule]) -> ApiResult<()> {
    let best = matched.iter().map(|r| r.role).max_by_key(|r| r.rank());
    let mut tx = st.db.begin().await?;
    let cur: Option<(String, String)> = sqlx::query_as(
        "SELECT source, role FROM org_members WHERE org_id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(org)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = matched.iter().map(|r| r.id).collect();
    match (best, cur.as_ref().map(|(s, r)| (s.as_str(), r.as_str()))) {
        (Some(role), None) => {
            sqlx::query(
                "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'github_rule')
                 ON CONFLICT DO NOTHING",
            )
            .bind(org)
            .bind(uid)
            .bind(role.as_str())
            .execute(&mut *tx)
            .await?;
            set_grants(&mut tx, uid, org, &ids).await?;
        }
        (Some(role), Some(("github_rule", cur_role))) if cur_role != "owner" => {
            sqlx::query(
                "UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2
                 AND source = 'github_rule' AND role <> 'owner'",
            )
            .bind(org)
            .bind(uid)
            .bind(role.as_str())
            .execute(&mut *tx)
            .await?;
            set_grants(&mut tx, uid, org, &ids).await?;
        }
        (None, Some(("github_rule", _))) => {
            remove_rule_member_tx(&mut tx, org, uid).await?;
        }
        _ => {} // manual memberships and owners are never touched
    }
    tx.commit().await?;
    Ok(())
}

/// Pause between users so a sync never hammers GitHub or the database.
const SYNC_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Evaluate one user, logging (never propagating) any failure. Returns whether it ran.
async fn sync_user_logged(st: &Shared, uid: Uuid, only_org: Option<Uuid>) -> bool {
    let token = match load_token(st, uid).await {
        Ok(Some(t)) => t,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(user = %uid, error = ?e, "github token unreadable; skipping user");
            return false;
        }
    };
    match sync_with(st, uid, &token, only_org).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(user = %uid, error = ?e, "github rule sync failed for user; skipping");
            false
        }
    }
}

/// Remove rule members whose GitHub grant can no longer be checked (no stored token).
async fn drop_unverifiable(st: &Shared, only_org: Option<Uuid>) -> ApiResult<()> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT m.org_id, m.user_id FROM org_members m
         WHERE m.source = 'github_rule' AND ($1::uuid IS NULL OR m.org_id = $1)
           AND NOT EXISTS (SELECT 1 FROM github_tokens t WHERE t.user_id = m.user_id)",
    )
    .bind(only_org)
    .fetch_all(&st.db)
    .await?;
    for (org, uid) in rows {
        let mut tx = st.db.begin().await?;
        remove_rule_member_tx(&mut tx, org, uid).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Re-evaluate the users who can match one org's rules: its current rule members and users
/// last seen in the rules' GitHub orgs. Capped, throttled; one user's failure is skipped.
async fn sync_org(st: &Shared, org: Uuid) -> ApiResult<usize> {
    backfill_rules(st, Some(org)).await;
    drop_unverifiable(st, Some(org)).await?;
    let users: Vec<Uuid> = sqlx::query_scalar(
        "SELECT g.user_id FROM github_tokens g JOIN users u ON u.id = g.user_id
         WHERE NOT u.disabled AND (
            g.user_id IN (SELECT user_id FROM org_members WHERE org_id = $1 AND source = 'github_rule')
            OR g.user_id IN (SELECT uo.user_id FROM github_user_orgs uo
                             JOIN github_rules r ON r.github_org_id = uo.github_org_id WHERE r.org_id = $1))
         ORDER BY g.last_sync_at NULLS FIRST LIMIT 500",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for uid in users {
        if sync_user_logged(st, uid, Some(org)).await {
            n += 1;
        }
        tokio::time::sleep(SYNC_PAUSE).await;
    }
    Ok(n)
}

/// Re-evaluate every user with a stored GitHub token against all rules (the periodic job).
/// Returns how many users were evaluated.
pub async fn sync_all(st: &Shared) -> usize {
    backfill_rules(st, None).await;
    if let Err(e) = drop_unverifiable(st, None).await {
        tracing::warn!(error = ?e, "dropping unverifiable rule members failed");
    }
    let users: Vec<Uuid> = match sqlx::query_scalar(
        "SELECT g.user_id FROM github_tokens g JOIN users u ON u.id = g.user_id
         WHERE NOT u.disabled ORDER BY g.last_sync_at NULLS FIRST LIMIT 5000",
    )
    .fetch_all(&st.db)
    .await
    {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(error = ?e, "github sync could not list users");
            return 0;
        }
    };
    let mut n = 0;
    for uid in users {
        if sync_user_logged(st, uid, None).await {
            n += 1;
        }
        tokio::time::sleep(SYNC_PAUSE).await;
    }
    n
}

/// Start the periodic GitHub sync (`RIGEL_GITHUB_SYNC_INTERVAL_SECS`, default 24h; 0 = off)
/// and the sweep of expired login flows.
pub fn spawn_background(st: Shared) {
    let every = st.cfg.github_sync_interval;
    if st.cfg.github.is_none() || every.is_zero() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let n = sync_all(&st).await;
            tracing::info!(users = n, "periodic github rule sync finished");
            let _ = sqlx::query("DELETE FROM login_flows WHERE expires_at < now()")
                .execute(&st.db)
                .await;
        }
    });
}

/// Resolve legacy rules (no GitHub ids yet) through the creating owner's own token, which
/// must still show them as an admin of that GitHub org. Unresolvable rules stay inert.
async fn backfill_rules(st: &Shared, only_org: Option<Uuid>) {
    let Ok(rows) = sqlx::query(
        "SELECT id, github_org, team, created_by FROM github_rules
         WHERE github_host IS NULL AND created_by IS NOT NULL AND ($1::uuid IS NULL OR org_id = $1)",
    )
    .bind(only_org)
    .fetch_all(&st.db)
    .await
    else {
        return;
    };
    for r in &rows {
        let (Ok(id), Ok(name), Ok(creator)) = (
            r.try_get::<Uuid, _>("id"),
            r.try_get::<String, _>("github_org"),
            r.try_get::<Uuid, _>("created_by"),
        ) else {
            continue;
        };
        let team: Option<String> = r.try_get("team").unwrap_or(None);
        let Ok(Some(token)) = load_token(st, creator).await else {
            continue;
        };
        match resolve_rule_ids(st, &token, &name, team.as_deref()).await {
            Ok((org_id, team_id)) => {
                let _ = sqlx::query(
                    "UPDATE github_rules SET github_org_id = $2, team_id = $3, github_host = $4 WHERE id = $1",
                )
                .bind(id)
                .bind(org_id)
                .bind(team_id)
                .bind(gh_host(st))
                .execute(&st.db)
                .await;
            }
            Err(e) => {
                tracing::warn!(rule = %id, error = ?e, "could not resolve legacy github rule")
            }
        }
    }
}

/// Look up GitHub's numeric ids for a rule's org/team, requiring the caller (whose token is
/// used) to be an active admin of that GitHub org.
async fn resolve_rule_ids(
    st: &Shared,
    token: &str,
    gh_org: &str,
    team: Option<&str>,
) -> ApiResult<(i64, Option<i64>)> {
    let api = gh_api(st);
    let (code, body) = gh_call(
        st,
        &format!("{api}/user/memberships/orgs/{gh_org}"),
        Some(token),
        None,
    )
    .await?;
    if !(code == 200 && body["role"] == "admin" && body["state"] == "active") {
        return Err(AppError::forbidden(
            "you must be an admin of that GitHub organization",
        ));
    }
    let org_id = body["organization"]["id"]
        .as_i64()
        .ok_or_else(|| AppError::forbidden("GitHub did not return the organization id"))?;
    let team_id = match team {
        None => None,
        Some(t) => {
            let (code, b) = gh_call(
                st,
                &format!("{api}/orgs/{gh_org}/teams/{t}"),
                Some(token),
                None,
            )
            .await?;
            if code != 200 || b["organization"]["id"].as_i64() != Some(org_id) {
                return Err(AppError::bad(
                    "that team does not exist in the GitHub organization",
                ));
            }
            Some(
                b["id"]
                    .as_i64()
                    .ok_or_else(|| AppError::bad("GitHub did not return the team id"))?,
            )
        }
    };
    Ok((org_id, team_id))
}

// ------------------------------------------------------------ rule CRUD

/// A GitHub access rule.
#[derive(Debug, Serialize, ToSchema)]
pub struct RuleOut {
    /// Rule id.
    pub id: Uuid,
    /// GitHub organization login (lowercase; display only, matching uses GitHub's id).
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
/// The rule is stored against GitHub's numeric org/team ids.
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
    let (org_gh_id, team_gh_id) =
        resolve_rule_ids(&st, &token, &github_org, team.as_deref()).await?;
    let id = Uuid::new_v4();
    let ins = sqlx::query(
        "INSERT INTO github_rules (id, org_id, github_org, team, role, created_by, github_org_id, team_id, github_host)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(org)
    .bind(&github_org)
    .bind(&team)
    .bind(req.role.as_str())
    .bind(ctx.user_id)
    .bind(org_gh_id)
    .bind(team_gh_id)
    .bind(gh_host(&st))
    .execute(&st.db)
    .await;
    match ins {
        Ok(_) => {}
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AppError::Conflict("that rule already exists".into()));
        }
        Err(e) => return Err(e.into()),
    }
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

/// Delete a rule; memberships only it justified are revoked (no GitHub call needed).
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/github-rules/{id}", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("id" = Uuid, Path, description = "Rule id")),
    responses((status = 204), (status = 404)))]
pub async fn delete_rule(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let mut tx = st.db.begin().await?;
    let r = sqlx::query("DELETE FROM github_rules WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    // The deleted rule's grants cascaded away. Every rule member is now justified only by
    // the grants of the rules that remain: no grant -> removed, otherwise re-rolled.
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM org_members WHERE org_id = $1 AND source = 'github_rule' AND role <> 'owner'
         ORDER BY user_id FOR UPDATE",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    for uid in members {
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT r.role FROM github_rule_grants g JOIN github_rules r ON r.id = g.rule_id
             WHERE g.user_id = $1 AND r.org_id = $2",
        )
        .bind(uid)
        .bind(org)
        .fetch_all(&mut *tx)
        .await?;
        match roles
            .iter()
            .filter_map(|r| OrgRole::parse(r))
            .max_by_key(|r| r.rank())
        {
            None => {
                remove_rule_member_tx(&mut tx, org, uid).await?;
            }
            Some(role) => {
                sqlx::query(
                    "UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2
                     AND source = 'github_rule' AND role <> 'owner'",
                )
                .bind(org)
                .bind(uid)
                .bind(role.as_str())
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    tx.commit().await?;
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

/// Re-evaluate the org's rules for the users who can match them (throttled per org).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/github-rules/sync", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = SyncOut), (status = 429)))]
pub async fn sync_rules(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<SyncOut>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let slot: Option<i32> = sqlx::query_scalar(
        "UPDATE orgs SET github_sync_at = now() WHERE id = $1
         AND (github_sync_at IS NULL OR github_sync_at < now() - make_interval(secs => $2)) RETURNING 1",
    )
    .bind(org)
    .bind(st.cfg.github_manual_sync_interval.as_secs_f64())
    .fetch_optional(&st.db)
    .await?;
    if slot.is_none() {
        return Err(AppError::TooManyRequests);
    }
    let n = sync_org(&st, org).await?;
    Ok(Json(SyncOut { users_synced: n }))
}
