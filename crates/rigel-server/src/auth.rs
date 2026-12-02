//! Authentication (sessions, API tokens, CSRF) and the single authorization entry point.

use axum::Json;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::{AuditSlot, ClientIp, Shared};
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, Scope, WsRole};

/// How the caller authenticated.
#[derive(Debug, Clone)]
pub enum Via {
    /// Cookie session (CSRF-protected).
    Session {
        /// `password` or `oidc`.
        auth_method: String,
        /// Issuer of the IdP that authenticated the session (`oidc` sessions).
        oidc_issuer: Option<String>,
        /// Org whose SSO configuration minted the session (`oidc` sessions).
        oidc_org: Option<Uuid>,
        /// The session's CSRF token.
        csrf: String,
    },
    /// Personal API token.
    Token {
        /// Token id.
        id: Uuid,
        /// Capability ceiling.
        scope: Scope,
        /// Public prefix (for audit).
        prefix: String,
        /// How the session that minted the token authenticated.
        auth_method: String,
        /// Issuer of the IdP behind the minting session (`oidc` tokens).
        oidc_issuer: Option<String>,
        /// Org whose SSO configuration minted the minting session (`oidc` tokens).
        oidc_org: Option<Uuid>,
    },
}

/// An authenticated caller.
#[derive(Debug, Clone)]
pub struct AuthCtx {
    /// User id.
    pub user_id: Uuid,
    /// User email.
    pub email: String,
    /// Display name.
    pub name: String,
    /// Credential type.
    pub via: Via,
    /// Audit context for this request.
    pub slot: AuditSlot,
}

/// Result of a successful authorization check.
#[derive(Debug, Clone, Copy)]
pub struct Authz {
    /// Caller's org role.
    pub org_role: OrgRole,
    /// Caller's effective grant on the target workspace.
    pub ws_role: Option<WsRole>,
}

/// Name of the session cookie (`__Host-` prefixed when Secure).
pub fn session_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-rigel_session"
    } else {
        "rigel_session"
    }
}

/// Cookie name for a pre-login binding cookie: `__Host-` prefixed (Secure, Path=/, no Domain)
/// when cookies are Secure, so a sibling subdomain cannot plant one.
pub fn binding_cookie_name(secure: bool, base: &str) -> String {
    if secure {
        format!("__Host-{base}")
    } else {
        base.to_string()
    }
}

/// Throttle bucket for a client address: the /64 for IPv6 (one subscriber can hold a whole
/// /64), the address itself otherwise.
pub fn throttle_key(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        _ => ip.to_string(),
    }
}

