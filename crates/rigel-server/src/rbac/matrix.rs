//! The single permission matrix: actions x org roles, deny by default.
//!
//! Everything else in `rbac` (resource grants, token scopes, team elevation) can only
//! *narrow* what this table allows, never exceed it.

use super::{Level, OrgRole, Scope};

/// Everything a caller can ask to do inside an org.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Read org metadata.
    OrgRead,
    /// Change org settings (name, domains, enforce SSO).
    OrgUpdate,
    /// Configure the org's identity providers and sign-in rules.
    OidcManage,
    /// List members.
    MemberRead,
    /// Add, change or remove members and invitations.
    MemberManage,
    /// List teams.
    TeamRead,
    /// Create or delete teams.
    TeamManage,
    /// Edit the membership of one team (team admins: their own team only).
    TeamMemberManage,
    /// Create a workspace.
    WorkspaceCreate,
    /// Read a workspace's metadata.
    WorkspaceRead,
    /// Write to a workspace's own metadata (description).
    WorkspaceWrite,
    /// Reconfigure a workspace and manage its grants.
    WorkspaceManage,
    /// Delete a workspace (never delegable below org admin).
    WorkspaceDelete,
    /// Read, verify and export the audit log.
    AuditRead,
    /// Read a collection's content.
    CollectionRead,
    /// Create, edit or delete collections.
    CollectionWrite,
    /// Run a collection (locally dispatched or on a runner).
    CollectionRun,
    /// Read an environment's non-secret values.
    EnvironmentRead,
    /// Create, edit or delete environments.
    EnvironmentWrite,
    /// List secret names and metadata (never values).
    SecretRead,
    /// Create, rotate or delete secrets.
    SecretWrite,
    /// Resolve secret values at run time.
    SecretUse,
    /// List runners and their metadata.
    RunnerRead,
    /// Dispatch work to a runner.
    RunnerUse,
    /// Register, reconfigure or remove runners.
    RunnerManage,
    /// Read and edit per-resource grants.
    GrantManage,
}

/// All actions, for exhaustive tests.
pub const ALL_ACTIONS: [Action; 26] = [
    Action::OrgRead,
    Action::OrgUpdate,
    Action::OidcManage,
    Action::MemberRead,
    Action::MemberManage,
    Action::TeamRead,
    Action::TeamManage,
    Action::TeamMemberManage,
    Action::WorkspaceCreate,
    Action::WorkspaceRead,
    Action::WorkspaceWrite,
    Action::WorkspaceManage,
    Action::WorkspaceDelete,
    Action::AuditRead,
    Action::CollectionRead,
    Action::CollectionWrite,
    Action::CollectionRun,
    Action::EnvironmentRead,
    Action::EnvironmentWrite,
    Action::SecretRead,
    Action::SecretWrite,
    Action::SecretUse,
    Action::RunnerRead,
    Action::RunnerUse,
    Action::RunnerManage,
    Action::GrantManage,
];

use OrgRole::{Admin as A, Auditor as U, Developer as D, Owner as O, ServiceAccount as S};
use OrgRole::{TeamAdmin as T, Viewer as V};

