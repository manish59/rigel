//! Per-resource grants (collection, environment, secret, runner) to a user or team.
//!
//! A resource with at least one grant is *restricted*: members other than owners and
//! admins keep only the lesser of their workspace level and their own grant, and lose
//! access altogether without one. Grants never raise anyone above their org role.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{Action, GrantKind, ResourceRef, WsRole, authorize};
use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::error::{ApiResult, AppError};

/// Who a grant is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GranteeKind {
    /// A single org member.
    User,
    /// Every member of a team.
    Team,
}

impl GranteeKind {
    fn as_str(self) -> &'static str {
        match self {
            GranteeKind::User => "user",
            GranteeKind::Team => "team",
        }
    }
}

/// One resource grant.
#[derive(Debug, Serialize, ToSchema)]
pub struct GrantOut {
    /// User or team.
    pub grantee_kind: GranteeKind,
    /// User or team id.
    pub grantee_id: Uuid,
    /// `viewer` or `editor`.
    pub role: WsRole,
}

/// Grant body: `viewer` (read) or `editor` (read, write, run).
#[derive(Debug, Deserialize, ToSchema)]
pub struct ResourceGrantReq {
    /// Role to grant (`admin` is not a resource role).
    pub role: WsRole,
}

/// Remove every grant on a resource. Lanes that delete collections, environments,
/// secrets or runners must call this so stale grants cannot resurface on an id reuse.
pub async fn purge(
    db: &sqlx::PgPool,
    org: Uuid,
    kind: GrantKind,
    resource_id: Uuid,
) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM resource_grants WHERE org_id = $1 AND kind = $2 AND resource_id = $3")
        .bind(org)
        .bind(kind.as_str())
        .bind(resource_id)
        .execute(db)
        .await
        .map(|r| r.rows_affected())
}

fn ws_kind(s: &str) -> ApiResult<GrantKind> {
    match GrantKind::parse(s) {
        Some(k) if k != GrantKind::Runner => Ok(k),
        _ => Err(AppError::NotFound),
    }
}

fn grantee(s: &str) -> ApiResult<GranteeKind> {
    match s {
        "user" => Ok(GranteeKind::User),
        "team" => Ok(GranteeKind::Team),
        _ => Err(AppError::NotFound),
    }
}

async fn list(st: &Shared, org: Uuid, kind: GrantKind, id: Uuid) -> ApiResult<Json<Vec<GrantOut>>> {
    let rows = sqlx::query(
        "SELECT grantee_kind, grantee_id, role FROM resource_grants
         WHERE org_id = $1 AND kind = $2 AND resource_id = $3 ORDER BY created_at, grantee_id",
    )
    .bind(org)
    .bind(kind.as_str())
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(GrantOut {
            grantee_kind: if r.try_get::<String, _>("grantee_kind")? == "team" {
                GranteeKind::Team
            } else {
                GranteeKind::User
            },
            grantee_id: r.try_get("grantee_id")?,
            role: WsRole::parse(&r.try_get::<String, _>("role")?).unwrap_or(WsRole::Viewer),
        });
    }
    Ok(Json(out))
}

#[allow(clippy::too_many_arguments)]
async fn put(
    st: &Shared,
    ctx: &AuthCtx,
    org: Uuid,
    ws: Option<Uuid>,
    kind: GrantKind,
    id: Uuid,
    who: GranteeKind,
    who_id: Uuid,
    role: WsRole,
) -> ApiResult<StatusCode> {
    if role == WsRole::Admin {
        return Err(AppError::bad("resource grants are viewer or editor"));
    }
    // The grantee must belong to the org named in the path.
    let ok: Option<i32> = match who {
        GranteeKind::User => {
            sqlx::query_scalar("SELECT 1 FROM org_members WHERE org_id = $1 AND user_id = $2")
        }
        GranteeKind::Team => {
            sqlx::query_scalar("SELECT 1 FROM teams WHERE org_id = $1 AND id = $2")
        }
    }
    .bind(org)
    .bind(who_id)
    .fetch_optional(&st.db)
    .await?;
    if ok.is_none() {
        return Err(AppError::bad(
            "grantee does not belong to this organization",
        ));
    }
    sqlx::query(
        "INSERT INTO resource_grants (org_id, workspace_id, kind, resource_id, grantee_kind, grantee_id, role, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT (org_id, kind, resource_id, grantee_kind, grantee_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(org)
    .bind(ws)
    .bind(kind.as_str())
    .bind(id)
    .bind(who.as_str())
    .bind(who_id)
    .bind(role.as_str())
    .bind(ctx.user_id)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.detail = Some(serde_json::json!({
            "kind": kind.as_str(), "resource_id": id, "grantee_kind": who.as_str(),
            "grantee_id": who_id, "role": role
        }))
    });
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    st: &Shared,
    org: Uuid,
    kind: GrantKind,
    id: Uuid,
    who: GranteeKind,
    who_id: Uuid,
) -> ApiResult<StatusCode> {
    let r = sqlx::query(
        "DELETE FROM resource_grants WHERE org_id = $1 AND kind = $2 AND resource_id = $3
         AND grantee_kind = $4 AND grantee_id = $5",
    )
    .bind(org)
    .bind(kind.as_str())
    .bind(id)
    .bind(who.as_str())
    .bind(who_id)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// List the grants on a workspace-scoped resource (collection, environment, secret).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}", tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"),
           ("kind" = String, Path, description = "collection | environment | secret"), ("resource_id" = Uuid, Path, description = "Resource id")),
    responses((status = 200, body = Vec<GrantOut>), (status = 403), (status = 404)))]
