//! Authorization: roles, the permission matrix, resource grants and the one
//! [`authorize`] function every handler goes through.
//!
//! Model, in evaluation order:
//! 1. The caller must be a member of the org named in the *path* (else 404).
//! 2. SSO enforcement and token scope apply.
//! 3. The [`matrix`] (org role x action) is the ceiling. Nothing below can exceed it.
//! 4. Workspace-scoped actions additionally need a [`Level`] on the workspace, derived
//!    from workspace grants; per-resource grants can only narrow that level.
//!
//! See `docs/server.md` ("Authorization") for how other lanes must call this.

mod authorize;
pub mod grants;
pub mod matrix;

#[cfg(test)]
mod coverage;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use authorize::{Authz, Forbidden, authorize, workspace_level_of};
pub use matrix::{
    ALL_ACTIONS, ALL_ROLES, Action, MATRIX, allows, scope_allows, sees_all_workspaces,
};

/// Organization-level role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
pub enum OrgRole {
    /// Everything, including SSO configuration and org settings.
    #[serde(rename = "owner")]
    Owner,
    /// Manages members, teams, workspaces, runners and reads the audit log.
    #[serde(rename = "admin")]
    Admin,
    /// Manages the membership of their own teams and, where a team grant elevates
    /// them, the workspaces those teams administer.
    #[serde(rename = "team_admin")]
    TeamAdmin,
    /// Builds and runs inside the workspaces granted to them. The legacy wire name
    /// is `member`; `developer` is accepted as an alias on input.
    #[serde(rename = "member", alias = "developer")]
    Developer,
    /// Read-only access to the org and all its workspaces; never runs or edits.
    #[serde(rename = "viewer")]
    Viewer,
    /// Reads the audit log and metadata only (no content, no secrets).
    #[serde(rename = "auditor")]
    Auditor,
    /// Machine identity: API tokens only, and only what the token scope allows.
    #[serde(rename = "service_account")]
    ServiceAccount,
}

impl OrgRole {
    /// Database / wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            OrgRole::Owner => "owner",
            OrgRole::Admin => "admin",
            OrgRole::TeamAdmin => "team_admin",
            OrgRole::Developer => "member",
            OrgRole::Viewer => "viewer",
            OrgRole::Auditor => "auditor",
            OrgRole::ServiceAccount => "service_account",
        }
    }
    /// Parse the database representation (`developer` is an alias of `member`).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "owner" => OrgRole::Owner,
            "admin" => OrgRole::Admin,
            "team_admin" => OrgRole::TeamAdmin,
            "member" | "developer" => OrgRole::Developer,
            "viewer" => OrgRole::Viewer,
            "auditor" => OrgRole::Auditor,
            "service_account" => OrgRole::ServiceAccount,
            _ => return None,
        })
    }
    /// Relative privilege, only for choosing the best of several rule-granted roles.
    /// Not a hierarchy: authorization always goes through the [`matrix`].
    pub fn rank(self) -> u8 {
        match self {
            OrgRole::Owner => 6,
            OrgRole::Admin => 5,
            OrgRole::TeamAdmin => 4,
            OrgRole::Developer => 3,
            OrgRole::ServiceAccount => 2,
            OrgRole::Viewer => 1,
            OrgRole::Auditor => 0,
        }
    }
}

/// Workspace-level role granted to a user or team.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum WsRole {
    /// Read-only.
    Viewer,
    /// Read and write.
    Editor,
    /// Manage the workspace and its grants. Only honoured when granted to a *team*
    /// and held by a `team_admin` member of that team; never granted to users.
    Admin,
}

impl WsRole {
    /// Database / wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            WsRole::Admin => "admin",
            WsRole::Editor => "editor",
            WsRole::Viewer => "viewer",
        }
    }
    /// Parse the database representation.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(WsRole::Admin),
            "editor" => Some(WsRole::Editor),
            "viewer" => Some(WsRole::Viewer),
            _ => None,
        }
    }
    /// The access level this grant confers.
    pub fn level(self) -> Level {
        match self {
            WsRole::Viewer => Level::Read,
            WsRole::Editor => Level::Write,
            WsRole::Admin => Level::Admin,
        }
    }
}

