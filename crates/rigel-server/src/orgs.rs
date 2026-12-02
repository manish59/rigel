//! Orgs, members, teams, workspaces and audit endpoints. Every handler starts
//! with exactly one `AuthCtx::authorize` call (the single RBAC gate).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::Shared;
use crate::audit::{self, AuditRecord, VerifyResult};
use crate::auth::{AuthCtx, MyOrg, normalize_email};
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, ResourceRef, Scope, WsRole};

fn name_ok(s: &str, max: usize) -> ApiResult<String> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > max || t.chars().any(char::is_control) {
        return Err(AppError::bad(format!("name must be 1 to {max} characters")));
    }
    Ok(t.to_string())
}

/// Org slugs: lowercase alphanumerics and dashes, 2 to 39 chars, not starting with a dash.
pub fn slug_ok(s: &str) -> bool {
    (2..=39).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Normalise and validate a list of email domains.
pub fn normalize_domains(ds: &[String]) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    for d in ds {
        let d = d.trim().to_lowercase();
        let ok = d.len() <= 253
            && d.contains('.')
            && !d.starts_with(['.', '-'])
            && !d.ends_with(['.', '-'])
            && d.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        if !ok {
            return Err(AppError::bad(format!("invalid domain: {d}")));
        }
        if !out.contains(&d) {
            out.push(d);
        }
    }
    Ok(out)
}

/// Accept only remotes a server could safely hand to git later: https, ssh, or scp-style.
pub fn git_remote_ok(s: &str) -> bool {
    if s.is_empty() || s.len() > 500 || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if s.starts_with('-') {
        return false;
    }
    if let Ok(u) = url::Url::parse(s) {
        return matches!(u.scheme(), "https" | "ssh")
            && u.host_str().is_some_and(|h| !h.starts_with('-'))
            && u.password().is_none();
    }
    // scp-like: user@host:path (neither user nor host may look like an option)
    match s.split_once(':') {
        Some((host, path)) => {
            host.contains('@')
                && !host.contains('/')
                && !host.split('@').any(|p| p.starts_with('-'))
                && !path.is_empty()
                && !path.starts_with("//")
        }
        None => false,
    }
}

/// Whether `caller` may change a member from `current` to `new` (`None` = absent/removed).
/// Anything that grants or takes away `owner` requires an owner.
pub fn can_assign(caller: OrgRole, current: Option<OrgRole>, new: Option<OrgRole>) -> bool {
    if new == Some(OrgRole::Owner) || current == Some(OrgRole::Owner) {
        caller == OrgRole::Owner
    } else {
        matches!(caller, OrgRole::Owner | OrgRole::Admin)
    }
}

// -------------------------------------------------------------------- orgs

/// Org as seen by a member.
#[derive(Debug, Serialize, ToSchema)]
pub struct OrgOut {
    /// Id.
    pub id: Uuid,
    /// URL-safe unique name.
    pub slug: String,
    /// Display name.
    pub name: String,
    /// Whether password logins are refused for members.
    pub enforce_sso: bool,
    /// Email domains allowed to join (domain capture).
    pub allowed_domains: Vec<String>,
    /// Who may invite: `admin` (admins and owners) or `owner` (owners only).
    pub invite_by: String,
    /// Members with a verified-domain email join automatically (enterprise org SSO only).
    pub domain_capture: bool,
    /// Caller's role.
    pub role: OrgRole,
}

async fn load_org(st: &Shared, org: Uuid, role: OrgRole) -> ApiResult<OrgOut> {
    let r =
        sqlx::query("SELECT id, slug, name, enforce_sso, allowed_domains, invite_by, domain_capture FROM orgs WHERE id = $1")
            .bind(org)
            .fetch_optional(&st.db)
            .await?
            .ok_or(AppError::NotFound)?;
    Ok(OrgOut {
        id: r.try_get("id")?,
        slug: r.try_get("slug")?,
        name: r.try_get("name")?,
        enforce_sso: r.try_get("enforce_sso")?,
        allowed_domains: r.try_get("allowed_domains")?,
        invite_by: r.try_get("invite_by")?,
        domain_capture: r.try_get("domain_capture")?,
        role,
    })
}

/// Org creation request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateOrgReq {
    /// Unique slug.
    pub slug: String,
    /// Display name.
    pub name: String,
}

/// Create an org; the caller becomes its owner.
#[utoipa::path(post, path = "/api/v1/orgs", request_body = CreateOrgReq, tag = "orgs",
    responses((status = 201, body = OrgOut), (status = 409)))]
pub async fn create_org(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Json(req): Json<CreateOrgReq>,
) -> ApiResult<(StatusCode, Json<OrgOut>)> {
    ctx.require_scope(Scope::Admin)?;
    if !slug_ok(&req.slug) {
        return Err(AppError::bad("slug must be 2-39 chars of a-z, 0-9 and '-'"));
    }
    let name = name_ok(&req.name, 100)?;
    let id = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO orgs (id, slug, name) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(&req.slug)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,'owner')")
        .bind(id)
        .bind(ctx.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.slot.update(|a| a.chains = vec![id]);
    Ok((
        StatusCode::CREATED,
        Json(OrgOut {
            id,
            slug: req.slug,
            name,
            enforce_sso: false,
            allowed_domains: vec![],
            invite_by: "admin".into(),
            domain_capture: false,
            role: OrgRole::Owner,
        }),
    ))
}

