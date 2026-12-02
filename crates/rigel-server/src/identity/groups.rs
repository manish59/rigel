//! Org groups (manual, SCIM-, SAML-, OIDC- or GitHub-team-sourced) and role grants via groups.
//!
//! Authorization stays in `rbac`/`auth`; this module only keeps data and exposes
//! [`groups_of`] and [`effective_org_role`] for the permission checks. A group may carry a
//! role (`admin`, `member`, `viewer`, never `owner`); a user who holds no direct
//! membership gets a membership with source `group` that follows the grants.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, ResourceRef};

/// A group a user belongs to.
#[derive(Debug, Clone, Serialize)]
pub struct GroupRef {
    /// Group id.
    pub id: Uuid,
    /// Group name (unique per org, case-insensitive).
    pub name: String,
    /// Where the group comes from: manual, scim, saml, oidc or github.
    pub source: String,
    /// Role the group grants, if any.
    pub role: Option<OrgRole>,
}

/// Groups of `user` in `org`. Empty unless the user is currently a member of the org.
pub async fn groups_of(db: &PgPool, user: Uuid, org: Uuid) -> Result<Vec<GroupRef>, AppError> {
    let rows = sqlx::query(
        "SELECT g.id, g.name, g.source, g.role
         FROM org_group_members gm
         JOIN org_groups g ON g.id = gm.group_id
         JOIN org_members m ON m.org_id = g.org_id AND m.user_id = gm.user_id
         WHERE g.org_id = $1 AND gm.user_id = $2 ORDER BY lower(g.name)",
    )
    .bind(org)
    .bind(user)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(GroupRef {
                id: r.try_get("id")?,
                name: r.try_get("name")?,
                source: r.try_get("source")?,
                role: r
                    .try_get::<Option<String>, _>("role")?
                    .and_then(|s| OrgRole::parse(&s)),
            })
        })
        .collect()
}