/// Effective access to a workspace (or a restricted resource).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// No access (invisible).
    None,
    /// Read.
    Read,
    /// Read, write and run.
    Write,
    /// Manage the workspace and its grants.
    Admin,
}

impl Level {
    /// The workspace role corresponding to this level, if any.
    pub fn as_ws_role(self) -> Option<WsRole> {
        match self {
            Level::None => None,
            Level::Read => Some(WsRole::Viewer),
            Level::Write => Some(WsRole::Editor),
            Level::Admin => Some(WsRole::Admin),
        }
    }
}

/// Resource kinds that can carry per-resource grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantKind {
    /// A collection inside a workspace.
    Collection,
    /// An environment inside a workspace.
    Environment,
    /// A secret inside a workspace.
    Secret,
    /// An org-level runner.
    Runner,
}

impl GrantKind {
    /// Database / path representation.
    pub fn as_str(self) -> &'static str {
        match self {
            GrantKind::Collection => "collection",
            GrantKind::Environment => "environment",
            GrantKind::Secret => "secret",
            GrantKind::Runner => "runner",
        }
    }
    /// Parse the path representation.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "collection" => GrantKind::Collection,
            "environment" => GrantKind::Environment,
            "secret" => GrantKind::Secret,
            "runner" => GrantKind::Runner,
            _ => return None,
        })
    }
}

/// The thing an action is performed on. The org id is **always** taken from the URL
/// path by the handler and checked against the principal; ids of resources inside a
/// workspace carry that workspace id, which is verified to belong to the org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceRef {
    /// The org itself (members, settings, audit, ...).
    Org {
        /// Org id from the path.
        org: Uuid,
    },
    /// A team.
    Team {
        /// Org id from the path.
        org: Uuid,
        /// Team id.
        team: Uuid,
    },
    /// A workspace.
    Workspace {
        /// Org id from the path.
        org: Uuid,
        /// Workspace id.
        ws: Uuid,
    },
    /// A collection in a workspace.
    Collection {
        /// Org id from the path.
        org: Uuid,
        /// Containing workspace.
        ws: Uuid,
        /// Collection id.
        id: Uuid,
    },
    /// An environment in a workspace.
    Environment {
        /// Org id from the path.
        org: Uuid,
        /// Containing workspace.
        ws: Uuid,
        /// Environment id.
        id: Uuid,
    },
    /// A secret in a workspace.
    Secret {
        /// Org id from the path.
        org: Uuid,
        /// Containing workspace.
        ws: Uuid,
        /// Secret id.
        id: Uuid,
    },
    /// An org-level runner.
    Runner {
        /// Org id from the path.
        org: Uuid,
        /// Runner id.
        id: Uuid,
    },
}

impl ResourceRef {
    /// The org itself.
    pub fn org(org: Uuid) -> Self {
        ResourceRef::Org { org }
    }
    /// A team of the org.
    pub fn team(org: Uuid, team: Uuid) -> Self {
        ResourceRef::Team { org, team }
    }
    /// A workspace of the org.
    pub fn workspace(org: Uuid, ws: Uuid) -> Self {
        ResourceRef::Workspace { org, ws }
    }
    /// A grantable resource: workspace-scoped kinds need `ws`, runners ignore it.
    pub fn grantable(kind: GrantKind, org: Uuid, ws: Option<Uuid>, id: Uuid) -> Option<Self> {
        Some(match (kind, ws) {
            (GrantKind::Collection, Some(ws)) => ResourceRef::Collection { org, ws, id },
            (GrantKind::Environment, Some(ws)) => ResourceRef::Environment { org, ws, id },
            (GrantKind::Secret, Some(ws)) => ResourceRef::Secret { org, ws, id },
            (GrantKind::Runner, _) => ResourceRef::Runner { org, id },
            _ => return None,
        })
    }
    /// The org id the caller named.
    pub fn org_id(&self) -> Uuid {
        match *self {
            ResourceRef::Org { org }
            | ResourceRef::Team { org, .. }
            | ResourceRef::Workspace { org, .. }
            | ResourceRef::Collection { org, .. }
            | ResourceRef::Environment { org, .. }
            | ResourceRef::Secret { org, .. }
            | ResourceRef::Runner { org, .. } => org,
        }
    }
    /// The workspace this resource lives in (or is), if any.
    pub fn workspace_id(&self) -> Option<Uuid> {
        match *self {
            ResourceRef::Workspace { ws, .. }
            | ResourceRef::Collection { ws, .. }
            | ResourceRef::Environment { ws, .. }
            | ResourceRef::Secret { ws, .. } => Some(ws),
            _ => None,
        }
    }
    /// Kind and id used to look up per-resource grants, if this kind has them.
    pub fn grant_key(&self) -> Option<(GrantKind, Uuid)> {
        match *self {
            ResourceRef::Collection { id, .. } => Some((GrantKind::Collection, id)),
            ResourceRef::Environment { id, .. } => Some((GrantKind::Environment, id)),
            ResourceRef::Secret { id, .. } => Some((GrantKind::Secret, id)),
            ResourceRef::Runner { id, .. } => Some((GrantKind::Runner, id)),
            _ => None,
        }
    }
}