pub async fn list_resource_grants(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, kind, id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> ApiResult<Json<Vec<GrantOut>>> {
    let kind = ws_kind(&kind)?;
    let res = ResourceRef::grantable(kind, org, Some(ws), id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    list(&st, org, kind, id).await
}

/// Grant a user or team a role on a workspace-scoped resource.
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}", request_body = ResourceGrantReq, tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"),
           ("kind" = String, Path, description = "collection | environment | secret"), ("resource_id" = Uuid, Path, description = "Resource id"),
           ("grantee_kind" = String, Path, description = "user | team"), ("grantee_id" = Uuid, Path, description = "User or team id")),
    responses((status = 204), (status = 400), (status = 403), (status = 404)))]
pub async fn put_resource_grant(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, kind, id, who, who_id)): Path<(Uuid, Uuid, String, Uuid, String, Uuid)>,
    Json(req): Json<ResourceGrantReq>,
) -> ApiResult<StatusCode> {
    let kind = ws_kind(&kind)?;
    let res = ResourceRef::grantable(kind, org, Some(ws), id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    put(
        &st,
        &ctx,
        org,
        Some(ws),
        kind,
        id,
        grantee(&who)?,
        who_id,
        req.role,
    )
    .await
}

/// Remove a grant from a workspace-scoped resource.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}", tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"),
           ("kind" = String, Path, description = "collection | environment | secret"), ("resource_id" = Uuid, Path, description = "Resource id"),
           ("grantee_kind" = String, Path, description = "user | team"), ("grantee_id" = Uuid, Path, description = "User or team id")),
    responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete_resource_grant(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, kind, id, who, who_id)): Path<(Uuid, Uuid, String, Uuid, String, Uuid)>,
) -> ApiResult<StatusCode> {
    let kind = ws_kind(&kind)?;
    let res = ResourceRef::grantable(kind, org, Some(ws), id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    remove(&st, org, kind, id, grantee(&who)?, who_id).await
}

/// List the grants on a runner.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/runners/{runner_id}/grants", tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("runner_id" = Uuid, Path, description = "Runner id")),
    responses((status = 200, body = Vec<GrantOut>), (status = 403), (status = 404)))]
pub async fn list_runner_grants(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<GrantOut>>> {
    let res = ResourceRef::grantable(GrantKind::Runner, org, None, id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    list(&st, org, GrantKind::Runner, id).await
}

/// Grant a user or team a role on a runner (restricting it to them).
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}", request_body = ResourceGrantReq, tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("runner_id" = Uuid, Path, description = "Runner id"),
           ("grantee_kind" = String, Path, description = "user | team"), ("grantee_id" = Uuid, Path, description = "User or team id")),
    responses((status = 204), (status = 400), (status = 403), (status = 404)))]
pub async fn put_runner_grant(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, who, who_id)): Path<(Uuid, Uuid, String, Uuid)>,
    Json(req): Json<ResourceGrantReq>,
) -> ApiResult<StatusCode> {
    let res = ResourceRef::grantable(GrantKind::Runner, org, None, id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    put(
        &st,
        &ctx,
        org,
        None,
        GrantKind::Runner,
        id,
        grantee(&who)?,
        who_id,
        req.role,
    )
    .await
}

/// Remove a grant from a runner.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}", tag = "grants",
    params(("org_id" = Uuid, Path, description = "Org id"), ("runner_id" = Uuid, Path, description = "Runner id"),
           ("grantee_kind" = String, Path, description = "user | team"), ("grantee_id" = Uuid, Path, description = "User or team id")),
    responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete_runner_grant(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, who, who_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> ApiResult<StatusCode> {
    let res = ResourceRef::grantable(GrantKind::Runner, org, None, id).ok_or(AppError::NotFound)?;
    authorize(&st, &ctx, Action::GrantManage, &res).await?;
    remove(&st, org, GrantKind::Runner, id, grantee(&who)?, who_id).await
}