/// Orgs the caller belongs to.
#[utoipa::path(get, path = "/api/v1/orgs", tag = "orgs", responses((status = 200, body = Vec<OrgOut>)))]
pub async fn list_orgs(State(st): State<Shared>, ctx: AuthCtx) -> ApiResult<Json<Vec<OrgOut>>> {
    ctx.require_scope(Scope::Read)?;
    let rows = sqlx::query(
        "SELECT o.id, o.slug, o.name, o.enforce_sso, o.allowed_domains, o.invite_by, o.domain_capture, m.role
         FROM org_members m JOIN orgs o ON o.id = m.org_id WHERE m.user_id = $1 ORDER BY o.slug",
    )
    .bind(ctx.user_id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(OrgOut {
            id: r.try_get("id")?,
            slug: r.try_get("slug")?,
            name: r.try_get("name")?,
            enforce_sso: r.try_get("enforce_sso")?,
            allowed_domains: r.try_get("allowed_domains")?,
            invite_by: r.try_get("invite_by")?,
            domain_capture: r.try_get("domain_capture")?,
            role: OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer),
        });
    }
    Ok(Json(out))
}

/// Get one org.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = OrgOut), (status = 404)))]
pub async fn get_org(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<OrgOut>> {
    let z = rbac::authorize(&st, &ctx, Action::OrgRead, &ResourceRef::org(org)).await?;
    Ok(Json(load_org(&st, org, z.org_role).await?))
}

/// Org settings update.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateOrgReq {
    /// New display name.
    pub name: Option<String>,
    /// Replace the allowed email domains.
    pub allowed_domains: Option<Vec<String>>,
    /// Require SSO (needs an OIDC configuration).
    pub enforce_sso: Option<bool>,
    /// Who may invite: `admin` or `owner`.
    pub invite_by: Option<String>,
    /// Auto-join members whose verified email is on a verified domain (needs enterprise org SSO).
    pub domain_capture: Option<bool>,
}

/// Update org settings (owner only).
#[utoipa::path(patch, path = "/api/v1/orgs/{org_id}", request_body = UpdateOrgReq, tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = OrgOut), (status = 403)))]
pub async fn update_org(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<UpdateOrgReq>,
) -> ApiResult<Json<OrgOut>> {
    let z = rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let name = req.name.as_deref().map(|n| name_ok(n, 100)).transpose()?;
    let domains = req
        .allowed_domains
        .as_deref()
        .map(normalize_domains)
        .transpose()?;
    if let Some(b) = &req.invite_by
        && !matches!(b.as_str(), "admin" | "owner")
    {
        return Err(AppError::bad("invite_by must be admin or owner"));
    }
    if req.enforce_sso == Some(true) && !st.cfg.enterprise_org_sso {
        return Err(AppError::Conflict(
            "SSO enforcement needs enterprise org SSO to be enabled on this server".into(),
        ));
    }
    if req.domain_capture == Some(true) {
        let n: i64 = if st.cfg.enterprise_org_sso {
            sqlx::query_scalar(
                "SELECT count(*) FROM org_domains WHERE org_id = $1 AND verified_at IS NOT NULL",
            )
            .bind(org)
            .fetch_one(&st.db)
            .await?
        } else {
            0
        };
        if n == 0 {
            return Err(AppError::Conflict(
                "domain capture needs enterprise org SSO and a verified domain".into(),
            ));
        }
    }
    // With enterprise org SSO the allow-list must be proven (it drives domain capture);
    // otherwise it is only an invite restriction, which is safe unverified.
    if st.cfg.enterprise_org_sso
        && let Some(ds) = &domains
    {
        let verified: Vec<String> = sqlx::query_scalar(
            "SELECT domain FROM org_domains WHERE org_id = $1 AND verified_at IS NOT NULL",
        )
        .bind(org)
        .fetch_all(&st.db)
        .await?;
        if let Some(bad) = ds.iter().find(|d| !verified.contains(d)) {
            return Err(AppError::bad(format!(
                "domain {bad} is not verified for this organization"
            )));
        }
    }
    let mut tx = st.db.begin().await?;
    if req.enforce_sso == Some(true) {
        let has: Option<i32> = sqlx::query_scalar("SELECT 1 FROM org_oidc WHERE org_id = $1")
            .bind(org)
            .fetch_optional(&mut *tx)
            .await?;
        if has.is_none() {
            return Err(AppError::Conflict(
                "configure OIDC before enforcing SSO".into(),
            ));
        }
    }
    sqlx::query(
        "UPDATE orgs SET name = COALESCE($2, name), allowed_domains = COALESCE($3, allowed_domains),
         enforce_sso = COALESCE($4, enforce_sso), invite_by = COALESCE($5, invite_by),
         domain_capture = COALESCE($6, domain_capture) WHERE id = $1",
    )
    .bind(org)
    .bind(name)
    .bind(domains)
    .bind(req.enforce_sso)
    .bind(&req.invite_by)
    .bind(req.domain_capture)
    .execute(&mut *tx)
    .await?;
    if req.enforce_sso == Some(true) {
        // Credentials minted before enforcement (or by another IdP) stop working for this org.
        sqlx::query(
            "INSERT INTO token_sso_blocks (token_id, org_id)
             SELECT t.id, $1 FROM api_tokens t
             JOIN org_members m ON m.user_id = t.user_id AND m.org_id = $1
             JOIN org_oidc oo ON oo.org_id = $1
             WHERE NOT (t.auth_method = 'oidc' AND t.oidc_issuer = oo.issuer AND t.oidc_org_id = $1)
             ON CONFLICT DO NOTHING",
        )
        .bind(org)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    ctx.slot.update(|a| {
        a.detail = Some(serde_json::json!({
            "enforce_sso": req.enforce_sso, "domains_changed": req.allowed_domains.is_some(), "renamed": req.name.is_some()
        }));
    });
    Ok(Json(load_org(&st, org, z.org_role).await?))
}

// ----------------------------------------------------------------- members

/// An org member.
#[derive(Debug, Serialize, ToSchema)]
pub struct MemberOut {
    /// User id.
    pub user_id: Uuid,
    /// Email.
    pub email: String,
    /// Display name.
    pub name: String,
    /// Org role.
    pub role: OrgRole,
}

/// List org members.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/members", tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<MemberOut>)))]
pub async fn list_members(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<MemberOut>>> {
    rbac::authorize(&st, &ctx, Action::MemberRead, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT u.id, u.email, u.name, m.role FROM org_members m JOIN users u ON u.id = m.user_id
         WHERE m.org_id = $1 ORDER BY u.email",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(MemberOut {
            user_id: r.try_get("id")?,
            email: r.try_get("email")?,
            name: r.try_get("name")?,
            role: OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer),
        });
    }
    Ok(Json(out))
}

