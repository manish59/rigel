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
//!
//! Every config reaching a scheme has already had `{{variables}}`
//! resolved by [`resolve`].

pub mod digest;
pub mod jwt;
pub mod oauth2;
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
}

/// Interpolate `{{variables}}` in every string field of `auth`.
pub fn resolve(auth: &Auth, vars: &VariableScopes) -> Auth {
    let i = |s: &String| interpolate(s, vars);
    let io = |s: &Option<String>| s.as_ref().map(|s| interpolate(s, vars));
    match auth {
        Auth::Inherit | Auth::None => auth.clone(),
        Auth::Basic { username, password } => Auth::Basic {
            username: i(username),
            password: i(password),
        },
        Auth::Bearer { token } => Auth::Bearer { token: i(token) },
        Auth::ApiKey {
            key,
            value,
            location,
        } => Auth::ApiKey {
            key: i(key),
            value: i(value),
            location: *location,
        },
        Auth::Digest(c) => Auth::Digest(rigel_model::DigestAuth {
            username: i(&c.username),
            password: i(&c.password),
        }),
        Auth::OAuth2(c) => Auth::OAuth2(rigel_model::OAuth2Auth {
            grant: c.grant,
            token_url: i(&c.token_url),
            client_id: i(&c.client_id),
            client_secret: i(&c.client_secret),
            scope: io(&c.scope),
            audience: io(&c.audience),
            username: io(&c.username),
            password: io(&c.password),
            client_auth: c.client_auth,
        }),
        Auth::AwsSigV4(c) => Auth::AwsSigV4(rigel_model::AwsSigV4Auth {
            access_key: i(&c.access_key),
            secret_key: i(&c.secret_key),
            region: i(&c.region),
            service: i(&c.service),
            session_token: io(&c.session_token),
        }),
        Auth::Jwt(c) => Auth::Jwt(rigel_model::JwtAuth {
            algorithm: c.algorithm,
            secret: i(&c.secret),
            payload: i(&c.payload),
            header_prefix: io(&c.header_prefix),
            location: c.location,
            query_param: io(&c.query_param),
        }),
    }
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
        _ => Ok(None),
    }
}