/// Read one cookie from the request headers.
pub fn cookie_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Build a `Set-Cookie` header value.
pub fn build_cookie(
    name: &str,
    value: &str,
    max_age_secs: i64,
    secure: bool,
    same_site: &str,
    path: &str,
) -> HeaderValue {
    let mut c = format!(
        "{name}={value}; Path={path}; Max-Age={max_age_secs}; HttpOnly; SameSite={same_site}"
    );
    if secure {
        c.push_str("; Secure");
    }
    HeaderValue::from_str(&c).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn is_unsafe(m: &Method) -> bool {
    !matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn origin_ok(st: &Shared, parts: &Parts) -> bool {
    let Some(origin) = parts.headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let own = url::Url::parse(&st.cfg.public_url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    origin == own || st.cfg.cors_origins.iter().any(|o| o == origin)
}

impl FromRequestParts<Shared> for AuthCtx {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, st: &Shared) -> Result<Self, AppError> {
        let slot = parts
            .extensions
            .get::<AuditSlot>()
            .cloned()
            .unwrap_or_default();
        let ctx = authenticate(parts, st, slot.clone()).await?;
        let who = match &ctx.via {
            Via::Session { .. } => ctx.email.clone(),
            Via::Token { prefix, .. } => format!("{} (token {prefix})", ctx.email),
        };
        slot.update(|a| {
            a.actor_id = Some(ctx.user_id);
            a.actor = Some(who);
        });
        Ok(ctx)
    }
}

async fn authenticate(parts: &Parts, st: &Shared, slot: AuditSlot) -> Result<AuthCtx, AppError> {
    if let Some(h) = parts.headers.get(header::AUTHORIZATION) {
        let tok = h
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .filter(|t| t.starts_with("rgl_"))
            .ok_or(AppError::Unauthorized)?;
        let row = sqlx::query(
            "SELECT t.id, t.prefix, t.scope, t.auth_method, t.oidc_issuer, t.oidc_org_id, u.id AS uid, u.email, u.name
             FROM api_tokens t JOIN users u ON u.id = t.user_id
             WHERE t.token_hash = $1 AND t.expires_at > now() AND NOT u.disabled",
        )
        .bind(crypto::sha256(tok))
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
        let id: Uuid = row.try_get("id")?;
        let scope =
            Scope::parse(&row.try_get::<String, _>("scope")?).ok_or(AppError::Unauthorized)?;
        sqlx::query(
            "UPDATE api_tokens SET last_used_at = now()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        return Ok(AuthCtx {
            user_id: row.try_get("uid")?,
            email: row.try_get("email")?,
            name: row.try_get("name")?,
            via: Via::Token {
                id,
                scope,
                prefix: row.try_get("prefix")?,
                auth_method: row.try_get("auth_method")?,
                oidc_issuer: row.try_get("oidc_issuer")?,
                oidc_org: row.try_get("oidc_org_id")?,
            },
            slot,
        });
    }

    let name = session_cookie_name(st.cfg.cookie_secure);
    let sid = cookie_value(&parts.headers, name).ok_or(AppError::Unauthorized)?;
    let row = sqlx::query(
        "SELECT s.csrf_token, s.auth_method, s.oidc_issuer, s.oidc_org_id, u.id AS uid, u.email, u.name
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.id_hash = $1 AND s.expires_at > now()
           AND s.last_seen_at > now() - make_interval(secs => $2) AND NOT u.disabled",
    )
    .bind(crypto::sha256(&sid))
    .bind(st.cfg.session_idle.as_secs_f64())
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let csrf: String = row.try_get("csrf_token")?;
    if is_unsafe(&parts.method) {
        let sent = parts
            .headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !crypto::ct_eq(sent, &csrf) || !origin_ok(st, parts) {
            return Err(AppError::forbidden("CSRF validation failed"));
        }
    }
    sqlx::query("UPDATE sessions SET last_seen_at = now() WHERE id_hash = $1")
        .bind(crypto::sha256(&sid))
        .execute(&st.db)
        .await?;
    Ok(AuthCtx {
        user_id: row.try_get("uid")?,
        email: row.try_get("email")?,
        name: row.try_get("name")?,
        via: Via::Session {
            auth_method: row.try_get("auth_method")?,
            oidc_issuer: row.try_get("oidc_issuer")?,
            oidc_org: row.try_get("oidc_org_id")?,
            csrf,
        },
        slot,
    })
}

impl AuthCtx {
    /// Require a minimum token scope for non-org-scoped operations (sessions pass).
    pub fn require_scope(&self, need: Scope) -> ApiResult<()> {
        match &self.via {
            Via::Token { scope, .. } if *scope < need => {
                Err(AppError::forbidden("token scope is insufficient"))
            }
            _ => Ok(()),
        }
    }

    /// Require a cookie session (not an API token): used for credential-minting and
    /// consent actions that a leaked token must not be able to perform.
    pub fn require_session(&self) -> ApiResult<()> {
        match &self.via {
            Via::Session { .. } => Ok(()),
            Via::Token { .. } => Err(AppError::forbidden(
                "this action requires an interactive login session, not an API token",
            )),
        }
    }

    /// The single authorization gate: resolves the caller's org role (and workspace
    /// grant), enforces SSO and token scope, then applies the RBAC policy.
    /// Non-members get 404 so org ids cannot be probed.
    pub async fn authorize(
        &self,
        st: &Shared,
        org: Uuid,
        action: Action,
        ws: Option<Uuid>,
    ) -> ApiResult<Authz> {
        let row = sqlx::query(
            "SELECT m.role, o.enforce_sso, oo.issuer AS org_issuer
             FROM org_members m JOIN orgs o ON o.id = m.org_id
             LEFT JOIN org_oidc oo ON oo.org_id = o.id
             WHERE m.org_id = $1 AND m.user_id = $2",
        )
        .bind(org)
        .bind(self.user_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
        let org_role = OrgRole::parse(&row.try_get::<String, _>("role")?)
            .ok_or_else(|| AppError::Internal("bad role in db".into()))?;
        // With org SSO switched off server-wide a stored `enforce_sso` is inert: otherwise an
        // upgrade would lock the org out of the very endpoints needed to turn it off.
        let enforce_sso: bool = row.try_get::<bool, _>("enforce_sso")? && st.cfg.enterprise_org_sso;
        // Only members may write into the org's audit chain; outsiders land on the
        // platform chain (set nothing).
        self.slot.update(|a| a.chains = vec![org]);

        if enforce_sso {
            // The credential must have been minted by *this org's* IdP.
            let org_issuer: Option<String> = row.try_get("org_issuer")?;
            let (method, issuer, minted_by) = match &self.via {
                Via::Session {
                    auth_method,
                    oidc_issuer,
                    oidc_org,
                    ..
                }
                | Via::Token {
                    auth_method,
                    oidc_issuer,
                    oidc_org,
                    ..
                } => (auth_method.as_str(), oidc_issuer.as_deref(), *oidc_org),
            };
            // Same issuer is not enough (shared IdPs such as Google): the credential must
            // come from this org's own SSO configuration.
            if method != "oidc"
                || org_issuer.is_none()
                || issuer != org_issuer.as_deref()
                || minted_by != Some(org)
            {
                return Err(AppError::forbidden("this organization requires SSO login"));
            }
        }
        if let Via::Token { id, .. } = &self.via {
            let blocked: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM token_sso_blocks WHERE token_id = $1 AND org_id = $2",
            )
            .bind(id)
            .bind(org)
            .fetch_optional(&st.db)
            .await?;
            if blocked.is_some() {
                return Err(AppError::forbidden(
                    "this token predates SSO enforcement for the organization; create a new one after SSO login",
                ));
            }
        }
        if matches!(&self.via, Via::Token { scope, .. } if !rbac::scope_allows(*scope, action)) {
            return Err(AppError::forbidden("token scope is insufficient"));
        }

        let ws_role = match ws {
            None => None,
            Some(w) => {
                let exists = sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 AND org_id = $2")
                    .bind(w)
                    .bind(org)
                    .fetch_optional(&st.db)
                    .await?;
                if exists.is_none() {
                    return Err(AppError::NotFound);
                }
                effective_ws_role(st, w, self.user_id).await?
            }
        };

        if rbac::allowed(org_role, ws_role, action) {
            Ok(Authz { org_role, ws_role })
        } else if ws.is_some() && action == Action::WorkspaceRead {
            Err(AppError::NotFound)
        } else {
            Err(AppError::forbidden("insufficient permissions"))
        }
    }
}

/// Highest workspace role the user holds directly or through a team.
pub async fn effective_ws_role(st: &Shared, ws: Uuid, user: Uuid) -> ApiResult<Option<WsRole>> {
    let row = sqlx::query(
        "SELECT max(CASE role WHEN 'editor' THEN 2 ELSE 1 END) AS r FROM (
            SELECT role FROM workspace_members WHERE workspace_id = $1 AND user_id = $2
            UNION ALL
            SELECT wt.role FROM workspace_teams wt JOIN team_members tm ON tm.team_id = wt.team_id
            WHERE wt.workspace_id = $1 AND tm.user_id = $2) g",
    )
    .bind(ws)
    .bind(user)
    .fetch_one(&st.db)
    .await?;
    Ok(match row.try_get::<Option<i32>, _>("r")? {
        Some(2) => Some(WsRole::Editor),
        Some(_) => Some(WsRole::Viewer),
        None => None,
    })
}