/// Invite request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AddMemberReq {
    /// Email to invite (an account need not exist yet).
    pub email: String,
    /// Role granted on acceptance.
    pub role: OrgRole,
}

/// A pending invitation.
#[derive(Debug, Serialize, ToSchema)]
pub struct InviteOut {
    /// Invitation id.
    pub id: Uuid,
    /// Invited email.
    pub email: String,
    /// Role granted on acceptance.
    pub role: OrgRole,
    /// Expiry.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Single-use secret to hand to the invitee out of band (only on creation).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

const INVITE_DAYS: i64 = 7;

/// Invite an email to the org. The response is identical whether or not an account
/// exists; membership is created only when the invitee accepts while logged in.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/members", request_body = AddMemberReq, tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 201, body = InviteOut), (status = 403), (status = 409)))]
pub async fn add_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<AddMemberReq>,
) -> ApiResult<(StatusCode, Json<InviteOut>)> {
    let z = rbac::authorize(&st, &ctx, Action::MemberManage, &ResourceRef::org(org)).await?;
    if !can_assign(z.org_role, None, Some(req.role)) {
        return Err(AppError::forbidden(
            "only an owner can grant the owner role",
        ));
    }
    let email = normalize_email(&req.email)?;
    let (domains, invite_by): (Vec<String>, String) =
        sqlx::query_as("SELECT allowed_domains, invite_by FROM orgs WHERE id = $1")
            .bind(org)
            .fetch_one(&st.db)
            .await?;
    if invite_by == "owner" && z.org_role != OrgRole::Owner {
        return Err(AppError::forbidden(
            "only owners may invite to this organization",
        ));
    }
    if !domains.is_empty()
        && !email
            .rsplit('@')
            .next()
            .is_some_and(|d| domains.iter().any(|x| x == d))
    {
        return Err(AppError::bad(
            "email domain is not allowed for this organization",
        ));
    }
    // Existing members are already visible to the caller via the member list.
    let already: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM org_members m JOIN users u ON u.id = m.user_id WHERE m.org_id = $1 AND u.email = $2",
    )
    .bind(org)
    .bind(&email)
    .fetch_optional(&st.db)
    .await?;
    if already.is_some() {
        return Err(AppError::Conflict("already a member".into()));
    }
    let token = format!("rgi_{}", crate::crypto::random_token(32));
    let expires_at = chrono::Utc::now() + chrono::Duration::days(INVITE_DAYS);
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO org_invitations (id, org_id, email, role, token_hash, invited_by, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (org_id, email) WHERE status = 'pending' DO UPDATE
           SET role = EXCLUDED.role, token_hash = EXCLUDED.token_hash, invited_by = EXCLUDED.invited_by,
               created_at = now(), expires_at = EXCLUDED.expires_at
         RETURNING id",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(&email)
    .bind(req.role.as_str())
    .bind(crate::crypto::sha256(&token))
    .bind(ctx.user_id)
    .bind(expires_at)
    .fetch_one(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "invitation_id": id, "role": req.role })));
    Ok((
        StatusCode::CREATED,
        Json(InviteOut {
            id,
            email,
            role: req.role,
            expires_at,
            token: Some(token),
        }),
    ))
}

/// List the org's pending invitations.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/invitations", tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<InviteOut>)))]
pub async fn list_invitations(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<InviteOut>>> {
    rbac::authorize(&st, &ctx, Action::MemberManage, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT id, email, role, expires_at FROM org_invitations
         WHERE org_id = $1 AND status = 'pending' AND expires_at > now() ORDER BY created_at",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(InviteOut {
            id: r.try_get("id")?,
            email: r.try_get("email")?,
            role: OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer),
            expires_at: r.try_get("expires_at")?,
            token: None,
        });
    }
    Ok(Json(out))
}

/// Revoke a pending invitation.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/invitations/{id}", tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id"), ("id" = Uuid, Path, description = "Invitation id")),
    responses((status = 204), (status = 404)))]
pub async fn revoke_invitation(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let z = rbac::authorize(&st, &ctx, Action::MemberManage, &ResourceRef::org(org)).await?;
    let role: String = sqlx::query_scalar(
        "SELECT role FROM org_invitations WHERE id = $1 AND org_id = $2 AND status = 'pending'",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    if !can_assign(z.org_role, None, OrgRole::parse(&role)) {
        return Err(AppError::forbidden(
            "only an owner can revoke owner invitations",
        ));
    }
    sqlx::query(
        "UPDATE org_invitations SET status = 'revoked' WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "invitation_id": id })));
    Ok(StatusCode::NO_CONTENT)
}

/// Whether `email` is proven to belong to the user: the account email was verified by a
/// provider, or a linked identity carries it as verified. Closed password-only servers may
/// opt out (`RIGEL_INVITE_UNVERIFIED_EMAIL`).
async fn email_is_verified(st: &Shared, user: Uuid, email: &str) -> ApiResult<bool> {
    if st.cfg.invite_unverified_email {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT u.email_verified OR EXISTS (
            SELECT 1 FROM identities i WHERE i.user_id = u.id AND i.email_verified AND i.email = $2)
         FROM users u WHERE u.id = $1",
    )
    .bind(user)
    .bind(email)
    .fetch_optional(&st.db)
    .await?
    .unwrap_or(false))
}

/// An invitation addressed to the caller.
#[derive(Debug, Serialize, ToSchema)]
pub struct MyInvitation {
    /// Invitation id.
    pub id: Uuid,
    /// Org id.
    pub org_id: Uuid,
    /// Org slug.
    pub org_slug: String,
    /// Org name.
    pub org_name: String,
    /// Offered role.
    pub role: OrgRole,
    /// Expiry.
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// Pending invitations for the caller's email.
#[utoipa::path(get, path = "/api/v1/invitations", tag = "members", responses((status = 200, body = Vec<MyInvitation>)))]
pub async fn my_invitations(
    State(st): State<Shared>,
    ctx: AuthCtx,
) -> ApiResult<Json<Vec<MyInvitation>>> {
    ctx.require_scope(Scope::Read)?;
    if !email_is_verified(&st, ctx.user_id, &ctx.email).await? {
        return Ok(Json(Vec::new()));
    }
    let rows = sqlx::query(
        "SELECT i.id, o.id AS org_id, o.slug, o.name, i.role, i.expires_at
         FROM org_invitations i JOIN orgs o ON o.id = i.org_id
         WHERE i.email = $1 AND i.status = 'pending' AND i.expires_at > now() ORDER BY i.created_at",
    )
    .bind(&ctx.email)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(MyInvitation {
            id: r.try_get("id")?,
            org_id: r.try_get("org_id")?,
            org_slug: r.try_get("slug")?,
            org_name: r.try_get("name")?,
            role: OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer),
            expires_at: r.try_get("expires_at")?,
        });
    }
    Ok(Json(out))
}

