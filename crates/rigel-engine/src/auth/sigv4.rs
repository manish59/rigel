//! AWS Signature Version 4 request signing.
//!
//! SPEC: docs/tasks/auth-sigv4.md

use std::time::SystemTime;

use rigel_model::AwsSigV4Auth;

use super::AuthError;
use crate::http::PreparedRequest;

pub fn apply(cfg: &AwsSigV4Auth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    sign(cfg, req, SystemTime::now())
}

/// Sign `req` in place as of `now` (injectable for test vectors).
pub fn sign(
    cfg: &AwsSigV4Auth,
    req: &mut PreparedRequest,
    now: SystemTime,
) -> Result<(), AuthError> {
    let _ = (cfg, req, now);
    Err(AuthError::Unimplemented("aws_sigv4"))
}