/// Create a session and return `(cookie value, csrf token)`.
pub async fn create_session(
    st: &Shared,
    user: Uuid,
    method: &str,
    issuer: Option<&str>,
) -> ApiResult<(String, String)> {
    create_session_for(st, user, method, issuer, None).await
}

/// Like [`create_session`], recording the org whose SSO configuration authenticated it.
pub async fn create_session_for(
    st: &Shared,
    user: Uuid,
    method: &str,
    issuer: Option<&str>,
    org: Option<Uuid>,
) -> ApiResult<(String, String)> {
    let sid = crypto::random_token(32);
    let csrf = crypto::random_token(32);
    sqlx::query(
        "INSERT INTO sessions (id_hash, user_id, csrf_token, auth_method, oidc_issuer, oidc_org_id, expires_at)
         VALUES ($1, $2, $3, $4, $5, $7, now() + make_interval(secs => $6))",
    )
    .bind(crypto::sha256(&sid))
    .bind(user)
    .bind(&csrf)
    .bind(method)
    .bind(issuer)
    .bind(st.cfg.session_ttl.as_secs_f64())
    .bind(org)
    .execute(&st.db)
    .await?;
    Ok((sid, csrf))
}

/// Session cookie header for a freshly created session.
pub fn session_cookie(st: &Shared, sid: &str) -> HeaderValue {
    build_cookie(
        session_cookie_name(st.cfg.cookie_secure),
        sid,
        i64::try_from(st.cfg.session_ttl.as_secs()).unwrap_or(28_800),
        st.cfg.cookie_secure,
        "Strict",
        "/",
    )
}

