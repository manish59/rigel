//! Role-based access control: a single pure policy function plus its table test.

use serde::{Deserialize, Serialize};

/// Organization-level role.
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
pub enum OrgRole {
    /// Read-only access to the org and all its workspaces.
    Viewer,
    /// Can create workspaces; sees only workspaces granted to them.
    Member,
    /// Manages members, teams, workspaces and reads the audit log.
    Admin,
    /// Everything, including SSO configuration and org settings.
    Owner,
}

impl OrgRole {
    /// Database / wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            OrgRole::Owner => "owner",
            OrgRole::Admin => "admin",
            OrgRole::Member => "member",
            OrgRole::Viewer => "viewer",
        }
    }
    /// Parse the database representation.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "owner" => OrgRole::Owner,
            "admin" => OrgRole::Admin,
            "member" => OrgRole::Member,
            "viewer" => OrgRole::Viewer,
            _ => return None,
        })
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
}

impl WsRole {
    /// Database / wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            WsRole::Editor => "editor",
            WsRole::Viewer => "viewer",
        }
    }
    /// Parse the database representation.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "editor" => Some(WsRole::Editor),
            "viewer" => Some(WsRole::Viewer),
            _ => None,
        }
    }
}

/// Everything a caller can ask to do inside an org.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Read org metadata.
    OrgRead,
    /// Change org settings (name, domains, enforce SSO).
    OrgUpdate,
    /// Configure the org's OIDC identity provider.
    OidcManage,
    /// List members.
    MemberRead,
    /// Add, change or remove members.
    MemberManage,
    /// List teams.
    TeamRead,
    /// Create or delete teams and edit their membership.
    TeamManage,
    /// Create a workspace.
    WorkspaceCreate,
    /// Read a workspace.
    WorkspaceRead,
    /// Write to a workspace's content metadata.
    WorkspaceWrite,
    /// Delete or reconfigure a workspace and its grants.
    WorkspaceManage,
    /// Read, verify and export the audit log.
    AuditRead,
}

/// All actions, for exhaustive tests.
pub const ALL_ACTIONS: [Action; 12] = [
    Action::OrgRead,
    Action::OrgUpdate,
    Action::OidcManage,
    Action::MemberRead,
    Action::MemberManage,
    Action::TeamRead,
    Action::TeamManage,
    Action::WorkspaceCreate,
    Action::WorkspaceRead,
    Action::WorkspaceWrite,
    Action::WorkspaceManage,
    Action::AuditRead,
];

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
    /// Read plus workspace writes.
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

impl Action {
    /// Minimum token scope required to perform this action.
    pub fn required_scope(self) -> Scope {
        use Action::*;
        match self {
            OrgRead | MemberRead | TeamRead | WorkspaceRead => Scope::Read,
            WorkspaceCreate | WorkspaceWrite => Scope::Write,
            OrgUpdate | OidcManage | MemberManage | TeamManage | WorkspaceManage | AuditRead => {
                Scope::Admin
            }
        }
    }
}

/// The policy: may a caller with `org_role` (and `ws_role`, the effective grant on
/// the target workspace, if any) perform `action`?
pub fn allowed(org_role: OrgRole, ws_role: Option<WsRole>, action: Action) -> bool {
    use Action::*;
    use OrgRole::*;
    match action {
        OrgRead | MemberRead | TeamRead => true,
        OrgUpdate | OidcManage => org_role == Owner,
        MemberManage | TeamManage | WorkspaceManage | AuditRead => org_role >= Admin,
        WorkspaceCreate => org_role >= Member,
        WorkspaceRead => org_role >= Admin || org_role == Viewer || ws_role.is_some(),
        WorkspaceWrite => org_role >= Admin || ws_role == Some(WsRole::Editor),
    }
}

/// Whether a token of `scope` may perform `action`.
pub fn scope_allows(scope: Scope, action: Action) -> bool {
    scope >= action.required_scope()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROLES: [OrgRole; 4] = [
        OrgRole::Viewer,
        OrgRole::Member,
        OrgRole::Admin,
        OrgRole::Owner,
    ];

    /// Expected matrix: (action, [viewer, member, admin, owner]) with no workspace grant.
    fn expected() -> Vec<(Action, [bool; 4])> {
        use Action::*;
        vec![
            (OrgRead, [true, true, true, true]),
            (OrgUpdate, [false, false, false, true]),
            (OidcManage, [false, false, false, true]),
            (MemberRead, [true, true, true, true]),
            (MemberManage, [false, false, true, true]),
            (TeamRead, [true, true, true, true]),
            (TeamManage, [false, false, true, true]),
            (WorkspaceCreate, [false, true, true, true]),
            (WorkspaceRead, [true, false, true, true]),
            (WorkspaceWrite, [false, false, true, true]),
            (WorkspaceManage, [false, false, true, true]),
            (AuditRead, [false, false, true, true]),
        ]
    }

    #[test]
    fn policy_table_without_workspace_grant() {
        let table = expected();
        assert_eq!(table.len(), ALL_ACTIONS.len());
        for (action, row) in table {
            for (role, want) in ROLES.iter().zip(row) {
                assert_eq!(allowed(*role, None, action), want, "{role:?} {action:?}");
            }
        }
    }

    #[test]
    fn workspace_grants_only_affect_workspace_actions() {
        for role in ROLES {
            for action in ALL_ACTIONS {
                for ws in [WsRole::Viewer, WsRole::Editor] {
                    let with = allowed(role, Some(ws), action);
                    let without = allowed(role, None, action);
                    match action {
                        Action::WorkspaceRead => assert!(with),
                        Action::WorkspaceWrite => {
                            assert_eq!(with, without || ws == WsRole::Editor)
                        }
                        // A grant never escalates to management or org actions.
                        _ => assert_eq!(with, without, "{role:?} {action:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn member_with_viewer_grant_cannot_write() {
        assert!(allowed(
            OrgRole::Member,
            Some(WsRole::Viewer),
            Action::WorkspaceRead
        ));
        assert!(!allowed(
            OrgRole::Member,
            Some(WsRole::Viewer),
            Action::WorkspaceWrite
        ));
        assert!(allowed(
            OrgRole::Member,
            Some(WsRole::Editor),
            Action::WorkspaceWrite
        ));
        assert!(!allowed(
            OrgRole::Member,
            Some(WsRole::Editor),
            Action::WorkspaceManage
        ));
    }

    #[test]
    fn viewer_grant_does_not_make_org_viewer_writer() {
        assert!(!allowed(
            OrgRole::Viewer,
            Some(WsRole::Viewer),
            Action::WorkspaceWrite
        ));
        assert!(allowed(
            OrgRole::Viewer,
            Some(WsRole::Editor),
            Action::WorkspaceWrite
        ));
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
    }

    #[test]
    fn role_roundtrip() {
        for r in ROLES {
            assert_eq!(OrgRole::parse(r.as_str()), Some(r));
        }
        assert_eq!(OrgRole::parse("root"), None);
        assert_eq!(WsRole::parse("editor"), Some(WsRole::Editor));
        assert_eq!(Scope::parse("write"), Some(Scope::Write));
    }
}