/// Capability level of an API token (sessions have full user capability).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Read-only operations.
    Read,
    /// Read plus writes and runs.
    Write,
    /// Everything the user may do.
    Admin,
}

impl Scope {
    /// Database / wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }
    /// Parse the database representation.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Scope::Read),
            "write" => Some(Scope::Write),
            "admin" => Some(Scope::Admin),
            _ => None,
        }
    }
}

/// Outcome of the pure policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Permitted.
    Allow,
    /// Refused, and the caller must not learn the resource exists (404).
    Hidden,
    /// Refused (403).
    Deny,
}

/// The pure policy: may `role`, holding `level` on the target, perform `action`?
/// Never more permissive than the matrix.
pub fn decide(role: OrgRole, action: Action, level: Level) -> Decision {
    if !matrix::allows(role, action) {
        return Decision::Deny;
    }
    let need = action.level();
    if level >= need {
        Decision::Allow
    } else if level == Level::None {
        Decision::Hidden
    } else {
        Decision::Deny
    }
}

/// Effective workspace level from the user's grants. `direct` and `via_team` are the
/// highest roles held directly and through teams. Grants can only narrow the org role:
/// viewers and auditors stay read-only, developers and service accounts top out at
/// write, and only a `team_admin` honours a team-held workspace `admin` grant.
pub fn workspace_level(role: OrgRole, direct: Option<WsRole>, via_team: Option<WsRole>) -> Level {
    let lvl = |r: Option<WsRole>| r.map_or(Level::None, WsRole::level);
    match role {
        OrgRole::Owner | OrgRole::Admin => Level::Admin,
        OrgRole::Viewer | OrgRole::Auditor => Level::Read,
        OrgRole::TeamAdmin => lvl(direct).min(Level::Write).max(lvl(via_team)),
        OrgRole::Developer | OrgRole::ServiceAccount => {
            lvl(direct).max(lvl(via_team)).min(Level::Write)
        }
    }
}

/// Apply per-resource grants: a resource with any grant is *restricted*, and for
/// everyone but owners, admins and auditors (metadata) the level becomes the lesser of
/// the base level and the caller's own grant (none = no access). Never raises `base`.
pub fn narrow(role: OrgRole, base: Level, restricted: bool, mine: Level) -> Level {
    if !restricted || matches!(role, OrgRole::Owner | OrgRole::Admin | OrgRole::Auditor) {
        base
    } else {
        base.min(mine)
    }
}