/// Accept-invitation request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AcceptReq {
    /// The invitation secret.
    pub token: String,
}

/// Accept an invitation (needs a login session whose email matches the invitation).
#[utoipa::path(post, path = "/api/v1/invitations/accept", request_body = AcceptReq, tag = "members",
    responses((status = 200, body = MyOrg), (status = 404)))]
pub async fn accept_invitation(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Json(req): Json<AcceptReq>,
) -> ApiResult<Json<MyOrg>> {
    ctx.require_session()?;
    // An unverified address (password signup) proves nothing about who owns the mailbox.
    if !email_is_verified(&st, ctx.user_id, &ctx.email).await? {
        return Err(AppError::NotFound);
    }
    let mut tx = st.db.begin().await?;
    // Every failure mode is a plain 404 so tokens cannot be probed.
    let r = sqlx::query(
        "SELECT id, org_id, email, role, status, (expires_at > now()) AS live
         FROM org_invitations WHERE token_hash = $1 FOR UPDATE",
    )
    .bind(crate::crypto::sha256(&req.token))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let status: String = r.try_get("status")?;
    let email: String = r.try_get("email")?;
    if status != "pending" || !r.try_get::<bool, _>("live")? || email != ctx.email {
        return Err(AppError::NotFound);
    }
    let org: Uuid = r.try_get("org_id")?;
    let id: Uuid = r.try_get("id")?;
    let role = OrgRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(OrgRole::Viewer);
    // An invitation is an explicit grant: it makes the membership manual (so a GitHub sync
    // can never revoke it) and never lowers a role the member already holds.
    let held: Option<String> = sqlx::query_scalar(
        "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(org)
    .bind(ctx.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let role = held
        .as_deref()
        .and_then(OrgRole::parse)
        .map_or(role, |h| if h.rank() >= role.rank() { h } else { role });
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,$3)
         ON CONFLICT (org_id, user_id) DO UPDATE SET role = EXCLUDED.role, source = 'manual'",
    )
    .bind(org)
    .bind(ctx.user_id)
    .bind(role.as_str())
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE org_invitations SET status = 'accepted' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let o = sqlx::query("SELECT slug, name FROM orgs WHERE id = $1")
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.slot.update(|a| {
        a.chains = vec![org];
        a.detail = Some(serde_json::json!({ "invitation_id": id, "role": role }));
    });
    Ok(Json(MyOrg {
        id: org,
        slug: o.try_get("slug")?,
        name: o.try_get("name")?,
        role,
    }))
}

/// Decline an invitation addressed to the caller.
#[utoipa::path(post, path = "/api/v1/invitations/{id}/decline", tag = "members",
    params(("id" = Uuid, Path, description = "Invitation id")), responses((status = 204), (status = 404)))]
pub async fn decline_invitation(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.require_session()?;
    if !email_is_verified(&st, ctx.user_id, &ctx.email).await? {
        return Err(AppError::NotFound);
    }
    let org: Uuid = sqlx::query_scalar(
        "UPDATE org_invitations SET status = 'declined'
         WHERE id = $1 AND email = $2 AND status = 'pending' RETURNING org_id",
    )
    .bind(id)
    .bind(&ctx.email)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    ctx.slot.update(|a| {
        a.chains = vec![org];
        a.detail = Some(serde_json::json!({ "invitation_id": id }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Leave an org (works even when the org enforces SSO and the session is a password one).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/leave", tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 204), (status = 404), (status = 409)))]
pub async fn leave_org(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.require_session()?;
    let mut tx = st.db.begin().await?;
    let (cur, other_owners) = lock_owner_guard(&mut tx, org, ctx.user_id).await?;
    let cur = cur.ok_or(AppError::NotFound)?;
    if cur == OrgRole::Owner && other_owners == 0 {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner".into(),
        ));
    }
    sqlx::query("DELETE FROM team_members WHERE user_id = $2 AND team_id IN (SELECT id FROM teams WHERE org_id = $1)")
        .bind(org)
        .bind(ctx.user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM workspace_members WHERE user_id = $2 AND workspace_id IN (SELECT id FROM workspaces WHERE org_id = $1)",
    )
    .bind(org)
    .bind(ctx.user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
        .bind(org)
        .bind(ctx.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.slot.update(|a| a.chains = vec![org]);
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- domains

/// A domain the org claims, with its verification state.
#[derive(Debug, Serialize, ToSchema)]
pub struct DomainOut {
    /// The domain.
    pub domain: String,
    /// Whether ownership was proven.
    pub verified: bool,
    /// DNS name that must carry the TXT record.
    pub txt_name: String,
    /// Exact TXT value to publish.
    pub txt_value: String,
}

/// Add-domain request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AddDomainReq {
    /// Domain to claim.
    pub domain: String,
}

fn domain_out(domain: String, challenge: String, verified: bool) -> DomainOut {
    DomainOut {
        txt_name: crate::dns::challenge_name(&domain),
        domain,
        verified,
        txt_value: challenge,
    }
}

/// List the org's domains.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/domains", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<DomainOut>)))]
pub async fn list_domains(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<DomainOut>>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT domain, challenge, verified_at IS NOT NULL AS verified FROM org_domains WHERE org_id = $1 ORDER BY domain",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(domain_out(
            r.try_get("domain")?,
            r.try_get("challenge")?,
            r.try_get("verified")?,
        ));
    }
    Ok(Json(out))
}

/// Claim a domain and get its DNS TXT challenge (owner only).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/domains", request_body = AddDomainReq, tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 201, body = DomainOut)))]
pub async fn add_domain(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<AddDomainReq>,
) -> ApiResult<(StatusCode, Json<DomainOut>)> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let domain = normalize_domains(std::slice::from_ref(&req.domain))?
        .pop()
        .ok_or_else(|| AppError::bad("domain required"))?;
    let challenge = format!("rigel-verify={}", crate::crypto::random_token(24));
    let r = sqlx::query(
        "INSERT INTO org_domains (org_id, domain, challenge) VALUES ($1,$2,$3)
         ON CONFLICT (org_id, domain) DO UPDATE SET domain = EXCLUDED.domain
         RETURNING challenge, verified_at IS NOT NULL AS verified",
    )
    .bind(org)
    .bind(&domain)
    .bind(&challenge)
    .fetch_one(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "domain": domain })));
    Ok((
        StatusCode::CREATED,
        Json(domain_out(
            domain,
            r.try_get("challenge")?,
            r.try_get("verified")?,
        )),
    ))
}

