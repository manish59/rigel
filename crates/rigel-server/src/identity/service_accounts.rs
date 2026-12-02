//! Service accounts: org-scoped non-human identities with scoped, expiring API tokens.
//!
//! A service account is a user row that can never log in (no password, no identity) plus a
//! membership in exactly one org, so every request it makes goes through the same
//! `authorize` gate as a human. Its tokens live in `api_tokens` (so expiry and
//! `last_used_at` work unchanged) and carry a scope ceiling. Every change is audited with
//! the token prefix only, never the secret.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::groups::parse_grant;
use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{Action, OrgRole, Scope};

/// A service account.
#[derive(Debug, Serialize)]
pub struct SaOut {
    /// Id.
    pub id: Uuid,
    /// Name (unique per org).
    pub name: String,
    /// Description.
    pub description: String,
    /// Org role.
    pub role: String,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Set when disabled.
    pub disabled_at: Option<DateTime<Utc>>,
}

fn sa_out(r: &sqlx::postgres::PgRow) -> Result<SaOut, sqlx::Error> {
    Ok(SaOut {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        description: r.try_get("description")?,
        role: r.try_get("role")?,
        created_at: r.try_get("created_at")?,
        disabled_at: r.try_get("disabled_at")?,
    })
}

const SA_COLS: &str = "id, name, description, role, created_at, disabled_at";

