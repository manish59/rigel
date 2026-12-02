//! Lane S2, identity: SAML 2.0 SP, SCIM 2.0, org groups, service accounts and OIDC presets.
//!
//! Everything here is org scoped and authorized on the server. See `SECURITY.md` for the
//! threat model; the SAML specifics are documented at the top of [`saml`] and [`xmldsig`].

use axum::Router;
use axum::routing::{delete, get, post, put};

use crate::app::Shared;

pub mod groups;
pub mod oidc_presets;
pub mod saml;
pub mod scim;
pub mod service_accounts;
pub mod xmldsig;

pub use groups::{GroupRef, effective_org_role, groups_of};

/// Routes served under `/api/v1` (merged into the audited API router).
pub fn api_routes() -> Router<Shared> {
    Router::new()
        // SAML
        .route("/saml/{org_slug}/metadata", get(saml::metadata))
        .route("/saml/{org_slug}/login", get(saml::login))
        .route("/saml/{org_slug}/acs", post(saml::acs))
        .route(
            "/orgs/{org_id}/saml",
            get(saml::get_config)
                .put(saml::put_config)
                .delete(saml::delete_config),
        )
        // SCIM administration
        .route(
            "/orgs/{org_id}/scim",
            get(scim::get_config).put(scim::put_config),
        )
        .route(
            "/orgs/{org_id}/scim/tokens",
            get(scim::list_tokens).post(scim::create_token),
        )
        .route(
            "/orgs/{org_id}/scim/tokens/{id}",
            delete(scim::revoke_token),
        )
        // Groups
        .route(
            "/orgs/{org_id}/groups",
            get(groups::list).post(groups::create),
        )
        .route(
            "/orgs/{org_id}/groups/{group_id}",
            get(groups::get).patch(groups::patch).delete(groups::delete),
        )
        .route(
            "/orgs/{org_id}/groups/{group_id}/members/{user_id}",
            put(groups::add_member).delete(groups::remove_member),
        )
        .route(
            "/orgs/{org_id}/group-mappings",
            get(groups::list_mappings).post(groups::create_mapping),
        )
        .route(
            "/orgs/{org_id}/group-mappings/{id}",
            delete(groups::delete_mapping),
        )
        // Service accounts
        .route(
            "/orgs/{org_id}/service-accounts",
            get(service_accounts::list).post(service_accounts::create),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{id}",
            axum::routing::patch(service_accounts::patch).delete(service_accounts::delete),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{id}/tokens",
            get(service_accounts::list_tokens).post(service_accounts::create_token),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{id}/tokens/{token_id}",
            delete(service_accounts::revoke_token),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{id}/tokens/{token_id}/rotate",
            post(service_accounts::rotate_token),
        )
        // OIDC presets
        .route("/oidc/presets", get(oidc_presets::list_presets))
        .route("/orgs/{org_id}/oidc/preset", put(oidc_presets::apply))
}

/// Routes served under `/scim/v2` (bearer-token authenticated, one org per token).
pub fn scim_routes() -> Router<Shared> {
    Router::new()
        .route("/ServiceProviderConfig", get(scim::service_provider_config))
        .route("/Users", get(scim::list_users).post(scim::create_user))
        .route(
            "/Users/{id}",
            get(scim::get_user)
                .put(scim::replace_user)
                .patch(scim::patch_user)
                .delete(scim::delete_user),
        )
        .route("/Groups", get(scim::list_groups).post(scim::create_group))
        .route(
            "/Groups/{id}",
            get(scim::get_group)
                .put(scim::replace_group)
                .patch(scim::patch_group)
                .delete(scim::delete_group),
        )
}
