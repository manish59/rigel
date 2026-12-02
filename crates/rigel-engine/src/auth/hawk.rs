//! Hawk request signing. See `docs/tasks/auth-batch3.md`.

use rigel_model::HawkAuth;

use super::AuthError;
use crate::http::PreparedRequest;

/// Add the `Authorization: Hawk …` header.
pub fn apply(_cfg: &HawkAuth, _req: &mut PreparedRequest) -> Result<(), AuthError> {
    Err(AuthError::Unimplemented("Hawk"))
}
