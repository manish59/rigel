//! OpenAPI document served at `/api/v1/openapi.json`.

use axum::Json;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::{audit, auth, jobs, oidc, orgs, providers, rbac};

struct Security;

impl Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let c = openapi.components.get_or_insert_with(Default::default);
        c.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("rgl_ token")
                    .build(),
            ),
        );
        c.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("rigel_session"))),
        );
    }
}

/// The API description.
#[derive(OpenApi)]
#[openapi(
    info(title = "Rigel Team Server", version = "0.1.0",
        description = "Orgs, RBAC, tokens, OIDC SSO and a tamper-evident audit log. Cookie sessions must send X-CSRF-Token on mutating requests."),
    paths(
        auth::signup, providers::providers, providers::login, providers::connect, providers::callback, providers::list_identities, providers::unlink_identity, providers::github_token, providers::list_rules, providers::create_rule, providers::delete_rule, providers::sync_rules, auth::login, auth::logout, auth::me, auth::create_token, auth::list_tokens, auth::revoke_token,
        oidc::login, oidc::connect, oidc::callback, oidc::get_config, oidc::put_config, oidc::delete_config,
        orgs::create_org, orgs::list_orgs, orgs::get_org, orgs::update_org,
        orgs::list_members, orgs::add_member, orgs::list_invitations, orgs::revoke_invitation, orgs::my_invitations, orgs::accept_invitation, orgs::decline_invitation, orgs::leave_org, orgs::list_domains, orgs::add_domain, orgs::verify_domain, orgs::delete_domain, orgs::set_member_role, orgs::remove_member,
        orgs::list_teams, orgs::create_team, orgs::delete_team, orgs::add_team_member, orgs::remove_team_member,
        orgs::list_workspaces, orgs::create_workspace, orgs::get_workspace, orgs::update_workspace, orgs::delete_workspace,
        orgs::grant_workspace_user, orgs::revoke_workspace_user, orgs::grant_workspace_team, orgs::revoke_workspace_team,
        orgs::list_audit, orgs::verify_audit, orgs::export_audit,
        rbac::grants::list_resource_grants, rbac::grants::put_resource_grant, rbac::grants::delete_resource_grant,
        rbac::grants::list_runner_grants, rbac::grants::put_runner_grant, rbac::grants::delete_runner_grant,
        jobs::api::create_runner_token, jobs::api::list_runners, jobs::api::update_runner, jobs::api::revoke_runner,
        jobs::api::get_settings, jobs::api::put_settings, jobs::api::put_runner_trust,
        jobs::api::list_secrets, jobs::api::put_secret, jobs::api::delete_secret,
        jobs::api::upload_snapshot, jobs::api::submit_job, jobs::api::list_jobs, jobs::api::get_job,
        jobs::api::cancel_job, jobs::api::job_logs, jobs::api::list_artifacts, jobs::api::download_artifact,
        jobs::api::list_schedules, jobs::api::create_schedule, jobs::api::delete_schedule,
    ),
    components(schemas(
        auth::SignupReq, auth::UserOut, auth::LoginReq, auth::LoginResp, auth::MeResp, auth::MyOrg,
        auth::CreateTokenReq, auth::TokenOut, auth::CreatedToken,
        providers::ProvidersOut, providers::ConnectOut, providers::IdentityOut, providers::GithubTokenReq, providers::RuleOut, providers::RuleReq, providers::SyncOut, oidc::PutOidcReq, oidc::OidcOut, oidc::ConnectOut, orgs::InviteOut, orgs::MyInvitation, orgs::AcceptReq, orgs::DomainOut, orgs::AddDomainReq,
        orgs::OrgOut, orgs::CreateOrgReq, orgs::UpdateOrgReq, orgs::MemberOut, orgs::AddMemberReq, orgs::SetRoleReq,
        orgs::TeamOut, orgs::NameReq, orgs::WorkspaceOut, orgs::CreateWorkspaceReq, orgs::UpdateWorkspaceReq, orgs::GrantReq,
        audit::AuditRecord, audit::VerifyResult, rbac::OrgRole, rbac::WsRole, rbac::Scope, rbac::grants::GrantOut, rbac::grants::GranteeKind, rbac::grants::ResourceGrantReq,
        jobs::JobOptions, jobs::JobTemplate, jobs::api::RunnerTokenReq, jobs::api::RunnerTokenOut, jobs::api::RunnerOut,
        jobs::api::UpdateRunnerReq, jobs::api::SettingsBody, jobs::api::RunnerTrustBody, jobs::api::SecretBody,
        jobs::api::SnapshotOut, jobs::api::SubmitJobReq, jobs::api::JobOut, jobs::api::LogLine, jobs::api::ArtifactOut,
        jobs::api::CreateScheduleReq, jobs::api::ScheduleOut,
    )),
    modifiers(&Security)
)]
pub struct ApiDoc;

/// Serve the OpenAPI document.
pub async fn serve() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_lists_key_paths() {
        let v = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let paths = v["paths"].as_object().unwrap();
        for p in [
            "/api/v1/auth/login",
            "/api/v1/tokens",
            "/api/v1/orgs/{org_id}/audit/verify",
            "/api/v1/orgs/{org_id}/workspaces/{ws_id}",
            "/api/v1/auth/oidc/callback",
        ] {
            assert!(paths.contains_key(p), "missing {p}");
        }
        assert!(v["components"]["securitySchemes"]["bearer"].is_object());
    }
}