/// Check the DNS TXT challenge and mark the domain verified (owner only).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/domains/{domain}/verify", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("domain" = String, Path, description = "Domain")),
    responses((status = 200, body = DomainOut), (status = 404), (status = 409)))]
pub async fn verify_domain(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, domain)): Path<(Uuid, String)>,
) -> ApiResult<Json<DomainOut>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let domain = domain.to_lowercase();
    let challenge: String =
        sqlx::query_scalar("SELECT challenge FROM org_domains WHERE org_id = $1 AND domain = $2")
            .bind(org)
            .bind(&domain)
            .fetch_optional(&st.db)
            .await?
            .ok_or(AppError::NotFound)?;
    let records = st
        .dns
        .txt_records(&crate::dns::challenge_name(&domain))
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, %domain, "dns lookup failed");
            AppError::Conflict("DNS lookup failed; try again later".into())
        })?;
    let found = records
        .iter()
        .any(|r| r.trim().trim_matches('"') == challenge);
    if !found {
        return Err(AppError::Conflict(
            "TXT challenge record not found at the expected name".into(),
        ));
    }
    sqlx::query(
        "UPDATE org_domains SET verified_at = COALESCE(verified_at, now()) WHERE org_id = $1 AND domain = $2",
    )
    .bind(org)
    .bind(&domain)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "domain": domain })));
    Ok(Json(domain_out(domain, challenge, true)))
}

/// Remove a domain (also drops it from the allow-list).
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/domains/{domain}", tag = "orgs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("domain" = String, Path, description = "Domain")),
    responses((status = 204), (status = 404)))]
pub async fn delete_domain(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, domain)): Path<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let domain = domain.to_lowercase();
    let mut tx = st.db.begin().await?;
    let r = sqlx::query("DELETE FROM org_domains WHERE org_id = $1 AND domain = $2")
        .bind(org)
        .bind(&domain)
        .execute(&mut *tx)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    sqlx::query(
        "UPDATE orgs SET allowed_domains = array_remove(allowed_domains, $2) WHERE id = $1",
    )
    .bind(org)
    .bind(&domain)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "domain": domain })));
    Ok(StatusCode::NO_CONTENT)
}

/// Role-change request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetRoleReq {
    /// New role.
    pub role: OrgRole,
}

async fn lock_owner_guard(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    target: Uuid,
) -> ApiResult<(Option<OrgRole>, i64)> {
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM org_members WHERE org_id = $1 AND role = 'owner' FOR UPDATE",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    let cur: Option<String> =
        sqlx::query_scalar("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(target)
            .fetch_optional(&mut **tx)
            .await?;
    let other_owners = owners.iter().filter(|u| **u != target).count();
    Ok((
        cur.as_deref().and_then(OrgRole::parse),
        i64::try_from(other_owners).unwrap_or(0),
    ))
}

/// Change a member's role.
#[utoipa::path(patch, path = "/api/v1/orgs/{org_id}/members/{user_id}", request_body = SetRoleReq, tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 403), (status = 404), (status = 409)))]
pub async fn set_member_role(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, user)): Path<(Uuid, Uuid)>,
    Json(req): Json<SetRoleReq>,
) -> ApiResult<StatusCode> {
    let z = rbac::authorize(&st, &ctx, Action::MemberManage, &ResourceRef::org(org)).await?;
    let mut tx = st.db.begin().await?;
    let (cur, other_owners) = lock_owner_guard(&mut tx, org, user).await?;
    let cur = cur.ok_or(AppError::NotFound)?;
    if !can_assign(z.org_role, Some(cur), Some(req.role)) {
        return Err(AppError::forbidden("only an owner can change owner roles"));
    }
    if cur == OrgRole::Owner && req.role != OrgRole::Owner && other_owners == 0 {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner".into(),
        ));
    }
    // A manual role change takes the member out of GitHub-rule management for good.
    sqlx::query(
        "UPDATE org_members SET role = $3, source = 'manual' WHERE org_id = $1 AND user_id = $2",
    )
    .bind(org)
    .bind(user)
    .bind(req.role.as_str())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.slot.update(|a| {
        a.detail = Some(serde_json::json!({ "user_id": user, "from": cur, "to": req.role }))
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a member and all of their grants in this org.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/members/{user_id}", tag = "members",
    params(("org_id" = Uuid, Path, description = "Org id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 403), (status = 404), (status = 409)))]
pub async fn remove_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, user)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let z = rbac::authorize(&st, &ctx, Action::MemberManage, &ResourceRef::org(org)).await?;
    let mut tx = st.db.begin().await?;
    let (cur, other_owners) = lock_owner_guard(&mut tx, org, user).await?;
    let cur = cur.ok_or(AppError::NotFound)?;
    if !can_assign(z.org_role, Some(cur), None) {
        return Err(AppError::forbidden("only an owner can remove an owner"));
    }
    if cur == OrgRole::Owner && other_owners == 0 {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner".into(),
        ));
    }
    sqlx::query("DELETE FROM team_members WHERE user_id = $2 AND team_id IN (SELECT id FROM teams WHERE org_id = $1)")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM workspace_members WHERE user_id = $2 AND workspace_id IN (SELECT id FROM workspaces WHERE org_id = $1)",
    )
    .bind(org)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.slot
        .update(|a| a.detail = Some(serde_json::json!({ "user_id": user })));
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- teams

