//! Pluggable authentication schemes.
//!
//! Basic, Bearer and API key are simple header/query rewrites done in
//! [`crate::http::prepare`]. Schemes that need cryptography, a token
//! endpoint or a challenge-response live in one file each here:
//!
//! | scheme    | file          | hook                                 |
//! |-----------|---------------|--------------------------------------|
//! | Digest    | `digest.rs`   | [`challenge`] (401 → retry once)     |
//! | OAuth 2.0 | `oauth2.rs`   | [`apply`] (fetch + cache token)      |
//! | AWS SigV4 | `sigv4.rs`    | [`apply`] (sign the final request)   |
//! | JWT       | `jwt.rs`      | [`apply`] (sign a token per request) |
//! | OAuth 1.0 | `oauth1.rs`   | [`apply`] (sign the final request)   |
//! | Hawk      | `hawk.rs`     | [`apply`] (sign the final request)   |
//! | Akamai    | `akamai.rs`   | [`apply`] (sign the final request)   |
//! | ASAP      | `asap.rs`     | [`apply`] (sign a token per request) |
//! | NTLM      | `ntlm.rs`     | [`apply`] type 1 + [`challenge`] type 3 |
//!
//! Every config reaching a scheme has already had `{{variables}}`
//! resolved by [`resolve`].

pub mod akamai;
pub mod asap;
pub mod cloud;
pub mod digest;
pub mod hawk;
pub mod jwt;
pub mod ntlm;
pub mod oauth1;
pub mod oauth2;
pub mod pem;
pub mod sigv4;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use rigel_model::Auth;
use rigel_script::VariableScopes;
use thiserror::Error;

use crate::http::{HttpClient, HttpResponse, PreparedRequest};
use crate::vars::interpolate;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    /// The auth configuration is unusable (missing field, bad JSON…).
    #[error("auth config: {0}")]
    Config(String),
    /// Fetching a token from an identity provider failed.
    #[error("auth token: {0}")]
    Token(String),
    #[error("{0} auth is not implemented yet")]
    Unimplemented(&'static str),
}

/// Access tokens cached across requests of one runner, keyed by a string
/// the scheme chooses. `expires: None` means "until invalidated".
#[derive(Debug, Default)]
pub struct TokenCache {
    inner: Mutex<HashMap<String, (String, Option<Instant>)>>,
}

impl TokenCache {
    pub fn get(&self, key: &str) -> Option<String> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key)
            .filter(|(_, exp)| exp.is_none_or(|e| e > Instant::now()))
            .map(|(t, _)| t.clone())
    }

    pub fn put(&self, key: impl Into<String>, token: impl Into<String>, expires: Option<Instant>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.into(), (token.into(), expires));
    }

    pub fn invalidate(&self, key: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

/// What a scheme may use besides its own config.
pub struct AuthContext<'a> {
    pub http: &'a HttpClient,
    pub tokens: &'a TokenCache,
    /// Whether flows that need a human (browser login, device code) may run.
    pub interactive: bool,
}

/// Interpolate `{{variables}}` in every string field of `auth`.
///
/// Walks the serialized form so every current and future scheme is covered.
pub fn resolve(auth: &Auth, vars: &VariableScopes) -> Auth {
    fn walk(v: &mut serde_json::Value, vars: &VariableScopes) {
        match v {
            serde_json::Value::String(s) if s.contains("{{") => *s = interpolate(s, vars),
            serde_json::Value::Array(a) => a.iter_mut().for_each(|x| walk(x, vars)),
            serde_json::Value::Object(o) => o
                .iter_mut()
                .filter(|(k, _)| k.as_str() != "type")
                .for_each(|(_, x)| walk(x, vars)),
            _ => {}
        }
    }
    let Ok(mut v) = serde_json::to_value(auth) else {
        return auth.clone();
    };
    walk(&mut v, vars);
    serde_json::from_value(v).unwrap_or_else(|_| auth.clone())
}

/// Called on every prepared request just before it is sent.
/// `auth` must already be [`resolve`]d.
pub async fn apply(
    auth: &Auth,
    req: &mut PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<(), AuthError> {
    match auth {
        Auth::OAuth2(c) => oauth2::apply(c, req, ctx).await,
        Auth::AwsSigV4(c) => sigv4::apply(c, req),
        Auth::Jwt(c) => jwt::apply(c, req),
        Auth::OAuth1(c) => oauth1::apply(c, req),
        Auth::Hawk(c) => hawk::apply(c, req),
        Auth::Akamai(c) => akamai::apply(c, req),
        Auth::Asap(c) => asap::apply(c, req),
        Auth::Ntlm(c) => ntlm::apply(c, req),
        // Simple schemes are handled in `http::prepare`; Digest waits for a challenge.
        Auth::Inherit
        | Auth::None
        | Auth::Basic { .. }
        | Auth::Bearer { .. }
        | Auth::ApiKey { .. }
        | Auth::Digest(_) => Ok(()),
    }
}

/// Called when a response is `401 Unauthorized`. Returning `Some(req)`
/// makes the runner send that request once more and use its response.
pub async fn challenge(
    auth: &Auth,
    req: &PreparedRequest,
    resp: &HttpResponse,
    ctx: &AuthContext<'_>,
) -> Result<Option<PreparedRequest>, AuthError> {
    match auth {
        Auth::Digest(c) => digest::challenge(c, req, resp),
        Auth::OAuth2(c) => oauth2::challenge(c, req, ctx).await,
        Auth::Ntlm(c) => ntlm::challenge(c, req, resp),
        _ => Ok(None),
    }
}
