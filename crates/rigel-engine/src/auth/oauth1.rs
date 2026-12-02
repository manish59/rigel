//! OAuth 1.0a signing (RFC 5849). See `docs/tasks/auth-batch3.md`.

use rigel_model::OAuth1Auth;

use super::AuthError;
use crate::http::PreparedRequest;

/// Sign the final request and add the OAuth parameters.
pub fn apply(_cfg: &OAuth1Auth, _req: &mut PreparedRequest) -> Result<(), AuthError> {
    Err(AuthError::Unimplemented("OAuth 1.0"))
}
