//! Akamai EdgeGrid signing. See `docs/tasks/auth-batch3.md`.

use rigel_model::AkamaiAuth;

use super::AuthError;
use crate::http::PreparedRequest;

/// Add the `EG1-HMAC-SHA256` Authorization header.
pub fn apply(_cfg: &AkamaiAuth, _req: &mut PreparedRequest) -> Result<(), AuthError> {
    Err(AuthError::Unimplemented("Akamai EdgeGrid"))
}