/// The matrix. An action missing from this table, or a role missing from its row, is denied.
/// Roles: O owner, A admin, T team_admin, D developer, V viewer, U auditor, S service_account.
/// For T the workspace-scoped rows additionally need a workspace grant (see `Level`), and
/// `GrantManage` / `WorkspaceManage` need an explicit workspace-level admin grant.
pub const MATRIX: &[(Action, &[OrgRole])] = &[
    (Action::OrgRead, &[O, A, T, D, V, U, S]),
    (Action::OrgUpdate, &[O]),
    (Action::OidcManage, &[O]),
    (Action::MemberRead, &[O, A, T, D, V, U]),
    (Action::MemberManage, &[O, A]),
    (Action::TeamRead, &[O, A, T, D, V, U]),
    (Action::TeamManage, &[O, A]),
    (Action::TeamMemberManage, &[O, A, T]),
    (Action::WorkspaceCreate, &[O, A, T, D]),
    (Action::WorkspaceRead, &[O, A, T, D, V, U, S]),
    (Action::WorkspaceWrite, &[O, A, T, D, S]),
    (Action::WorkspaceManage, &[O, A, T]),
    (Action::WorkspaceDelete, &[O, A]),
    (Action::AuditRead, &[O, A, U]),
    (Action::CollectionRead, &[O, A, T, D, V, S]),
    (Action::CollectionWrite, &[O, A, T, D, S]),
    (Action::CollectionRun, &[O, A, T, D, S]),
    (Action::EnvironmentRead, &[O, A, T, D, V, S]),
    (Action::EnvironmentWrite, &[O, A, T, D, S]),
    (Action::SecretRead, &[O, A, T, D, V, U]),
    (Action::SecretWrite, &[O, A, T, D]),
    (Action::SecretUse, &[O, A, T, D, S]),
    (Action::RunnerRead, &[O, A, T, D, V, U, S]),
    (Action::RunnerUse, &[O, A, T, D, S]),
    (Action::RunnerManage, &[O, A]),
    (Action::GrantManage, &[O, A, T]),
];

/// All roles, for exhaustive tests.
pub const ALL_ROLES: [OrgRole; 7] = [
    OrgRole::Owner,
    OrgRole::Admin,
    OrgRole::TeamAdmin,
    OrgRole::Developer,
    OrgRole::Viewer,
    OrgRole::Auditor,
    OrgRole::ServiceAccount,
];

/// Whether the matrix lets `role` perform `action` at all (the org-level ceiling).
pub fn allows(role: OrgRole, action: Action) -> bool {
    MATRIX
        .iter()
        .find(|(a, _)| *a == action)
        .is_some_and(|(_, roles)| roles.contains(&role))
}

/// Roles that see every workspace in the org without needing a grant.
pub fn sees_all_workspaces(role: OrgRole) -> bool {
    matches!(
        role,
        OrgRole::Owner | OrgRole::Admin | OrgRole::Viewer | OrgRole::Auditor
    )
}

impl Action {
    /// Minimum token scope required to perform this action.
    pub fn required_scope(self) -> Scope {
        use Action::*;
        match self {
            OrgRead | MemberRead | TeamRead | WorkspaceRead | CollectionRead | EnvironmentRead
            | SecretRead | RunnerRead => Scope::Read,
            WorkspaceCreate | WorkspaceWrite | CollectionWrite | CollectionRun
            | EnvironmentWrite | SecretWrite | SecretUse | RunnerUse => Scope::Write,
            OrgUpdate | OidcManage | MemberManage | TeamManage | TeamMemberManage
            | WorkspaceManage | WorkspaceDelete | AuditRead | RunnerManage | GrantManage => {
                Scope::Admin
            }
        }
    }

    /// The minimum effective level on the target workspace (or restricted resource),
    /// for actions on workspace-scoped content. `Level::None` for org-level actions.
    pub fn level(self) -> Level {
        use Action::*;
        match self {
            WorkspaceRead | CollectionRead | EnvironmentRead | SecretRead | RunnerRead => {
                Level::Read
            }
            WorkspaceWrite | CollectionWrite | CollectionRun | EnvironmentWrite | SecretWrite
            | SecretUse | RunnerUse => Level::Write,
            WorkspaceManage | GrantManage => Level::Admin,
            OrgRead | OrgUpdate | OidcManage | MemberRead | MemberManage | TeamRead
            | TeamManage | TeamMemberManage | WorkspaceCreate | WorkspaceDelete | AuditRead
            | RunnerManage => Level::None,
        }
    }
}

/// Whether a token of `scope` may perform `action`.
pub fn scope_allows(scope: Scope, action: Action) -> bool {
    scope >= action.required_scope()
}