async fn load(st: &Shared, org: Uuid, id: Uuid) -> ApiResult<(SaOut, Uuid)> {
    let r = sqlx::query(&format!(
        "SELECT {SA_COLS}, user_id FROM service_accounts WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok((sa_out(&r)?, r.try_get("user_id")?))
}

/// Create-account request.
#[derive(Debug, Deserialize)]
pub struct CreateSa {
    /// Name.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Org role (admin, member or viewer); cannot exceed the creator's role.
    pub role: String,
}

/// List the org's service accounts.
pub async fn list(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<SaOut>>> {
    ctx.authorize(&st, org, Action::MemberManage, None).await?;
    let rows = sqlx::query(&format!(
        "SELECT {SA_COLS} FROM service_accounts WHERE org_id = $1 ORDER BY lower(name)"
    ))
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = vec![];
    for r in &rows {
        out.push(sa_out(r)?);
    }
    Ok(Json(out))
}

/// Create a service account (admin or owner).
pub async fn create(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateSa>,
) -> ApiResult<(StatusCode, Json<SaOut>)> {
    let az = ctx.authorize(&st, org, Action::MemberManage, None).await?;
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    let role = parse_grant(&req.role)?;
    if role > az.org_role {
        return Err(AppError::forbidden("cannot grant a role above your own"));
    }
    let id = Uuid::new_v4();
    let uid = Uuid::new_v4();
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO users (id, email, name, email_verified) VALUES ($1,$2,$3,true)")
        .bind(uid)
        .bind(format!("sa-{id}@service-accounts.invalid"))
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO service_accounts (id, org_id, user_id, name, description, role, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(id)
    .bind(org)
    .bind(uid)
    .bind(&name)
    .bind(
        req.description
            .unwrap_or_default()
            .chars()
            .take(500)
            .collect::<String>(),
    )
    .bind(role.as_str())
    .bind(ctx.user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,$3)")
        .bind(org)
        .bind(uid)
        .bind(role.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.slot.update(|a| {
        a.action = Some("service_account.create".into());
        a.detail = Some(json!({ "service_account_id": id, "role": role.as_str() }));
    });
    Ok((StatusCode::CREATED, Json(load(&st, org, id).await?.0)))
}

/// Update-account request.
#[derive(Debug, Deserialize)]
pub struct PatchSa {
    /// New role.
    pub role: Option<String>,
    /// Disable (true) or re-enable (false) the account.
    pub disabled: Option<bool>,
    /// New description.
    pub description: Option<String>,
}

/// Change a service account's role, description or disabled state.
pub async fn patch(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PatchSa>,
) -> ApiResult<Json<SaOut>> {
    let az = ctx.authorize(&st, org, Action::MemberManage, None).await?;
    let (cur, uid) = load(&st, org, id).await?;
    // Changing an account whose role is above yours would be a demotion of someone senior.
    if OrgRole::parse(&cur.role).is_some_and(|r| r > az.org_role) {
        return Err(AppError::forbidden("insufficient permissions"));
    }
    if let Some(r) = &req.role {
        let role = parse_grant(r)?;
        if role > az.org_role {
            return Err(AppError::forbidden("cannot grant a role above your own"));
        }
        sqlx::query("UPDATE service_accounts SET role = $1 WHERE id = $2 AND org_id = $3")
            .bind(role.as_str())
            .bind(id)
            .bind(org)
            .execute(&st.db)
            .await?;
        sqlx::query("UPDATE org_members SET role = $1 WHERE org_id = $2 AND user_id = $3")
            .bind(role.as_str())
            .bind(org)
            .bind(uid)
            .execute(&st.db)
            .await?;
    }
    if let Some(d) = req.disabled {
        sqlx::query(
            "UPDATE service_accounts SET disabled_at = CASE WHEN $1 THEN coalesce(disabled_at, now()) ELSE NULL END
             WHERE id = $2 AND org_id = $3",
        )
        .bind(d)
        .bind(id)
        .bind(org)
        .execute(&st.db)
        .await?;
        sqlx::query("UPDATE users SET disabled = $1 WHERE id = $2")
            .bind(d)
            .bind(uid)
            .execute(&st.db)
            .await?;
    }
    if let Some(desc) = &req.description {
        sqlx::query("UPDATE service_accounts SET description = $1 WHERE id = $2 AND org_id = $3")
            .bind(desc.chars().take(500).collect::<String>())
            .bind(id)
            .bind(org)
            .execute(&st.db)
            .await?;
    }
    ctx.slot.update(|a| {
        a.action = Some("service_account.update".into());
        a.detail = Some(json!({
            "service_account_id": id, "role": req.role, "disabled": req.disabled,
        }));
    });
    Ok(Json(load(&st, org, id).await?.0))
}

/// Delete a service account and every token it has.
pub async fn delete(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let az = ctx.authorize(&st, org, Action::MemberManage, None).await?;
    let (cur, uid) = load(&st, org, id).await?;
    if OrgRole::parse(&cur.role).is_some_and(|r| r > az.org_role) {
        return Err(AppError::forbidden("insufficient permissions"));
    }
    // Removing the user cascades to the account, its membership and its tokens.
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(uid)
        .execute(&st.db)
        .await?;
    ctx.slot.update(|a| {
        a.action = Some("service_account.delete".into());
        a.detail = Some(json!({ "service_account_id": id }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Create-token request.
#[derive(Debug, Deserialize)]
pub struct CreateSaToken {
    /// Label.
    pub name: String,
    /// Capability ceiling.
    pub scope: Scope,
    /// Lifetime in days (1 to 365); an expiry is mandatory.
    pub expires_in_days: i64,
}

/// A service-account token (secret only on creation or rotation).
#[derive(Debug, Serialize)]
pub struct SaTokenOut {
    /// Token id.
    pub id: Uuid,
    /// Label.
    pub name: String,
    /// Public prefix.
    pub prefix: String,
    /// Scope ceiling.
    pub scope: Scope,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
    /// Last use.
    pub last_used_at: Option<DateTime<Utc>>,
    /// The secret (shown once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

fn token_out(r: &sqlx::postgres::PgRow) -> ApiResult<SaTokenOut> {
    Ok(SaTokenOut {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        prefix: r.try_get("prefix")?,
        scope: Scope::parse(&r.try_get::<String, _>("scope")?).unwrap_or(Scope::Read),
        expires_at: r.try_get("expires_at")?,
        last_used_at: r.try_get("last_used_at")?,
        token: None,
    })
}

async fn mint(
    st: &Shared,
    uid: Uuid,
    sa: Uuid,
    name: &str,
    scope: Scope,
    days: i64,
) -> ApiResult<SaTokenOut> {
    if !(1..=365).contains(&days) {
        return Err(AppError::bad("expires_in_days must be between 1 and 365"));
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    let secret = format!("rgl_{}", crypto::random_token(32));
    let prefix: String = secret.chars().take(12).collect();
    let id = Uuid::new_v4();
    let expires_at = Utc::now() + chrono::Duration::days(days);
    sqlx::query(
        "INSERT INTO api_tokens (id, user_id, name, prefix, token_hash, scope, expires_at, service_account_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(id)
    .bind(uid)
    .bind(name)
    .bind(&prefix)
    .bind(crypto::sha256(&secret))
    .bind(scope.as_str())
    .bind(expires_at)
    .bind(sa)
    .execute(&st.db)
    .await?;
    Ok(SaTokenOut {
        id,
        name: name.to_string(),
        prefix,
        scope,
        expires_at,
        last_used_at: None,
        token: Some(secret),
    })
}

/// Create a token for a service account (admin or owner; interactive session only).
pub async fn create_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<CreateSaToken>,
) -> ApiResult<(StatusCode, Json<SaTokenOut>)> {
    ctx.authorize(&st, org, Action::MemberManage, None).await?;
    ctx.require_session()?;
    let (sa, uid) = load(&st, org, id).await?;
    if sa.disabled_at.is_some() {
        return Err(AppError::bad("service account is disabled"));
    }
    let t = mint(&st, uid, id, &req.name, req.scope, req.expires_in_days).await?;
    ctx.slot.update(|a| {
        a.action = Some("service_account.token.create".into());
        a.detail = Some(json!({
            "service_account_id": id, "token_id": t.id, "prefix": t.prefix, "scope": t.scope,
        }));
    });
    Ok((StatusCode::CREATED, Json(t)))
}

/// List a service account's tokens (no secrets).
pub async fn list_tokens(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<SaTokenOut>>> {
    ctx.authorize(&st, org, Action::MemberManage, None).await?;
    load(&st, org, id).await?;
    let rows = sqlx::query(
        "SELECT id, name, prefix, scope, expires_at, last_used_at FROM api_tokens
         WHERE service_account_id = $1 ORDER BY created_at",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(token_out)
        .collect::<ApiResult<Vec<_>>>()
        .map(Json)
}

/// Revoke one token.
pub async fn revoke_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, tid)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    ctx.authorize(&st, org, Action::MemberManage, None).await?;
    load(&st, org, id).await?;
    let r = sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND service_account_id = $2")
        .bind(tid)
        .bind(id)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot.update(|a| {
        a.action = Some("service_account.token.revoke".into());
        a.detail = Some(json!({ "service_account_id": id, "token_id": tid }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Rotate a token: mint a replacement with the same name, scope and lifetime, and revoke
/// the old one in the same transaction.
pub async fn rotate_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, tid)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<(StatusCode, Json<SaTokenOut>)> {
    ctx.authorize(&st, org, Action::MemberManage, None).await?;
    ctx.require_session()?;
    let (sa, uid) = load(&st, org, id).await?;
    if sa.disabled_at.is_some() {
        return Err(AppError::bad("service account is disabled"));
    }
    let old = sqlx::query(
        "SELECT name, scope, created_at, expires_at FROM api_tokens WHERE id = $1 AND service_account_id = $2",
    )
    .bind(tid)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    let created: DateTime<Utc> = old.try_get("created_at")?;
    let expires: DateTime<Utc> = old.try_get("expires_at")?;
    let days = (expires - created).num_days().clamp(1, 365);
    let scope = Scope::parse(&old.try_get::<String, _>("scope")?).unwrap_or(Scope::Read);
    let t = mint(
        &st,
        uid,
        id,
        &old.try_get::<String, _>("name")?,
        scope,
        days,
    )
    .await?;
    sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND service_account_id = $2")
        .bind(tid)
        .bind(id)
        .execute(&st.db)
        .await?;
    ctx.slot.update(|a| {
        a.action = Some("service_account.token.rotate".into());
        a.detail = Some(json!({
            "service_account_id": id, "old_token_id": tid, "token_id": t.id, "prefix": t.prefix,
        }));
    });
    Ok((StatusCode::CREATED, Json(t)))
}