/// A team.
#[derive(Debug, Serialize, ToSchema)]
pub struct TeamOut {
    /// Id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Member user ids.
    pub member_ids: Vec<Uuid>,
}

/// List teams.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/teams", tag = "teams",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<TeamOut>)))]
pub async fn list_teams(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<TeamOut>>> {
    rbac::authorize(&st, &ctx, Action::TeamRead, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT t.id, t.name, COALESCE(array_agg(tm.user_id) FILTER (WHERE tm.user_id IS NOT NULL), '{}') AS members
         FROM teams t LEFT JOIN team_members tm ON tm.team_id = t.id
         WHERE t.org_id = $1 GROUP BY t.id ORDER BY t.name",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(TeamOut {
            id: r.try_get("id")?,
            name: r.try_get("name")?,
            member_ids: r.try_get("members")?,
        });
    }
    Ok(Json(out))
}

/// Name-only request body.
#[derive(Debug, Deserialize, ToSchema)]
pub struct NameReq {
    /// Name.
    pub name: String,
}

/// Create a team.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/teams", request_body = NameReq, tag = "teams",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 201, body = TeamOut), (status = 409)))]
pub async fn create_team(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<NameReq>,
) -> ApiResult<(StatusCode, Json<TeamOut>)> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let name = name_ok(&req.name, 100)?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO teams (id, org_id, name) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(org)
        .bind(&name)
        .execute(&st.db)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(TeamOut {
            id,
            name,
            member_ids: vec![],
        }),
    ))
}

/// Delete a team.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/teams/{team_id}", tag = "teams",
    params(("org_id" = Uuid, Path, description = "Org id"), ("team_id" = Uuid, Path, description = "Team id")),
    responses((status = 204), (status = 404)))]
pub async fn delete_team(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, team)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let r = sqlx::query("DELETE FROM teams WHERE id = $1 AND org_id = $2")
        .bind(team)
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Add an org member to a team.
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/teams/{team_id}/members/{user_id}", tag = "teams",
    params(("org_id" = Uuid, Path, description = "Org id"), ("team_id" = Uuid, Path, description = "Team id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 404)))]
pub async fn add_team_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, team, user)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::TeamMemberManage,
        &ResourceRef::team(org, team),
    )
    .await?;
    let r = sqlx::query(
        "INSERT INTO team_members (team_id, user_id)
         SELECT t.id, m.user_id FROM teams t JOIN org_members m ON m.org_id = t.org_id
         WHERE t.id = $1 AND t.org_id = $2 AND m.user_id = $3
         ON CONFLICT DO NOTHING",
    )
    .bind(team)
    .bind(org)
    .bind(user)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        let exists: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM team_members tm JOIN teams t ON t.id = tm.team_id WHERE tm.team_id = $1 AND tm.user_id = $2 AND t.org_id = $3",
        )
        .bind(team)
        .bind(user)
        .bind(org)
        .fetch_optional(&st.db)
        .await?;
        if exists.is_none() {
            return Err(AppError::NotFound);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a user from a team.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/teams/{team_id}/members/{user_id}", tag = "teams",
    params(("org_id" = Uuid, Path, description = "Org id"), ("team_id" = Uuid, Path, description = "Team id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 404)))]
pub async fn remove_team_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, team, user)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::TeamMemberManage,
        &ResourceRef::team(org, team),
    )
    .await?;
    let r = sqlx::query(
        "DELETE FROM team_members WHERE team_id = $1 AND user_id = $2
         AND team_id IN (SELECT id FROM teams WHERE org_id = $3)",
    )
    .bind(team)
    .bind(user)
    .bind(org)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------- workspaces

/// A workspace (metadata only; content lives in git).
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceOut {
    /// Id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Linked git remote.
    pub git_remote: Option<String>,
    /// Description.
    pub description: String,
    /// Caller's effective workspace grant, when fetched individually.
    pub your_role: Option<WsRole>,
}

fn ws_from_row(
    r: &sqlx::postgres::PgRow,
    role: Option<WsRole>,
) -> Result<WorkspaceOut, sqlx::Error> {
    Ok(WorkspaceOut {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        git_remote: r.try_get("git_remote")?,
        description: r.try_get("description")?,
        your_role: role,
    })
}

/// List the workspaces the caller can read.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces", tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = Vec<WorkspaceOut>)))]
pub async fn list_workspaces(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<WorkspaceOut>>> {
    let z = rbac::authorize(&st, &ctx, Action::OrgRead, &ResourceRef::org(org)).await?;
    ctx.require_scope(Scope::Read)?;
    let sees_all = rbac::sees_all_workspaces(z.org_role);
    let rows = sqlx::query(
        "SELECT w.id, w.name, w.git_remote, w.description FROM workspaces w
         WHERE w.org_id = $1 AND ($3
            OR EXISTS (SELECT 1 FROM workspace_members wm WHERE wm.workspace_id = w.id AND wm.user_id = $2)
            OR EXISTS (SELECT 1 FROM workspace_teams wt JOIN team_members tm ON tm.team_id = wt.team_id
                       WHERE wt.workspace_id = w.id AND tm.user_id = $2))
         ORDER BY w.name",
    )
    .bind(org)
    .bind(ctx.user_id)
    .bind(sees_all)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(ws_from_row(r, None)?);
    }
    Ok(Json(out))
}

/// Workspace creation request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWorkspaceReq {
    /// Name.
    pub name: String,
    /// Optional git remote (https, ssh or scp-style).
    pub git_remote: Option<String>,
    /// Optional description.
    pub description: Option<String>,
}

