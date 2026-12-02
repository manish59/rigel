//! HTTP Digest access authentication (RFC 7616, plus RFC 2617 compatibility).
//!
//! SPEC: docs/tasks/auth-digest.md

use rigel_model::DigestAuth;

use super::AuthError;
use crate::http::{HttpResponse, PreparedRequest};

/// Given a 401 response, build the retried request carrying an
/// `Authorization: Digest ...` header. Return `Ok(None)` when the response
/// has no Digest challenge.
pub fn challenge(
    cfg: &DigestAuth,
    req: &PreparedRequest,
    resp: &HttpResponse,
) -> Result<Option<PreparedRequest>, AuthError> {
    let _ = (cfg, req, resp);
    Err(AuthError::Unimplemented("digest"))
}
