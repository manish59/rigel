//! OAuth 2.0 client-credentials and password grants with token caching.
//!
//! SPEC: docs/tasks/auth-oauth2.md

use rigel_model::OAuth2Auth;

use super::{AuthContext, AuthError};
use crate::http::PreparedRequest;

/// Ensure a valid access token (from cache or the token endpoint) and add
/// `Authorization: Bearer <token>` unless the request already has an
/// `Authorization` header.
pub async fn apply(
    cfg: &OAuth2Auth,
    req: &mut PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<(), AuthError> {
    let _ = (cfg, req, ctx);
    Err(AuthError::Unimplemented("oauth2"))
}

/// On a 401: drop the cached token, fetch a fresh one and return the
/// request with the new token, once.
pub async fn challenge(
    cfg: &OAuth2Auth,
    req: &PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<Option<PreparedRequest>, AuthError> {
    let _ = (cfg, req, ctx);
    Err(AuthError::Unimplemented("oauth2"))
}