/// Default level on org-level resources such as runners (before restriction).
pub fn org_default_level(role: OrgRole) -> Level {
    match role {
        OrgRole::Owner | OrgRole::Admin => Level::Admin,
        OrgRole::Viewer | OrgRole::Auditor => Level::Read,
        _ => Level::Write,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(role: OrgRole, action: Action) -> bool {
        matrix::allows(role, action)
    }

    #[test]
    fn matrix_is_complete_and_unique() {
        assert_eq!(MATRIX.len(), ALL_ACTIONS.len());
        for a in ALL_ACTIONS {
            assert_eq!(MATRIX.iter().filter(|(x, _)| *x == a).count(), 1, "{a:?}");
        }
        // Every action is classified (exhaustive match: adding a variant breaks the build).
        for a in ALL_ACTIONS {
            let _ = (a.required_scope(), a.level());
            match a {
                Action::OrgRead
                | Action::OrgUpdate
                | Action::OidcManage
                | Action::MemberRead
                | Action::MemberManage
                | Action::TeamRead
                | Action::TeamManage
                | Action::TeamMemberManage
                | Action::WorkspaceCreate
                | Action::WorkspaceRead
                | Action::WorkspaceWrite
                | Action::WorkspaceManage
                | Action::WorkspaceDelete
                | Action::AuditRead
                | Action::CollectionRead
                | Action::CollectionWrite
                | Action::CollectionRun
                | Action::EnvironmentRead
                | Action::EnvironmentWrite
                | Action::SecretRead
                | Action::SecretWrite
                | Action::SecretUse
                | Action::RunnerRead
                | Action::RunnerUse
                | Action::RunnerManage
                | Action::GrantManage => {}
            }
        }
    }

    #[test]
    fn owner_can_do_everything_and_only_owner_configures_the_org() {
        for a in ALL_ACTIONS {
            assert!(r(OrgRole::Owner, a), "{a:?}");
        }
        for role in ALL_ROLES {
            assert_eq!(
                r(role, Action::OrgUpdate),
                role == OrgRole::Owner,
                "{role:?}"
            );
            assert_eq!(r(role, Action::OidcManage), role == OrgRole::Owner);
        }
    }

    #[test]
    fn viewer_reads_but_never_runs_or_edits() {
        use Action::*;
        for a in ALL_ACTIONS {
            let writes = matches!(
                a,
                WorkspaceWrite
                    | CollectionWrite
                    | CollectionRun
                    | EnvironmentWrite
                    | SecretWrite
                    | SecretUse
                    | RunnerUse
                    | RunnerManage
                    | GrantManage
                    | MemberManage
                    | TeamManage
                    | TeamMemberManage
                    | WorkspaceManage
                    | WorkspaceDelete
                    | WorkspaceCreate
                    | OrgUpdate
                    | OidcManage
                    | AuditRead
            );
            if writes {
                assert!(!r(OrgRole::Viewer, a), "{a:?}");
            }
        }
        assert!(r(OrgRole::Viewer, CollectionRead));
        assert!(r(OrgRole::Viewer, EnvironmentRead));
        assert!(!r(OrgRole::Viewer, SecretUse));
    }

    #[test]
    fn auditor_reads_audit_and_metadata_only() {
        use Action::*;
        let allowed: Vec<Action> = ALL_ACTIONS
            .into_iter()
            .filter(|a| r(OrgRole::Auditor, *a))
            .collect();
        for a in &allowed {
            assert!(
                matches!(
                    a,
                    OrgRead
                        | MemberRead
                        | TeamRead
                        | WorkspaceRead
                        | AuditRead
                        | SecretRead
                        | RunnerRead
                ),
                "{a:?}"
            );
        }
        assert!(allowed.contains(&AuditRead));
        for a in [CollectionRead, EnvironmentRead, SecretUse, CollectionRun] {
            assert!(!r(OrgRole::Auditor, a), "{a:?}");
        }
    }

    #[test]
    fn service_account_has_no_management_and_no_secret_writes() {
        use Action::*;
        for a in [
            MemberRead,
            MemberManage,
            TeamRead,
            TeamManage,
            TeamMemberManage,
            WorkspaceCreate,
            WorkspaceManage,
            WorkspaceDelete,
            AuditRead,
            SecretRead,
            SecretWrite,
            RunnerManage,
            GrantManage,
            OrgUpdate,
            OidcManage,
        ] {
            assert!(!r(OrgRole::ServiceAccount, a), "{a:?}");
        }
        assert!(r(OrgRole::ServiceAccount, CollectionRun));
        assert!(r(OrgRole::ServiceAccount, SecretUse));
    }

    #[test]
    fn deny_by_default_for_unknown_rows() {
        // A role missing from a row is denied: compare against an independent expectation.
        let admin_only = [
            Action::MemberManage,
            Action::TeamManage,
            Action::RunnerManage,
        ];
        for a in admin_only {
            for role in ALL_ROLES {
                let want = matches!(role, OrgRole::Owner | OrgRole::Admin);
                assert_eq!(r(role, a), want, "{role:?} {a:?}");
            }
        }
    }

    #[test]
    fn grants_never_exceed_the_matrix() {
        // For every role/action/level combination, Allow implies the matrix allows it.
        for role in ALL_ROLES {
            for a in ALL_ACTIONS {
                for level in [Level::None, Level::Read, Level::Write, Level::Admin] {
                    if decide(role, a, level) == Decision::Allow {
                        assert!(r(role, a), "{role:?} {a:?} {level:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn workspace_level_only_narrows_the_org_role() {
        use WsRole::*;
        let grants = [None, Some(Viewer), Some(Editor), Some(Admin)];
        for role in ALL_ROLES {
            for d in grants {
                for t in grants {
                    let lvl = workspace_level(role, d, t);
                    match role {
                        OrgRole::Viewer | OrgRole::Auditor => assert_eq!(lvl, Level::Read),
                        OrgRole::Owner | OrgRole::Admin => assert_eq!(lvl, Level::Admin),
                        OrgRole::Developer | OrgRole::ServiceAccount => {
                            assert!(lvl <= Level::Write, "{role:?} {d:?} {t:?}")
                        }
                        OrgRole::TeamAdmin => {
                            if lvl == Level::Admin {
                                assert_eq!(t, Some(Admin), "admin only via a team grant");
                            }
                        }
                    }
                }
            }
        }
        // Explicit elevation: only team_admin, only through a team.
        assert_eq!(
            workspace_level(OrgRole::TeamAdmin, None, Some(Admin)),
            Level::Admin
        );
        assert_eq!(
            workspace_level(OrgRole::TeamAdmin, Some(Admin), None),
            Level::Write
        );
        assert_eq!(
            workspace_level(OrgRole::Developer, None, Some(Admin)),
            Level::Write
        );
    }

    #[test]
    fn viewer_with_editor_grant_stays_read_only() {
        let lvl = workspace_level(OrgRole::Viewer, None, Some(WsRole::Editor));
        assert_eq!(
            decide(OrgRole::Viewer, Action::CollectionRead, lvl),
            Decision::Allow
        );
        assert_eq!(
            decide(OrgRole::Viewer, Action::WorkspaceWrite, lvl),
            Decision::Deny
        );
        assert_eq!(
            decide(OrgRole::Viewer, Action::CollectionRun, lvl),
            Decision::Deny
        );
    }

    #[test]
    fn developer_levels() {
        let none = workspace_level(OrgRole::Developer, None, None);
        assert_eq!(
            decide(OrgRole::Developer, Action::WorkspaceRead, none),
            Decision::Hidden
        );
        let v = workspace_level(OrgRole::Developer, Some(WsRole::Viewer), None);
        assert_eq!(
            decide(OrgRole::Developer, Action::CollectionRead, v),
            Decision::Allow
        );
        assert_eq!(
            decide(OrgRole::Developer, Action::CollectionWrite, v),
            Decision::Deny
        );
        let e = workspace_level(OrgRole::Developer, Some(WsRole::Editor), None);
        assert_eq!(
            decide(OrgRole::Developer, Action::CollectionRun, e),
            Decision::Allow
        );
        assert_eq!(
            decide(OrgRole::Developer, Action::WorkspaceManage, e),
            Decision::Deny
        );
        assert_eq!(
            decide(OrgRole::Developer, Action::GrantManage, e),
            Decision::Deny
        );
    }

    #[test]
    fn team_admin_elevation_is_scoped_to_the_granted_workspace() {
        let elevated = workspace_level(OrgRole::TeamAdmin, None, Some(WsRole::Admin));
        assert_eq!(
            decide(OrgRole::TeamAdmin, Action::GrantManage, elevated),
            Decision::Allow
        );
        assert_eq!(
            decide(OrgRole::TeamAdmin, Action::WorkspaceManage, elevated),
            Decision::Allow
        );
        // Deleting a workspace is never delegable.
        assert_eq!(
            decide(OrgRole::TeamAdmin, Action::WorkspaceDelete, elevated),
            Decision::Deny
        );
        let other = workspace_level(OrgRole::TeamAdmin, None, Some(WsRole::Editor));
        assert_eq!(
            decide(OrgRole::TeamAdmin, Action::GrantManage, other),
            Decision::Deny
        );
        let unrelated = workspace_level(OrgRole::TeamAdmin, None, None);
        assert_eq!(
            decide(OrgRole::TeamAdmin, Action::WorkspaceRead, unrelated),
            Decision::Hidden
        );
    }

    #[test]
    fn resource_grants_only_narrow() {
        for role in ALL_ROLES {
            for base in [Level::None, Level::Read, Level::Write, Level::Admin] {
                for mine in [Level::None, Level::Read, Level::Write, Level::Admin] {
                    for restricted in [false, true] {
                        assert!(narrow(role, base, restricted, mine) <= base);
                    }
                }
            }
        }
        // A restricted resource hides from a developer without a grant...
        assert_eq!(
            narrow(OrgRole::Developer, Level::Write, true, Level::None),
            Level::None
        );
        // ...and a viewer grant caps an editor at read.
        assert_eq!(
            narrow(OrgRole::Developer, Level::Write, true, Level::Read),
            Level::Read
        );
        // Admins are never locked out.
        assert_eq!(
            narrow(OrgRole::Admin, Level::Admin, true, Level::None),
            Level::Admin
        );
        // An editor grant cannot lift a viewer above read.
        assert_eq!(
            narrow(OrgRole::Viewer, Level::Read, true, Level::Write),
            Level::Read
        );
    }

    #[test]
    fn token_scopes() {
        for action in ALL_ACTIONS {
            assert!(scope_allows(Scope::Admin, action));
            let need = action.required_scope();
            assert_eq!(scope_allows(Scope::Read, action), need == Scope::Read);
            assert_eq!(scope_allows(Scope::Write, action), need <= Scope::Write);
        }
        assert!(!scope_allows(Scope::Write, Action::AuditRead));
        assert!(!scope_allows(Scope::Read, Action::WorkspaceCreate));
        assert!(!scope_allows(Scope::Read, Action::CollectionRun));
        assert!(scope_allows(Scope::Write, Action::SecretUse));
    }

    #[test]
    fn role_roundtrip_and_legacy_alias() {
        for role in ALL_ROLES {
            assert_eq!(OrgRole::parse(role.as_str()), Some(role));
            let j = serde_json::to_string(&role).unwrap();
            assert_eq!(serde_json::from_str::<OrgRole>(&j).unwrap(), role);
        }
        assert_eq!(OrgRole::parse("developer"), Some(OrgRole::Developer));
        assert_eq!(
            serde_json::from_str::<OrgRole>("\"developer\"").unwrap(),
            OrgRole::Developer
        );
        assert_eq!(OrgRole::Developer.as_str(), "member");
        assert_eq!(OrgRole::parse("root"), None);
        assert_eq!(WsRole::parse("admin"), Some(WsRole::Admin));
        assert_eq!(Scope::parse("write"), Some(Scope::Write));
    }

    #[test]
    fn resource_ref_helpers() {
        let (o, w, i) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let c = ResourceRef::grantable(GrantKind::Collection, o, Some(w), i).unwrap();
        assert_eq!(c.org_id(), o);
        assert_eq!(c.workspace_id(), Some(w));
        assert_eq!(c.grant_key(), Some((GrantKind::Collection, i)));
        assert!(ResourceRef::grantable(GrantKind::Secret, o, None, i).is_none());
        assert_eq!(ResourceRef::org(o).workspace_id(), None);
    }
}