/// Create a workspace; the creator gets the editor role on it.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/workspaces", request_body = CreateWorkspaceReq, tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 201, body = WorkspaceOut), (status = 409)))]
pub async fn create_workspace(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateWorkspaceReq>,
) -> ApiResult<(StatusCode, Json<WorkspaceOut>)> {
    rbac::authorize(&st, &ctx, Action::WorkspaceCreate, &ResourceRef::org(org)).await?;
    let name = name_ok(&req.name, 100)?;
    if req.git_remote.as_deref().is_some_and(|g| !git_remote_ok(g)) {
        return Err(AppError::bad(
            "git_remote must be an https/ssh URL or user@host:path",
        ));
    }
    let description = req.description.unwrap_or_default();
    if description.chars().count() > 1000 {
        return Err(AppError::bad("description too long"));
    }
    let id = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name, git_remote, description) VALUES ($1,$2,$3,$4,$5)")
        .bind(id)
        .bind(org)
        .bind(&name)
        .bind(&req.git_remote)
        .bind(&description)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_members (workspace_id, user_id, role) VALUES ($1,$2,'editor')",
    )
    .bind(id)
    .bind(ctx.user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(WorkspaceOut {
            id,
            name,
            git_remote: req.git_remote,
            description,
            your_role: Some(WsRole::Editor),
        }),
    ))
}

/// Get a workspace.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}", tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = WorkspaceOut), (status = 404)))]
pub async fn get_workspace(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<WorkspaceOut>> {
    let z = rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let r = sqlx::query(
        "SELECT id, name, git_remote, description FROM workspaces WHERE id = $1 AND org_id = $2",
    )
    .bind(ws)
    .bind(org)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(ws_from_row(&r, z.ws_role)?))
}

/// Workspace update. `description` needs write access; `name`/`git_remote` need manage.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateWorkspaceReq {
    /// New name.
    pub name: Option<String>,
    /// New git remote; an empty string clears it.
    pub git_remote: Option<String>,
    /// New description.
    pub description: Option<String>,
}

/// Update a workspace.
#[utoipa::path(patch, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}", request_body = UpdateWorkspaceReq, tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = WorkspaceOut), (status = 403), (status = 404)))]
pub async fn update_workspace(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateWorkspaceReq>,
) -> ApiResult<Json<WorkspaceOut>> {
    let needs_manage = req.name.is_some() || req.git_remote.is_some();
    let action = if needs_manage {
        Action::WorkspaceManage
    } else {
        Action::WorkspaceWrite
    };
    // Callers who cannot even read the workspace get 404 rather than 403.
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let z = rbac::authorize(&st, &ctx, action, &ResourceRef::workspace(org, ws)).await?;
    let name = req.name.as_deref().map(|n| name_ok(n, 100)).transpose()?;
    let remote_set = req.git_remote.is_some();
    let remote = match req.git_remote.as_deref() {
        Some("") | None => None,
        Some(g) if git_remote_ok(g) => Some(g.to_string()),
        Some(_) => {
            return Err(AppError::bad(
                "git_remote must be an https/ssh URL or user@host:path",
            ));
        }
    };
    if req
        .description
        .as_ref()
        .is_some_and(|d| d.chars().count() > 1000)
    {
        return Err(AppError::bad("description too long"));
    }
    let r = sqlx::query(
        "UPDATE workspaces SET name = COALESCE($3, name),
            git_remote = CASE WHEN $4 THEN $5 ELSE git_remote END,
            description = COALESCE($6, description)
         WHERE id = $1 AND org_id = $2 RETURNING id, name, git_remote, description",
    )
    .bind(ws)
    .bind(org)
    .bind(name)
    .bind(remote_set)
    .bind(remote)
    .bind(&req.description)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(ws_from_row(&r, z.ws_role)?))
}

/// Delete a workspace.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}", tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete_workspace(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceDelete,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    sqlx::query("DELETE FROM workspaces WHERE id = $1 AND org_id = $2")
        .bind(ws)
        .bind(org)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Workspace role grant body.
#[derive(Debug, Deserialize, ToSchema)]
pub struct GrantReq {
    /// Role to grant.
    pub role: WsRole,
}

/// Grant a user a workspace role (the user must be an org member).
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}", request_body = GrantReq, tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 400), (status = 403)))]
pub async fn grant_workspace_user(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, user)): Path<(Uuid, Uuid, Uuid)>,
    Json(req): Json<GrantReq>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceManage,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    if req.role == WsRole::Admin {
        return Err(AppError::bad(
            "workspace admin is granted to a team, never to a single user",
        ));
    }

    let r = sqlx::query(
        "INSERT INTO workspace_members (workspace_id, user_id, role)
         SELECT $1, user_id, $4 FROM org_members WHERE org_id = $2 AND user_id = $3
         ON CONFLICT (workspace_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(ws)
    .bind(org)
    .bind(user)
    .bind(req.role.as_str())
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::bad("user is not a member of this organization"));
    }
    ctx.slot.update(|a| {
        a.detail =
            Some(serde_json::json!({ "user_id": user, "workspace_id": ws, "role": req.role }))
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Revoke a user's workspace grant.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}", tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("user_id" = Uuid, Path, description = "User id")),
    responses((status = 204), (status = 404)))]
