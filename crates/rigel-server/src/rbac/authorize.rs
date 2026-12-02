//! The single authorization entry point.

use sqlx::Row;
use uuid::Uuid;

use super::{
    Action, Decision, GrantKind, Level, OrgRole, ResourceRef, WsRole, decide, matrix, narrow,
    org_default_level, scope_allows, workspace_level,
};
use crate::app::Shared;
use crate::auth::{AuthCtx, Via};
use crate::error::AppError;

/// Result of a successful authorization check.
#[derive(Debug, Clone, Copy)]
pub struct Authz {
    /// Caller's org role.
    pub org_role: OrgRole,
    /// Caller's effective workspace role on the target workspace, if one applied.
    pub ws_role: Option<WsRole>,
}

/// Why a request was refused. Converts to the HTTP error (`NotFound` hides existence).
#[derive(Debug)]
pub enum Forbidden {
    /// Not a member / cannot see the resource: 404.
    NotFound,
    /// Visible but not permitted: 403.
    Denied(&'static str),
    /// Backing store failure (fails closed): 500.
    Internal(String),
}

impl From<Forbidden> for AppError {
    fn from(f: Forbidden) -> Self {
        match f {
            Forbidden::NotFound => AppError::NotFound,
            Forbidden::Denied(m) => AppError::forbidden(m),
            Forbidden::Internal(m) => AppError::Internal(m),
        }
    }
}

impl From<sqlx::Error> for Forbidden {
    fn from(e: sqlx::Error) -> Self {
        Forbidden::Internal(e.to_string())
    }
}

/// Highest workspace roles the user holds directly and through teams.
async fn ws_grants(
    st: &Shared,
    ws: Uuid,
    user: Uuid,
) -> Result<(Option<WsRole>, Option<WsRole>), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT role, false AS via_team FROM workspace_members WHERE workspace_id = $1 AND user_id = $2
         UNION ALL
         SELECT wt.role, true FROM workspace_teams wt JOIN team_members tm ON tm.team_id = wt.team_id
         WHERE wt.workspace_id = $1 AND tm.user_id = $2",
    )
    .bind(ws)
    .bind(user)
    .fetch_all(&st.db)
    .await?;
    let (mut direct, mut team) = (None, None);
    for r in &rows {
        let role = WsRole::parse(&r.try_get::<String, _>("role")?);
        let slot = if r.try_get::<bool, _>("via_team")? {
            &mut team
        } else {
            &mut direct
        };
        *slot = (*slot).max(role);
    }
    Ok((direct, team))
}

/// The caller's effective level on workspace `ws` (before per-resource narrowing).
pub async fn workspace_level_of(
    st: &Shared,
    role: OrgRole,
    ws: Uuid,
    user: Uuid,
) -> Result<Level, sqlx::Error> {
    let (direct, team) = ws_grants(st, ws, user).await?;
    Ok(workspace_level(role, direct, team))
}

/// `(restricted, my best grant level)` for a grantable resource.
async fn resource_restriction(
    st: &Shared,
    org: Uuid,
    kind: GrantKind,
    id: Uuid,
    user: Uuid,
) -> Result<(bool, Level), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT g.role,
                (g.grantee_kind = 'user' AND g.grantee_id = $4)
                OR (g.grantee_kind = 'team' AND EXISTS (
                    SELECT 1 FROM team_members tm WHERE tm.team_id = g.grantee_id AND tm.user_id = $4)) AS mine
         FROM resource_grants g WHERE g.org_id = $1 AND g.kind = $2 AND g.resource_id = $3",
    )
    .bind(org)
    .bind(kind.as_str())
    .bind(id)
    .bind(user)
    .fetch_all(&st.db)
    .await?;
    let mut best = Level::None;
    for r in &rows {
        if r.try_get::<bool, _>("mine")? {
            let lvl =
                WsRole::parse(&r.try_get::<String, _>("role")?).map_or(Level::None, WsRole::level);
            best = best.max(lvl);
        }
    }
    Ok((!rows.is_empty(), best))
}