/// Validate and normalise an email address.
pub fn normalize_email(raw: &str) -> ApiResult<String> {
    let e = raw.trim().to_lowercase();
    let ok = e.len() <= 254
        && e.chars().all(|c| !c.is_whitespace() && !c.is_control())
        && e.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty()
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
                && !d.contains('@')
        });
    if ok {
        Ok(e)
    } else {
        Err(AppError::bad("invalid email address"))
    }
}

fn check_password(pw: &str) -> ApiResult<()> {
    let n = pw.chars().count();
    if !(12..=256).contains(&n) {
        return Err(AppError::bad("password must be 12 to 256 characters"));
    }
    Ok(())
}

// ---------------------------------------------------------------- handlers

/// Advisory-lock key serialising account creation.
pub(crate) const SIGNUP_LOCK: i64 = 0x5249_4745_4c01;

/// Signup request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SignupReq {
    /// Email address.
    pub email: String,
    /// Password (12 to 256 characters).
    pub password: String,
    /// Display name.
    pub name: String,
}

/// Public user profile.
#[derive(Debug, Serialize, ToSchema)]
pub struct UserOut {
    /// User id.
    pub id: Uuid,
    /// Email.
    pub email: String,
    /// Display name.
    pub name: String,
}

/// Create a local account (first user always; otherwise only when signup is enabled).
#[utoipa::path(post, path = "/api/v1/auth/signup", request_body = SignupReq, tag = "auth",
    responses((status = 201, body = UserOut), (status = 403), (status = 409)))]
pub async fn signup(
    State(st): State<Shared>,
    Json(req): Json<SignupReq>,
) -> ApiResult<(StatusCode, Json<UserOut>)> {
    if !st.cfg.password_login {
        return Err(AppError::forbidden(
            "password signup is disabled; use a sign-in provider",
        ));
    }
    let email = normalize_email(&req.email)?;
    check_password(&req.password)?;
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    // Cheap early refusal (not authoritative; the locked re-check below is).
    if !st.cfg.allow_signup {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&st.db)
            .await?;
        if n > 0 {
            return Err(AppError::forbidden("signup is disabled"));
        }
    }
    let pw = req.password;
    let hash = tokio::task::spawn_blocking(move || crypto::hash_password(&pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    let id = Uuid::new_v4();
    // Serialise signups so "the very first user" cannot be claimed twice concurrently.
    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SIGNUP_LOCK)
        .execute(&mut *tx)
        .await?;
    if !st.cfg.allow_signup {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&mut *tx)
            .await?;
        if n > 0 {
            return Err(AppError::forbidden("signup is disabled"));
        }
    }
    sqlx::query("INSERT INTO users (id, email, name, password_hash) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(&email)
        .bind(&name)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(UserOut { id, email, name })))
}