/// The user's effective org role: the higher of the direct membership and any group grant.
pub async fn effective_org_role(
    db: &PgPool,
    user: Uuid,
    org: Uuid,
) -> Result<Option<OrgRole>, AppError> {
    let direct: Option<String> =
        sqlx::query_scalar("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(db)
            .await?;
    let Some(direct) = direct.and_then(|s| OrgRole::parse(&s)) else {
        return Ok(None);
    };
    let best = groups_of(db, user, org)
        .await?
        .into_iter()
        .filter_map(|g| g.role)
        .max_by_key(|r| r.rank());
    Ok(Some(match best {
        Some(g) if g.rank() > direct.rank() => g,
        _ => direct,
    }))
}

/// Keep a group-derived membership in step with the group grants.
pub async fn reconcile_member(db: &PgPool, org: Uuid, user: Uuid) -> Result<(), AppError> {
    let roles: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT g.role FROM org_group_members gm JOIN org_groups g ON g.id = gm.group_id
         WHERE gm.org_id = $1 AND gm.user_id = $2 AND g.role IS NOT NULL",
    )
    .bind(org)
    .bind(user)
    .fetch_all(db)
    .await?;
    let role = roles
        .iter()
        .filter_map(|r| OrgRole::parse(r))
        .max_by_key(|r| r.rank())
        .map(OrgRole::as_str);
    let cur: Option<String> =
        sqlx::query_scalar("SELECT source FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(db)
            .await?;
    match (role, cur.as_deref()) {
        (Some(r), None) => {
            sqlx::query(
                "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'group')
                 ON CONFLICT DO NOTHING",
            )
            .bind(org)
            .bind(user)
            .bind(r)
            .execute(db)
            .await?;
        }
        (Some(r), Some("group")) => {
            sqlx::query("UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2")
                .bind(org)
                .bind(user)
                .bind(r)
                .execute(db)
                .await?;
        }
        (None, Some("group")) => {
            sqlx::query(
                "DELETE FROM org_members WHERE org_id = $1 AND user_id = $2 AND source = 'group'",
            )
            .bind(org)
            .bind(user)
            .execute(db)
            .await?;
        }
        _ => {}
    }
    Ok(())
}

/// Replace the user's memberships sourced from `provider` (`saml`, `oidc`, `github`) with
/// the groups that `external` (the IdP's group names) map to, then follow role grants.
pub async fn sync_external(
    db: &PgPool,
    org: Uuid,
    user: Uuid,
    provider: &str,
    external: &[String],
) -> Result<(), AppError> {
    let desired: Vec<Uuid> = if external.is_empty() {
        vec![]
    } else {
        sqlx::query_scalar(
            "SELECT DISTINCT group_id FROM org_group_mappings
             WHERE org_id = $1 AND provider = $2 AND external_group = ANY($3)",
        )
        .bind(org)
        .bind(provider)
        .bind(external)
        .fetch_all(db)
        .await?
    };
    sqlx::query(
        "DELETE FROM org_group_members
         WHERE org_id = $1 AND user_id = $2 AND source = $3 AND NOT (group_id = ANY($4))",
    )
    .bind(org)
    .bind(user)
    .bind(provider)
    .bind(&desired)
    .execute(db)
    .await?;
    for g in desired {
        sqlx::query(
            "INSERT INTO org_group_members (group_id, user_id, org_id, source) VALUES ($1,$2,$3,$4)
             ON CONFLICT DO NOTHING",
        )
        .bind(g)
        .bind(user)
        .bind(org)
        .bind(provider)
        .execute(db)
        .await?;
    }
    reconcile_member(db, org, user).await
}

async fn members_of(db: &PgPool, group: Uuid) -> Result<Vec<Uuid>, AppError> {
    Ok(
        sqlx::query_scalar("SELECT user_id FROM org_group_members WHERE group_id = $1")
            .bind(group)
            .fetch_all(db)
            .await?,
    )
}

/// Parse a group role grant (`owner` is not grantable through groups).
pub fn parse_grant(role: &str) -> ApiResult<OrgRole> {
    match OrgRole::parse(role) {
        Some(OrgRole::Owner | OrgRole::ServiceAccount) | None => Err(AppError::bad(
            "role must be admin, team_admin, member, viewer or auditor",
        )),
        Some(r) => Ok(r),
    }
}

// --------------------------------------------------------------------- API

/// A group as returned by the API.
#[derive(Debug, Serialize)]
pub struct GroupOut {
    /// Group id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Source.
    pub source: String,
    /// Role granted to members.
    pub role: Option<String>,
    /// Member user ids.
    pub members: Vec<Uuid>,
}

async fn load_group(db: &PgPool, org: Uuid, id: Uuid) -> ApiResult<GroupOut> {
    let r =
        sqlx::query("SELECT id, name, source, role FROM org_groups WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org)
            .fetch_optional(db)
            .await?
            .ok_or(AppError::NotFound)?;
    Ok(GroupOut {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        source: r.try_get("source")?,
        role: r.try_get("role")?,
        members: members_of(db, id).await?,
    })
}

/// List the org's groups.
pub async fn list(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<GroupOut>>> {
    rbac::authorize(&st, &ctx, Action::TeamRead, &ResourceRef::org(org)).await?;
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM org_groups WHERE org_id = $1 ORDER BY lower(name)")
            .bind(org)
            .fetch_all(&st.db)
            .await?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(load_group(&st.db, org, id).await?);
    }
    Ok(Json(out))
}

/// Create-group request.
#[derive(Debug, Deserialize)]
pub struct CreateGroup {
    /// Name.
    pub name: String,
    /// Optional role grant.
    pub role: Option<String>,
}

/// Create a manual group.
pub async fn create(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateGroup>,
) -> ApiResult<(StatusCode, Json<GroupOut>)> {
    let az = rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(AppError::bad("name must be 1 to 200 characters"));
    }
    let role = req.role.as_deref().map(parse_grant).transpose()?;
    if role.is_some_and(|r| r.rank() > az.org_role.rank()) {
        return Err(AppError::forbidden("cannot grant a role above your own"));
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO org_groups (id, org_id, name, source, role) VALUES ($1,$2,$3,'manual',$4)",
    )
    .bind(id)
    .bind(org)
    .bind(&name)
    .bind(role.map(OrgRole::as_str))
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.action = Some("group.create".into());
        a.detail = Some(serde_json::json!({ "group_id": id }));
    });
    Ok((
        StatusCode::CREATED,
        Json(load_group(&st.db, org, id).await?),
    ))
}

