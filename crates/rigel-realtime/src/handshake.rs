//! Resolve `{{variables}}` and auth for a handshake by reusing the HTTP
//! engine's request preparation.

use std::path::Path;

use rigel_engine::http::{prepare, script_view};
use rigel_model::{Auth, KeyValue, Request};
use rigel_script::VariableScopes;

use crate::{RealtimeError, Result};

/// A resolved handshake: final URL and headers (auth applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    /// URL with variables resolved (and query-string API keys appended).
    pub url: String,
    /// Header name/value pairs.
    pub headers: Vec<(String, String)>,
}

/// Resolve variables and header-based auth (basic, bearer, API key) for
/// a connection. Signature-style auth (digest, OAuth, SigV4, ...) is not
/// applied to upgrade requests.
pub async fn resolve(
    url: &str,
    headers: &[KeyValue],
    auth: &Auth,
    vars: &VariableScopes,
) -> Result<Handshake> {
    let mut req = Request::new("realtime", "GET", url);
    req.headers = headers.to_vec();
    req.auth = auth.clone();
    let view = script_view(&req);
    let (prepared, _display) = prepare(&req, &view, auth, vars, Path::new("."), false)
        .await
        .map_err(|e| RealtimeError::Invalid(e.to_string()))?;
    Ok(Handshake {
        url: prepared.url,
        headers: prepared
            .headers
            .into_iter()
            .map(|h| (h.key, h.value))
            .collect(),
    })
}