/// Login request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginReq {
    /// Email address.
    pub email: String,
    /// Password.
    pub password: String,
}

/// Login response.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoginResp {
    /// The authenticated user.
    pub user: UserOut,
    /// Send as `X-CSRF-Token` on every mutating request made with the session cookie.
    pub csrf_token: String,
}

/// Log in with email and password; sets the session cookie.
#[utoipa::path(post, path = "/api/v1/auth/login", request_body = LoginReq, tag = "auth",
    responses((status = 200, body = LoginResp), (status = 401), (status = 403), (status = 429)))]
pub async fn login(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Json(req): Json<LoginReq>,
) -> ApiResult<Response> {
    if !st.cfg.password_login {
        return Err(AppError::forbidden(
            "password login is disabled; use a sign-in provider",
        ));
    }
    let email = req.email.trim().to_lowercase();
    let (ip_key, acct_key) = (format!("ip:{}", throttle_key(&ip)), format!("acct:{email}"));
    slot.update(|a| {
        a.action = Some("auth.login.failed".into());
        a.actor = Some(email.chars().take(254).collect());
    });
    // Atomically reserve one attempt per key (no check-then-act race); successes refund it.
    if !st.limiter.try_attempt(&ip_key) {
        return Err(AppError::TooManyRequests);
    }
    if !st.limiter.try_attempt(&acct_key) {
        st.limiter.refund(&ip_key);
        return Err(AppError::TooManyRequests);
    }
    let row = sqlx::query("SELECT id, name, password_hash, disabled FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&st.db)
        .await?;
    let (stored, user) = match &row {
        Some(r) => (r.try_get::<Option<String>, _>("password_hash")?, Some(r)),
        None => (None, None),
    };
    // Always run one Argon2 verification so timing does not reveal account existence.
    let phc = stored
        .clone()
        .unwrap_or_else(|| crypto::dummy_hash().to_string());
    let pw = req.password;
    let matched = tokio::task::spawn_blocking(move || crypto::verify_password(&pw, &phc))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let user = match user {
        Some(r) if matched && stored.is_some() && !r.try_get::<bool, _>("disabled")? => r,
        _ => return Err(AppError::Unauthorized),
    };
    let uid: Uuid = user.try_get("id")?;
    let orgs: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT o.id, o.enforce_sso FROM org_members m JOIN orgs o ON o.id = m.org_id WHERE m.user_id = $1",
    )
    .bind(uid)
    .fetch_all(&st.db)
    .await?;
    let chains: Vec<Uuid> = orgs.iter().map(|o| o.0).collect();
    // Password login is refused only where an org has *proven* ownership of the user's
    // email domain and enforces SSO. Membership in some org never blocks it globally;
    // per-org enforcement happens in `authorize`.
    let domain = email.rsplit('@').next().unwrap_or_default().to_string();
    let enforcing: Vec<Uuid> = if st.cfg.enterprise_org_sso {
        sqlx::query_scalar(
            "SELECT o.id FROM org_domains d JOIN orgs o ON o.id = d.org_id
             WHERE d.domain = $1 AND d.verified_at IS NOT NULL AND o.enforce_sso",
        )
        .bind(&domain)
        .fetch_all(&st.db)
        .await?
    } else {
        Vec::new()
    };
    if !enforcing.is_empty() {
        st.limiter.refund(&ip_key);
        st.limiter.refund(&acct_key);
        slot.update(|a| a.chains = enforcing.clone());
        return Err(AppError::forbidden("your email domain requires SSO login"));
    }
    st.limiter.clear(&acct_key);
    st.limiter.refund(&ip_key);
    let (sid, csrf) = create_session(&st, uid, "password", None).await?;
    slot.update(|a| {
        a.action = Some("auth.login".into());
        a.actor_id = Some(uid);
        a.actor = Some(email.clone());
        a.chains = chains;
        a.force = true;
    });
    let out = LoginResp {
        user: UserOut {
            id: uid,
            email,
            name: user.try_get("name")?,
        },
        csrf_token: csrf,
    };
    let mut resp = Json(out).into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, session_cookie(&st, &sid));
    Ok(resp)
}