/// Read one group.
pub async fn get(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<GroupOut>> {
    rbac::authorize(&st, &ctx, Action::TeamRead, &ResourceRef::org(org)).await?;
    Ok(Json(load_group(&st.db, org, id).await?))
}

/// Update-group request.
#[derive(Debug, Deserialize)]
pub struct PatchGroup {
    /// New name (manual groups only).
    pub name: Option<String>,
    /// New role grant; `""` clears it.
    pub role: Option<String>,
}

/// Rename a manual group or change its role grant.
pub async fn patch(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PatchGroup>,
) -> ApiResult<Json<GroupOut>> {
    let az = rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let g = load_group(&st.db, org, id).await?;
    if let Some(n) = &req.name {
        if g.source != "manual" {
            return Err(AppError::bad("only manual groups can be renamed"));
        }
        let n = n.trim();
        if n.is_empty() || n.chars().count() > 200 {
            return Err(AppError::bad("name must be 1 to 200 characters"));
        }
        sqlx::query("UPDATE org_groups SET name = $1 WHERE id = $2 AND org_id = $3")
            .bind(n)
            .bind(id)
            .bind(org)
            .execute(&st.db)
            .await?;
    }
    if let Some(r) = &req.role {
        let role = if r.is_empty() {
            None
        } else {
            Some(parse_grant(r)?)
        };
        if role.is_some_and(|r| r.rank() > az.org_role.rank()) {
            return Err(AppError::forbidden("cannot grant a role above your own"));
        }
        sqlx::query("UPDATE org_groups SET role = $1 WHERE id = $2 AND org_id = $3")
            .bind(role.map(OrgRole::as_str))
            .bind(id)
            .bind(org)
            .execute(&st.db)
            .await?;
        for u in members_of(&st.db, id).await? {
            reconcile_member(&st.db, org, u).await?;
        }
    }
    ctx.slot.update(|a| {
        a.action = Some("group.update".into());
        a.detail = Some(serde_json::json!({ "group_id": id }));
    });
    Ok(Json(load_group(&st.db, org, id).await?))
}

/// Delete a group (its role grants end with it).
pub async fn delete(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let members = members_of(&st.db, id).await?;
    let r = sqlx::query("DELETE FROM org_groups WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    for u in members {
        reconcile_member(&st.db, org, u).await?;
    }
    ctx.slot.update(|a| {
        a.action = Some("group.delete".into());
        a.detail = Some(serde_json::json!({ "group_id": id }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Add an org member to a manual group.
pub async fn add_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, user)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let g = load_group(&st.db, org, id).await?;
    if g.source != "manual" {
        return Err(AppError::bad(
            "membership of this group is managed by its source",
        ));
    }
    let member: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&st.db)
            .await?;
    if member.is_none() {
        return Err(AppError::NotFound);
    }
    sqlx::query(
        "INSERT INTO org_group_members (group_id, user_id, org_id, source) VALUES ($1,$2,$3,'manual')
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(user)
    .bind(org)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.action = Some("group.member.add".into());
        a.detail = Some(serde_json::json!({ "group_id": id, "user_id": user }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a user from a manual group.
pub async fn remove_member(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id, user)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let g = load_group(&st.db, org, id).await?;
    if g.source != "manual" {
        return Err(AppError::bad(
            "membership of this group is managed by its source",
        ));
    }
    sqlx::query(
        "DELETE FROM org_group_members WHERE group_id = $1 AND user_id = $2 AND org_id = $3",
    )
    .bind(id)
    .bind(user)
    .bind(org)
    .execute(&st.db)
    .await?;
    reconcile_member(&st.db, org, user).await?;
    ctx.slot.update(|a| {
        a.action = Some("group.member.remove".into());
        a.detail = Some(serde_json::json!({ "group_id": id, "user_id": user }));
    });
    Ok(StatusCode::NO_CONTENT)
}

/// An IdP group name mapped to an org group.
#[derive(Debug, Serialize, Deserialize)]
pub struct Mapping {
    /// Mapping id (ignored on create).
    #[serde(default)]
    pub id: Option<Uuid>,
    /// `saml`, `oidc` or `github` (`org/team`).
    pub provider: String,
    /// The group name as the IdP sends it.
    pub external_group: String,
    /// Target org group.
    pub group_id: Uuid,
}

/// List the org's IdP group mappings.
pub async fn list_mappings(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<Mapping>>> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT id, provider, external_group, group_id FROM org_group_mappings WHERE org_id = $1
         ORDER BY provider, external_group",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = vec![];
    for r in &rows {
        out.push(Mapping {
            id: r.try_get("id")?,
            provider: r.try_get("provider")?,
            external_group: r.try_get("external_group")?,
            group_id: r.try_get("group_id")?,
        });
    }
    Ok(Json(out))
}

/// Map an IdP group name to an org group.
pub async fn create_mapping(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<Mapping>,
) -> ApiResult<(StatusCode, Json<Mapping>)> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    if !matches!(req.provider.as_str(), "saml" | "oidc" | "github")
        || req.external_group.is_empty()
        || req.external_group.len() > 500
    {
        return Err(AppError::bad(
            "provider must be saml, oidc or github and external_group 1-500 chars",
        ));
    }
    // The target group must belong to this org.
    load_group(&st.db, org, req.group_id).await?;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO org_group_mappings (id, org_id, provider, external_group, group_id) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(id)
    .bind(org)
    .bind(&req.provider)
    .bind(&req.external_group)
    .bind(req.group_id)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.action = Some("group.mapping.create".into());
        a.detail = Some(serde_json::json!({ "mapping_id": id, "provider": req.provider }));
    });
    Ok((
        StatusCode::CREATED,
        Json(Mapping {
            id: Some(id),
            ..req
        }),
    ))
}

/// Delete a mapping.
pub async fn delete_mapping(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::TeamManage, &ResourceRef::org(org)).await?;
    let r = sqlx::query("DELETE FROM org_group_mappings WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot.update(|a| {
        a.action = Some("group.mapping.delete".into());
        a.detail = Some(serde_json::json!({ "mapping_id": id }));
    });
    Ok(StatusCode::NO_CONTENT)
}