/// May `principal` perform `action` on `resource`? The one gate every handler calls.
///
/// The org id inside `resource` must come from the URL path; it is checked against the
/// principal's memberships, and any workspace/team in it must belong to that org.
/// Non-members get 404 so org ids cannot be probed. Denies by default.
pub async fn authorize(
    st: &Shared,
    principal: &AuthCtx,
    action: Action,
    resource: &ResourceRef,
) -> Result<Authz, Forbidden> {
    let org = resource.org_id();
    let row = sqlx::query(
        "SELECT o.enforce_sso, oo.issuer AS org_issuer, os.idp_entity_id AS saml_idp
         FROM org_members m JOIN orgs o ON o.id = m.org_id
         LEFT JOIN org_oidc oo ON oo.org_id = o.id
         LEFT JOIN org_saml os ON os.org_id = o.id
         WHERE m.org_id = $1 AND m.user_id = $2",
    )
    .bind(org)
    .bind(principal.user_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or(Forbidden::NotFound)?;
    // The higher of the direct role and any group grant; the matrix stays the ceiling.
    let org_role = crate::identity::groups::effective_org_role(&st.db, principal.user_id, org)
        .await
        .map_err(|e| Forbidden::Internal(e.to_string()))?
        .ok_or(Forbidden::NotFound)?;
    // Without enterprise org SSO the flag is inert (no lock-out after an upgrade).
    let enforce_sso: bool = row.try_get::<bool, _>("enforce_sso")? && st.cfg.enterprise_org_sso;
    // Only members may write into the org's audit chain; outsiders land on the
    // platform chain (set nothing).
    principal.slot.update(|a| a.chains = vec![org]);

    // Service accounts have no interactive login: exempt from SSO, still org/scope bound.
    if enforce_sso && org_role != OrgRole::ServiceAccount {
        // The credential must have been minted by *this org's* IdP.
        let org_issuer: Option<String> = row.try_get("org_issuer")?;
        let saml_issuer: Option<String> = row
            .try_get::<Option<String>, _>("saml_idp")?
            .map(|e| format!("saml:{e}"));
        let (method, issuer, minted_by) = match &principal.via {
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
        let expected = match method {
            "oidc" => org_issuer.as_deref(),
            "saml" => saml_issuer.as_deref(),
            _ => None,
        };
        if expected.is_none() || issuer != expected || minted_by != Some(org) {
            return Err(Forbidden::Denied("this organization requires SSO login"));
        }
    }
    if let Via::Token { id, .. } = &principal.via {
        let blocked: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM token_sso_blocks WHERE token_id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .fetch_optional(&st.db)
        .await?;
        if blocked.is_some() {
            return Err(Forbidden::Denied(
                "this token predates SSO enforcement for the organization; create a new one after SSO login",
            ));
        }
    }
    // Service accounts are machines: an interactive session is never theirs.
    if org_role == OrgRole::ServiceAccount && matches!(principal.via, Via::Session { .. }) {
        return Err(Forbidden::Denied(
            "service accounts authenticate with API tokens only",
        ));
    }
    if matches!(&principal.via, Via::Token { scope, .. } if !scope_allows(*scope, action)) {
        return Err(Forbidden::Denied("token scope is insufficient"));
    }

    // Everything named in the path must live in the org named in the path.
    if let ResourceRef::Team { team, .. } = resource {
        let ok: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM teams WHERE id = $1 AND org_id = $2")
                .bind(team)
                .bind(org)
                .fetch_optional(&st.db)
                .await?;
        if ok.is_none() {
            return Err(Forbidden::NotFound);
        }
    }
    if let Some(ws) = resource.workspace_id() {
        let ok: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM workspaces WHERE id = $1 AND org_id = $2")
                .bind(ws)
                .bind(org)
                .fetch_optional(&st.db)
                .await?;
        if ok.is_none() {
            return Err(Forbidden::NotFound);
        }
    }

    // Own-team administration: team admins manage only teams they belong to.
    if action == Action::TeamMemberManage && org_role == OrgRole::TeamAdmin {
        let ResourceRef::Team { team, .. } = resource else {
            return Err(Forbidden::Denied("insufficient permissions"));
        };
        let member: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM team_members WHERE team_id = $1 AND user_id = $2")
                .bind(team)
                .bind(principal.user_id)
                .fetch_optional(&st.db)
                .await?;
        if member.is_none() {
            return Err(Forbidden::Denied("insufficient permissions"));
        }
    }

    let needs_level = action.level() != Level::None;
    let mut level = Level::None;
    let mut held = Level::None;
    if needs_level {
        level = match (resource.workspace_id(), resource) {
            (Some(ws), _) => {
                let (direct, team) = ws_grants(st, ws, principal.user_id).await?;
                held = direct.max(team).map_or(Level::None, WsRole::level);
                workspace_level(org_role, direct, team)
            }
            (None, ResourceRef::Runner { .. }) => org_default_level(org_role),
            // A workspace-scoped action against a non-workspace resource is a coding
            // error: fail closed.
            _ => return Err(Forbidden::Denied("insufficient permissions")),
        };
        // Per-resource grants narrow, never widen. Managing the grants themselves is
        // exempt so a workspace admin cannot lock themselves out.
        if action != Action::GrantManage
            && let Some((kind, id)) = resource.grant_key()
        {
            let (restricted, mine) =
                resource_restriction(st, org, kind, id, principal.user_id).await?;
            level = narrow(org_role, level, restricted, mine);
        }
    }
    match decide(org_role, action, level) {
        Decision::Allow => Ok(Authz {
            org_role,
            // The grant the caller actually holds, never above their effective level.
            ws_role: held.min(level).as_ws_role(),
        }),
        Decision::Hidden if matrix::allows(org_role, action) => Err(Forbidden::NotFound),
        _ => Err(Forbidden::Denied("insufficient permissions")),
    }
}