/// End the current session.
#[utoipa::path(post, path = "/api/v1/auth/logout", tag = "auth", responses((status = 204)))]
pub async fn logout(
    State(st): State<Shared>,
    ctx: AuthCtx,
    headers: axum::http::HeaderMap,
) -> ApiResult<Response> {
    if let Some(sid) = cookie_value(&headers, session_cookie_name(st.cfg.cookie_secure)) {
        sqlx::query("DELETE FROM sessions WHERE id_hash = $1 AND user_id = $2")
            .bind(crypto::sha256(&sid))
            .bind(ctx.user_id)
            .execute(&st.db)
            .await?;
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().append(
        header::SET_COOKIE,
        build_cookie(
            session_cookie_name(st.cfg.cookie_secure),
            "",
            0,
            st.cfg.cookie_secure,
            "Strict",
            "/",
        ),
    );
    Ok(resp)
}

/// Org membership summary.
#[derive(Debug, Serialize, ToSchema)]
pub struct MyOrg {
    /// Org id.
    pub id: Uuid,
    /// Org slug.
    pub slug: String,
    /// Org name.
    pub name: String,
    /// Caller's role.
    pub role: OrgRole,
}

/// Current identity.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeResp {
    /// The user.
    pub user: UserOut,
    /// `session` or `token`.
    pub auth: String,
    /// CSRF token (sessions only).
    pub csrf_token: Option<String>,
    /// Orgs the user belongs to.
    pub orgs: Vec<MyOrg>,
}

/// Who am I.
#[utoipa::path(get, path = "/api/v1/auth/me", tag = "auth", responses((status = 200, body = MeResp), (status = 401)))]
pub async fn me(State(st): State<Shared>, ctx: AuthCtx) -> ApiResult<Json<MeResp>> {
    let rows = sqlx::query(
        "SELECT o.id, o.slug, o.name, m.role FROM org_members m JOIN orgs o ON o.id = m.org_id
         WHERE m.user_id = $1 ORDER BY o.slug",
    )
    .bind(ctx.user_id)
    .fetch_all(&st.db)
    .await?;
    let orgs = rows
        .iter()
        .filter_map(|r| {
            Some(MyOrg {
                id: r.try_get("id").ok()?,
                slug: r.try_get("slug").ok()?,
                name: r.try_get("name").ok()?,
                role: OrgRole::parse(&r.try_get::<String, _>("role").ok()?)?,
            })
        })
        .collect();
    let (auth, csrf_token) = match &ctx.via {
        Via::Session { csrf, .. } => ("session", Some(csrf.clone())),
        Via::Token { .. } => ("token", None),
    };
    Ok(Json(MeResp {
        user: UserOut {
            id: ctx.user_id,
            email: ctx.email,
            name: ctx.name,
        },
        auth: auth.into(),
        csrf_token,
        orgs,
    }))
}

// ------------------------------------------------------------------ tokens

/// Token creation request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTokenReq {
    /// Label.
    pub name: String,
    /// Capability ceiling.
    pub scope: Scope,
    /// Lifetime in days (1 to 365, default 90).
    pub expires_in_days: Option<u32>,
}

/// Token metadata (never includes the secret).
#[derive(Debug, Serialize, ToSchema)]
pub struct TokenOut {
    /// Token id.
    pub id: Uuid,
    /// Label.
    pub name: String,
    /// Public prefix.
    pub prefix: String,
    /// Scope.
    pub scope: Scope,
    /// Expiry.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Last use.
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Token creation response; the secret is shown exactly once.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedToken {
    /// Metadata.
    #[serde(flatten)]
    pub meta: TokenOut,
    /// The bearer secret. Store it now; it cannot be retrieved later.
    pub token: String,
}

/// Create a personal API token.
#[utoipa::path(post, path = "/api/v1/tokens", request_body = CreateTokenReq, tag = "tokens",
    responses((status = 201, body = CreatedToken), (status = 403)))]
