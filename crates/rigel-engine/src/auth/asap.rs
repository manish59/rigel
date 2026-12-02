//! Atlassian ASAP tokens. See `docs/tasks/auth-batch3.md`.

use rigel_model::AsapAuth;

use super::AuthError;
use crate::http::PreparedRequest;

/// Sign a short-lived JWT and send it as a Bearer token.
pub fn apply(_cfg: &AsapAuth, _req: &mut PreparedRequest) -> Result<(), AuthError> {
    Err(AuthError::Unimplemented("ASAP"))
}