pub async fn revoke_workspace_user(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, user)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceManage,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let r = sqlx::query("DELETE FROM workspace_members WHERE workspace_id = $1 AND user_id = $2")
        .bind(ws)
        .bind(user)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Grant a team a workspace role.
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}", request_body = GrantReq, tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("team_id" = Uuid, Path, description = "Team id")),
    responses((status = 204), (status = 400), (status = 403)))]
pub async fn grant_workspace_team(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, team)): Path<(Uuid, Uuid, Uuid)>,
    Json(req): Json<GrantReq>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let z = rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceManage,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    // Elevating a team to workspace admin is an org-admin decision.
    if req.role == WsRole::Admin && !matches!(z.org_role, OrgRole::Owner | OrgRole::Admin) {
        return Err(AppError::forbidden(
            "only org owners and admins can grant workspace admin",
        ));
    }

    let r = sqlx::query(
        "INSERT INTO workspace_teams (workspace_id, team_id, role)
         SELECT $1, id, $4 FROM teams WHERE org_id = $2 AND id = $3
         ON CONFLICT (workspace_id, team_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(ws)
    .bind(org)
    .bind(team)
    .bind(req.role.as_str())
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::bad("team does not belong to this organization"));
    }
    ctx.slot.update(|a| {
        a.detail =
            Some(serde_json::json!({ "team_id": team, "workspace_id": ws, "role": req.role }))
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Revoke a team's workspace grant.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}", tag = "workspaces",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("team_id" = Uuid, Path, description = "Team id")),
    responses((status = 204), (status = 404)))]
pub async fn revoke_workspace_team(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, team)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceManage,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let r = sqlx::query("DELETE FROM workspace_teams WHERE workspace_id = $1 AND team_id = $2")
        .bind(ws)
        .bind(team)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- audit

/// Audit paging parameters.
#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    /// Return records with `seq` below this value.
    pub before_seq: Option<i64>,
    /// Page size (1 to 1000, default 100).
    pub limit: Option<i64>,
}

/// List audit records, newest first.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/audit", tag = "audit",
    params(("org_id" = Uuid, Path, description = "Org id"), ("before_seq" = Option<i64>, Query, description = "Paging cursor"), ("limit" = Option<i64>, Query, description = "Page size")),
    responses((status = 200, body = Vec<AuditRecord>), (status = 403)))]
pub async fn list_audit(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditRecord>>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    Ok(Json(
        audit::list(&st.db, org, q.before_seq, q.limit.unwrap_or(100)).await?,
    ))
}

/// Verify the org's audit chain.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/audit/verify", tag = "audit",
    params(("org_id" = Uuid, Path, description = "Org id")), responses((status = 200, body = VerifyResult), (status = 403)))]
pub async fn verify_audit(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<VerifyResult>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    Ok(Json(audit::verify(&st.db, org).await?))
}

/// Export parameters.
#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    /// `json` (default) or `csv`.
    pub format: Option<String>,
}

/// Export the org's whole audit chain as JSON or CSV (the export is itself audited).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/audit/export", tag = "audit",
    params(("org_id" = Uuid, Path, description = "Org id"), ("format" = Option<String>, Query, description = "json or csv")),
    responses((status = 200), (status = 403)))]
pub async fn export_audit(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Response> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    let fmt = q.format.as_deref().unwrap_or("json");
    if fmt != "json" && fmt != "csv" {
        return Err(AppError::bad("format must be json or csv"));
    }
    ctx.slot.update(|a| {
        a.force = true;
        a.action = Some("audit.export".into());
        a.detail = Some(serde_json::json!({ "format": fmt }));
    });
    let records = audit::export_all(&st.db, org).await?;
    let resp = if fmt == "csv" {
        (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"audit.csv\"",
                ),
            ],
            audit::to_csv(&records),
        )
            .into_response()
    } else {
        (
            [(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit.json\"",
            )],
            Json(records),
        )
            .into_response()
    };
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert!(slug_ok("acme"));
        assert!(slug_ok("a1-b2"));
        assert!(!slug_ok("-acme"));
        assert!(!slug_ok("Acme"));
        assert!(!slug_ok("a"));
        assert!(!slug_ok("a b"));
        assert!(!slug_ok("a/../b"));
    }

    #[test]
    fn git_remotes() {
        assert!(git_remote_ok("https://github.com/acme/api.git"));
        assert!(git_remote_ok("ssh://git@github.com/acme/api.git"));
        assert!(git_remote_ok("git@github.com:acme/api.git"));
        assert!(!git_remote_ok("file:///etc/passwd"));
        assert!(!git_remote_ok("http://github.com/x"));
        assert!(!git_remote_ok("https://user:pw@github.com/x"));
        assert!(!git_remote_ok("--upload-pack=evil"));
        assert!(!git_remote_ok("ext::sh -c evil"));
        assert!(!git_remote_ok("/local/path"));
        assert!(!git_remote_ok(""));
    }

    #[test]
    fn domains() {
        assert_eq!(
            normalize_domains(&["ACME.com".into(), "acme.com".into()]).unwrap(),
            vec!["acme.com"]
        );
        assert!(normalize_domains(&["no_dot".into()]).is_err());
        assert!(normalize_domains(&["a b.com".into()]).is_err());
    }

    #[test]
    fn owner_changes_need_owner() {
        use OrgRole::*;
        assert!(!can_assign(Admin, None, Some(Owner)));
        assert!(!can_assign(Admin, Some(Owner), Some(Developer)));
        assert!(!can_assign(Admin, Some(Owner), None));
        assert!(can_assign(Owner, Some(Owner), Some(Developer)));
        assert!(can_assign(Admin, Some(Developer), Some(Admin)));
        assert!(!can_assign(Developer, Some(Viewer), Some(Developer)));
    }
}
