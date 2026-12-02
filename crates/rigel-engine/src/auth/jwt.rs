//! JWT bearer tokens signed per request (HS256/384/512).
//!
//! SPEC: docs/tasks/auth-jwt.md

use rigel_model::JwtAuth;

use super::AuthError;
use crate::http::PreparedRequest;

pub fn apply(cfg: &JwtAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    let _ = (cfg, req);
    Err(AuthError::Unimplemented("jwt"))
}

/// Build the compact JWS `header.payload.signature` for `cfg`.
pub fn encode(cfg: &JwtAuth) -> Result<String, AuthError> {
    let _ = cfg;
    Err(AuthError::Unimplemented("jwt"))
}