pub async fn create_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Json(req): Json<CreateTokenReq>,
) -> ApiResult<(StatusCode, Json<CreatedToken>)> {
    // Credentials are minted only from an interactive session, never from another token.
    ctx.require_session()?;
    let name = req.name.trim().to_string();
    let (auth_method, oidc_issuer, oidc_org) = match &ctx.via {
        Via::Session {
            auth_method,
            oidc_issuer,
            oidc_org,
            ..
        } => (auth_method.clone(), oidc_issuer.clone(), *oidc_org),
        Via::Token { .. } => return Err(AppError::forbidden("session required")),
    };
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    let days = req.expires_in_days.unwrap_or(90);
    if !(1..=365).contains(&days) {
        return Err(AppError::bad("expires_in_days must be between 1 and 365"));
    }
    let secret = crypto::random_token(32);
    let token = format!("rgl_{secret}");
    let prefix: String = token.chars().take(12).collect();
    let id = Uuid::new_v4();
    let expires_at = chrono::Utc::now() + chrono::Duration::days(i64::from(days));
    sqlx::query(
        "INSERT INTO api_tokens (id, user_id, name, prefix, token_hash, scope, expires_at, auth_method, oidc_issuer, oidc_org_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(id)
    .bind(ctx.user_id)
    .bind(&name)
    .bind(&prefix)
    .bind(crypto::sha256(&token))
    .bind(req.scope.as_str())
    .bind(expires_at)
    .bind(&auth_method)
    .bind(&oidc_issuer)
    .bind(oidc_org)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "token_id": id, "scope": req.scope })));
    Ok((
        StatusCode::CREATED,
        Json(CreatedToken {
            meta: TokenOut {
                id,
                name,
                prefix,
                scope: req.scope,
                expires_at,
                last_used_at: None,
            },
            token,
        }),
    ))
}

/// List the caller's tokens.
#[utoipa::path(get, path = "/api/v1/tokens", tag = "tokens", responses((status = 200, body = Vec<TokenOut>)))]
pub async fn list_tokens(State(st): State<Shared>, ctx: AuthCtx) -> ApiResult<Json<Vec<TokenOut>>> {
    ctx.require_scope(Scope::Admin)?;
    let rows = sqlx::query(
        "SELECT id, name, prefix, scope, expires_at, last_used_at FROM api_tokens WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(ctx.user_id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(TokenOut {
            id: r.try_get("id")?,
            name: r.try_get("name")?,
            prefix: r.try_get("prefix")?,
            scope: Scope::parse(&r.try_get::<String, _>("scope")?).unwrap_or(Scope::Read),
            expires_at: r.try_get("expires_at")?,
            last_used_at: r.try_get("last_used_at")?,
        });
    }
    Ok(Json(out))
}

/// Revoke one of the caller's tokens.
#[utoipa::path(delete, path = "/api/v1/tokens/{id}", tag = "tokens",
    params(("id" = Uuid, Path, description = "Token id")), responses((status = 204), (status = 404)))]
pub async fn revoke_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.require_scope(Scope::Admin)?;
    let r = sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(ctx.user_id)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "token_id": id })));
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod throttle_tests {
    use super::throttle_key;

    #[test]
    fn ipv6_clients_share_a_64_bucket() {
        assert_eq!(
            throttle_key("2001:db8:1:2:aaaa::1"),
            throttle_key("2001:db8:1:2:bbbb:cccc:dddd:eeee")
        );
        assert_ne!(
            throttle_key("2001:db8:1:2::1"),
            throttle_key("2001:db8:1:3::1")
        );
        assert_eq!(throttle_key("203.0.113.9"), "203.0.113.9");
        assert_eq!(throttle_key("unknown"), "unknown");
    }
}
