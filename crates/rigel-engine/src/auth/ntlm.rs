//! NTLMv2 challenge-response (MS-NLMP). See `docs/tasks/auth-batch3.md`.

use rigel_model::NtlmAuth;

use super::AuthError;
use crate::http::{HttpResponse, PreparedRequest};

/// Add the NTLM type 1 (negotiate) header.
pub fn apply(_cfg: &NtlmAuth, _req: &mut PreparedRequest) -> Result<(), AuthError> {
    Err(AuthError::Unimplemented("NTLM"))
}

/// On a 401 carrying a type 2 challenge, return the request with a type 3 header.
pub fn challenge(
    _cfg: &NtlmAuth,
    _req: &PreparedRequest,
    _resp: &HttpResponse,
) -> Result<Option<PreparedRequest>, AuthError> {
    Ok(None)
}
