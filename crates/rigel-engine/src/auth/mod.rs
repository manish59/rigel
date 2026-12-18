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
use std::path::Path;
use std::sync::{Arc, Mutex};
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
    /// One lock per identity, so only one fetch or refresh runs at a time.
    flights: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Who a key-signed token was obtained as (client id, key thumbprint, scope), by key.
    identities: Mutex<HashMap<String, oauth2::TokenIdentity>>,
}

/// The token-cache scope of a collection root: tokens fetched for one
/// collection are never attached to requests of another.
pub fn token_scope(root: &Path) -> String {
    root.display().to_string()
}

impl TokenCache {
    /// Wait for and hold the fetch lock of `key` (single-flight token fetches).
    pub async fn lock_key(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_owned())
            .or_default()
            .clone();
        m.lock_owned().await
    }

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

    /// Cached tokens for display: values are masked, never returned. Sorted by key.
    pub fn entries(&self) -> Vec<TokenInfo> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut out: Vec<TokenInfo> = map
            .iter()
            .map(|(key, (tok, exp))| {
                let (base, kind) = match key.rsplit_once('#') {
                    Some((b, "refresh")) => (b, TokenKind::Refresh),
                    Some((b, "last")) => (b, TokenKind::Last),
                    _ => (key.as_str(), TokenKind::Access),
                };
                let parts: Vec<&str> = base.split('\n').collect();
                let (url, client, grant) = (parts.first(), parts.get(1), parts.get(2));
                TokenInfo {
                    key: key.clone(),
                    base: base.to_owned(),
                    kind,
                    token_url: url.copied().unwrap_or(base).to_owned(),
                    client_id: client.copied().unwrap_or_default().to_owned(),
                    grant: grant.copied().unwrap_or_default().to_owned(),
                    // `oauth2::cache_key` appends the scope as an 8th line.
                    scope: parts.get(7).copied().unwrap_or_default().to_owned(),
                    masked: format!("**** ({} chars)", tok.chars().count()),
                    expires_in: exp.map(|e| e.saturating_duration_since(now)),
                    expired: exp.is_some_and(|e| e <= now),
                }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    /// Drop every cached token.
    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.identities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Remember the identity a token under `key` was obtained with (no secrets in it).
    pub fn put_identity(&self, key: &str, identity: oauth2::TokenIdentity) {
        self.identities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_owned(), identity);
    }

    /// The identity recorded for `key`, if any.
    pub fn identity(&self, key: &str) -> Option<oauth2::TokenIdentity> {
        self.identities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    /// Drop the access tokens of one identity (`TokenInfo::base`) but keep its
    /// refresh token, so the next use refreshes instead of logging in again.
    pub fn expire_access(&self, base: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(base);
        map.remove(&format!("{base}#last"));
    }
}

/// Which token a [`TokenInfo`] row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// The access token in use.
    Access,
    /// The refresh token kept for the next refresh.
    Refresh,
    /// The last access token, kept to retry after a 401.
    Last,
}

/// A cached token as shown in the token manager (the value is masked).
#[derive(Debug, Clone)]
pub struct TokenInfo {
    /// Cache key (unique).
    pub key: String,
    /// Key of the identity this token belongs to (shared by its access and refresh tokens).
    pub base: String,
    /// Access, refresh or last-access token.
    pub kind: TokenKind,
    /// Token endpoint.
    pub token_url: String,
    /// Client id.
    pub client_id: String,
    /// Grant type name.
    pub grant: String,
    /// Collection the token belongs to (see [`token_scope`]); empty when unscoped.
    pub scope: String,
    /// `**** (N chars)`.
    pub masked: String,
    /// Time left; `None` when it never expires on its own.
    pub expires_in: Option<std::time::Duration>,
    /// Already past its expiry.
    pub expired: bool,
}

/// What a scheme may use besides its own config.
pub struct AuthContext<'a> {
    pub http: &'a HttpClient,
    pub tokens: &'a TokenCache,
    /// Whether flows that need a human (browser login, device code) may run.
    pub interactive: bool,
    /// Token-cache scope ([`token_scope`] of the collection root; empty for none).
    pub scope: &'a str,
    /// The run's send guard: token requests are checked with
    /// [`SendGuard::check_token`](crate::single::SendGuard::check_token) before they go out.
    pub guard: Option<&'a Arc<dyn crate::single::SendGuard>>,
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
    let mut out: Auth = serde_json::from_value(v).unwrap_or_else(|_| auth.clone());
    // A signing key named by `client_key_var` is read from its secret (ADR 0044).
    if let Auth::OAuth2(c) = &mut out {
        oauth2::oauth2_assertion::resolve_key(c, vars);
    }
    out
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

#[cfg(test)]
mod token_cache_tests {
    use super::*;

    #[test]
    fn entries_are_masked_and_expire_access_keeps_the_refresh_token() {
        let c = TokenCache::default();
        let base = "https://idp/token\ncid\nclient_credentials\n\n\n\nabc";
        c.put(base, "super-secret-access", None);
        c.put(format!("{base}#last"), "super-secret-access", None);
        c.put(format!("{base}#refresh"), "super-secret-refresh", None);
        let e = c.entries();
        assert_eq!(e.len(), 3);
        let all = format!("{e:?}");
        assert!(!all.contains("super-secret"), "{all}");
        assert!(e.iter().all(|t| t.masked.starts_with("****")));
        assert_eq!(e[0].token_url, "https://idp/token");
        assert_eq!(e[0].grant, "client_credentials");
        c.expire_access(base);
        let left = c.entries();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].kind, TokenKind::Refresh);
        c.clear();
        assert!(c.entries().is_empty());
    }
}
