//! OAuth 2.0 grants (client credentials, password, refresh token; the
//! interactive ones live in `oauth2_flow.rs`) with token caching.
//!
//! SPEC: docs/tasks/auth-oauth2.md

use std::time::{Duration, Instant};

use base64::Engine as _;
use rigel_model::{OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, RequestSettings};
use rigel_script::Header;
use url::form_urlencoded;

use super::{AuthContext, AuthError};
use crate::http::{HttpResponse, PreparedBody, PreparedRequest};

// `auth/mod.rs` is not ours to edit, so the flow module hangs off this one.
#[path = "oauth2_assertion.rs"]
pub mod oauth2_assertion;
#[path = "oauth2_flow.rs"]
pub mod oauth2_flow;

pub use oauth2_assertion::TokenIdentity;

fn has_auth_header(req: &PreparedRequest) -> bool {
    req.headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization"))
}

/// Cache key of an identity: who asks (token URL, client, grant, scope,
/// audience, user, a hash of the secrets: client secret, password, refresh
/// token and, for signed assertions, the key, its password, the subject and the
/// assertion audience) and, when set, the collection scope as the last line, so
/// a token never crosses collections. One key with several scopes is several
/// identities.
fn cache_key(cfg: &OAuth2Auth, scope: &str) -> String {
    use sha2::{Digest, Sha256};
    let grant = grant_name(cfg.grant);
    // Secret material is part of the identity, but only as a hash.
    let mut h = Sha256::new();
    let mut hash = |part: &str| {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    };
    for part in [
        cfg.client_secret.as_str(),
        cfg.password.as_deref().unwrap_or(""),
        cfg.refresh_token.as_deref().unwrap_or(""),
    ] {
        hash(part);
    }
    // Signed assertions: the key, its password, the subject and audience are part of the
    // identity too (added only for them, so secret-based keys are unchanged).
    if oauth2_assertion::uses_key(cfg) {
        let [key, key_password] = oauth2_assertion::material_parts(cfg);
        for part in [
            key,
            key_password,
            cfg.subject.as_deref().unwrap_or(""),
            cfg.assertion_audience.as_deref().unwrap_or(""),
        ] {
            hash(part);
        }
    }
    let secrets = hex::encode(&h.finalize()[..8]);
    let parts = [
        cfg.token_url.as_str(),
        cfg.client_id.as_str(),
        grant,
        cfg.scope.as_deref().unwrap_or(""),
        cfg.audience.as_deref().unwrap_or(""),
        cfg.username.as_deref().unwrap_or(""),
        secrets.as_str(),
    ];
    let mut key = parts.join("\n");
    if !scope.is_empty() {
        key.push('\n');
        key.push_str(scope);
    }
    key
}

fn grant_name(g: OAuth2Grant) -> &'static str {
    match g {
        OAuth2Grant::ClientCredentials => "client_credentials",
        OAuth2Grant::Password => "password",
        OAuth2Grant::AuthorizationCode => "authorization_code",
        OAuth2Grant::Implicit => "implicit",
        OAuth2Grant::DeviceCode => "device_code",
        OAuth2Grant::JwtBearer => "jwt_bearer",
    }
}

fn last_key(key: &str) -> String {
    format!("{key}#last")
}

fn urlencode(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn excerpt(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect()
}

/// Access token plus optional refresh token, as parsed from a token response.
pub(super) struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires: Option<Instant>,
}

fn refresh_key(key: &str) -> String {
    format!("{key}#refresh")
}

fn is_interactive_grant(g: OAuth2Grant) -> bool {
    matches!(
        g,
        OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit | OAuth2Grant::DeviceCode
    )
}

/// POST a form to `url`, authenticating the client per `cfg.client_auth`.
pub(super) async fn post_form(
    cfg: &OAuth2Auth,
    url: &str,
    pairs: &[(&str, &str)],
    ctx: &AuthContext<'_>,
) -> Result<HttpResponse, AuthError> {
    post_form_with(cfg, url, pairs, ctx, None).await
}

/// [`post_form`] with the signing key already loaded (`private_key_jwt`).
async fn post_form_with(
    cfg: &OAuth2Auth,
    url: &str,
    pairs: &[(&str, &str)],
    ctx: &AuthContext<'_>,
    key: Option<&oauth2_assertion::LoadedKey>,
) -> Result<HttpResponse, AuthError> {
    let mut form = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        form.append_pair(k, v);
    }
    let mut headers = vec![
        Header {
            key: "Content-Type".into(),
            value: "application/x-www-form-urlencoded".into(),
        },
        Header {
            key: "Accept".into(),
            value: "application/json".into(),
        },
    ];
    // A public client (no secret) in an interactive/refresh flow identifies
    // itself with `client_id` in the body instead of an empty Basic password.
    let public = cfg.client_secret.is_empty() && is_interactive_grant(cfg.grant);
    // The JWT bearer grant authenticates with its assertion; a client secret is optional.
    let assertion_only = cfg.client_secret.is_empty() && cfg.grant == OAuth2Grant::JwtBearer;
    match cfg.client_auth {
        OAuth2ClientAuth::PrivateKeyJwt => {
            let loaded;
            let key = match key {
                Some(k) => k,
                None => {
                    loaded = oauth2_assertion::load(cfg)?;
                    &loaded
                }
            };
            let assertion = oauth2_assertion::client_assertion(cfg, key)?;
            form.append_pair("client_id", &cfg.client_id);
            form.append_pair(
                "client_assertion_type",
                oauth2_assertion::CLIENT_ASSERTION_TYPE,
            );
            form.append_pair("client_assertion", &assertion);
        }
        _ if assertion_only => {}
        OAuth2ClientAuth::BasicHeader if !public => {
            let raw = format!(
                "{}:{}",
                urlencode(&cfg.client_id),
                urlencode(&cfg.client_secret)
            );
            headers.push(Header {
                key: "Authorization".into(),
                value: format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(raw)
                ),
            });
        }
        _ => {
            form.append_pair("client_id", &cfg.client_id);
            if !cfg.client_secret.is_empty() {
                form.append_pair("client_secret", &cfg.client_secret);
            }
        }
    }
    let req = PreparedRequest {
        method: "POST".into(),
        url: url.to_owned(),
        headers,
        body: PreparedBody::Bytes(form.finish().into_bytes().into()),
    };
    // The run's policy applies to the token endpoint too: it receives the
    // client secret, so a denied host must not get it (RIGEL-AUDIT-071).
    let guard = ctx.guard;
    let hook = |_: &str, url: &str, _: &[Header]| match guard {
        Some(g) => g.check_token(url),
        None => Ok(()),
    };
    let filter = guard.and_then(|g| g.address_filter("GET"));
    ctx.http
        .send_filtered(
            &req,
            // Never follow redirects: a 307/308 would re-POST secrets elsewhere.
            &RequestSettings {
                follow_redirects: false,
                ..RequestSettings::default()
            },
            &hook,
            filter,
        )
        .await
        .map_err(|e| AuthError::Token(format!("token request failed: {e}")))
}

/// Read a string field (`error`, `error_description`…) from an OAuth body.
pub(super) fn error_field(json: Option<&serde_json::Value>, name: &str) -> Option<String> {
    json.and_then(|j| j.get(name))
        .and_then(|e| e.as_str())
        .map(str::to_owned)
}

/// Turn a token endpoint response into a [`TokenSet`] or a descriptive error.
pub(super) fn parse_token_response(resp: &HttpResponse) -> Result<TokenSet, AuthError> {
    let json: Option<serde_json::Value> = serde_json::from_slice(&resp.body).ok();

    if !(200..300).contains(&resp.status) {
        let mut msg = format!("token endpoint returned HTTP {}", resp.status);
        if let Some(err) = error_field(json.as_ref(), "error") {
            msg.push_str(&format!(": {}", oauth2_flow::sanitize(&err)));
            if let Some(d) = error_field(json.as_ref(), "error_description") {
                msg.push_str(&format!(" ({})", oauth2_flow::sanitize(&d)));
            }
        }
        return Err(AuthError::Token(msg));
    }

    let Some(json) = json else {
        return Err(AuthError::Token(format!(
            "token response is not JSON: {}",
            excerpt(&resp.body)
        )));
    };
    token_set_from_json(&json, &resp.body)
}

/// Build a [`TokenSet`] from token-response fields (a JSON object).
pub(super) fn token_set_from_json(
    json: &serde_json::Value,
    raw: &[u8],
) -> Result<TokenSet, AuthError> {
    let Some(token) = json
        .get("access_token")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
    else {
        return Err(AuthError::Token(format!(
            "token response has no access_token: {}",
            excerpt(raw)
        )));
    };
    if let Some(tt) = json.get("token_type").and_then(|t| t.as_str())
        && (tt.eq_ignore_ascii_case("mac") || tt.eq_ignore_ascii_case("dpop"))
    {
        return Err(AuthError::Token(format!("unsupported token_type {tt}")));
    }
    let expires = json
        .get("expires_in")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .filter(|s| s.is_finite())
        .map(|secs| Instant::now() + Duration::from_secs_f64((secs - 30.0).clamp(0.0, 1e9)));
    let refresh_token = json
        .get("refresh_token")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    Ok(TokenSet {
        access_token: token.to_owned(),
        refresh_token,
        expires,
    })
}

fn store(key: &str, set: &TokenSet, ctx: &AuthContext<'_>) {
    ctx.tokens.put(key, &set.access_token, set.expires);
    // Remember what we handed out even if it is already expired, so
    // `challenge` can still recognise the header as ours.
    ctx.tokens.put(last_key(key), &set.access_token, None);
    if let Some(rt) = &set.refresh_token {
        ctx.tokens.put(refresh_key(key), rt, None);
    }
}

async fn refresh(
    cfg: &OAuth2Auth,
    refresh_token: &str,
    ctx: &AuthContext<'_>,
) -> Result<TokenSet, AuthError> {
    let resp = post_form(
        cfg,
        &cfg.token_url,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
        ctx,
    )
    .await?;
    parse_token_response(&resp)
}

/// Text in the error of a browser grant that has no token and may not open a
/// browser (a non-interactive send). Front ends match it to offer a sign-in.
pub const NEEDS_LOGIN: &str = "needs an interactive login";

async fn fetch_token(
    cfg: &OAuth2Auth,
    cache: &str,
    ctx: &AuthContext<'_>,
    use_refresh: bool,
) -> Result<TokenSet, AuthError> {
    if cfg.token_url.trim().is_empty() {
        return Err(AuthError::Config("oauth2: token_url is empty".into()));
    }
    // A refresh token (cached from an earlier exchange, else configured)
    // is tried first, with no browser.
    let mut refresh_err = None;
    if use_refresh
        && !matches!(
            cfg.grant,
            OAuth2Grant::ClientCredentials | OAuth2Grant::JwtBearer
        )
    {
        let rkey = refresh_key(cache);
        let rt = ctx
            .tokens
            .get(&rkey)
            .or_else(|| cfg.refresh_token.clone().filter(|t| !t.is_empty()));
        if let Some(rt) = rt {
            match refresh(cfg, &rt, ctx).await {
                Ok(mut set) => {
                    // Servers may omit a new refresh token; keep the old one.
                    set.refresh_token.get_or_insert(rt);
                    store(cache, &set, ctx);
                    return Ok(set);
                }
                Err(e) => {
                    ctx.tokens.invalidate(&rkey);
                    refresh_err = Some(e);
                }
            }
        }
    }
    // A signing key is parsed once per token request and gives the identity recorded
    // in run results and evidence.
    let key = if oauth2_assertion::uses_key(cfg) {
        Some(oauth2_assertion::load(cfg)?)
    } else {
        None
    };
    let set = match cfg.grant {
        OAuth2Grant::JwtBearer => {
            let Some(k) = key.as_ref() else {
                return Err(AuthError::Config(
                    "oauth2 jwt_bearer: no signing key".into(),
                ));
            };
            let assertion = oauth2_assertion::grant_assertion(cfg, k)?;
            let mut pairs: Vec<(&str, &str)> = vec![
                ("grant_type", oauth2_assertion::JWT_BEARER_GRANT),
                ("assertion", &assertion),
            ];
            if let Some(s) = cfg.scope.as_deref().filter(|s| !s.is_empty()) {
                pairs.push(("scope", s));
            }
            if let Some(a) = cfg.audience.as_deref().filter(|s| !s.is_empty()) {
                pairs.push(("audience", a));
            }
            let resp = post_form_with(cfg, &cfg.token_url, &pairs, ctx, Some(k)).await?;
            parse_token_response(&resp)?
        }
        OAuth2Grant::ClientCredentials | OAuth2Grant::Password => {
            let mut pairs: Vec<(&str, &str)> = Vec::new();
            if cfg.grant == OAuth2Grant::ClientCredentials {
                pairs.push(("grant_type", "client_credentials"));
            } else {
                let creds = cfg
                    .username
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .zip(cfg.password.as_deref().filter(|p| !p.is_empty()));
                let Some((u, p)) = creds else {
                    return Err(AuthError::Config(
                        "oauth2 password grant requires username and password".into(),
                    ));
                };
                pairs.extend([("grant_type", "password"), ("username", u), ("password", p)]);
            }
            if let Some(s) = cfg.scope.as_deref().filter(|s| !s.is_empty()) {
                pairs.push(("scope", s));
            }
            if let Some(a) = cfg.audience.as_deref().filter(|s| !s.is_empty()) {
                pairs.push(("audience", a));
            }
            let resp = post_form_with(cfg, &cfg.token_url, &pairs, ctx, key.as_ref()).await?;
            parse_token_response(&resp)?
        }
        OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit | OAuth2Grant::DeviceCode => {
            if !ctx.interactive {
                return Err(refresh_err.unwrap_or_else(|| {
                    AuthError::Config(format!(
                        "oauth2 {} grant {NEEDS_LOGIN}; run with --interactive or set refresh_token",
                        grant_name(cfg.grant)
                    ))
                }));
            }
            oauth2_flow::run(cfg, ctx).await?
        }
    };
    store(cache, &set, ctx);
    if let Some(k) = &key {
        ctx.tokens
            .put_identity(cache, oauth2_assertion::TokenIdentity::of(cfg, k));
    }
    Ok(set)
}

/// The identity (client id, key thumbprint, scope) of the cached token `cfg` uses, when it
/// was obtained with a signing key. Never the key or the token.
pub fn token_identity(cfg: &OAuth2Auth, ctx: &AuthContext<'_>) -> Option<TokenIdentity> {
    if !oauth2_assertion::uses_key(cfg) {
        return None;
    }
    ctx.tokens.identity(&cache_key(cfg, ctx.scope))
}

fn set_bearer(req: &mut PreparedRequest, token: &str) {
    req.headers
        .retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
    req.headers.push(Header {
        key: "Authorization".into(),
        value: format!("Bearer {token}"),
    });
}

/// Ensure a valid access token (from cache or the token endpoint) and add
/// `Authorization: Bearer <token>` unless the request already has an
/// `Authorization` header.
pub async fn apply(
    cfg: &OAuth2Auth,
    req: &mut PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<(), AuthError> {
    if has_auth_header(req) {
        return Ok(());
    }
    let key = cache_key(cfg, ctx.scope);
    let token = match ctx.tokens.get(&key) {
        Some(t) => t,
        None => {
            // Single flight: parallel sends with no (or an expired) token wait
            // for one fetch or refresh, then use its result.
            let _flight = ctx.tokens.lock_key(&key).await;
            match ctx.tokens.get(&key) {
                Some(t) => t,
                None => fetch_token(cfg, &key, ctx, true).await?.access_token,
            }
        }
    };
    set_bearer(req, &token);
    Ok(())
}

/// A token obtained by [`get_new_token`] (stored in the cache; the value is
/// for the caller to show masked).
#[derive(Clone)]
pub struct NewToken {
    /// The access token.
    pub access_token: String,
    /// The provider also returned a refresh token (kept in the cache).
    pub has_refresh_token: bool,
    /// Time left until the token expires (`None`: no `expires_in`).
    pub expires_in: Option<Duration>,
}

impl std::fmt::Debug for NewToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewToken")
            .field(
                "access_token",
                &format_args!("**** ({} chars)", self.access_token.chars().count()),
            )
            .field("has_refresh_token", &self.has_refresh_token)
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// Run the configured grant now (a browser login when `ctx.interactive` and
/// the grant needs one), skipping any cached or refresh token, and store the
/// result in the cache under the same key [`apply`] reads.
pub async fn get_new_token(cfg: &OAuth2Auth, ctx: &AuthContext<'_>) -> Result<NewToken, AuthError> {
    let key = cache_key(cfg, ctx.scope);
    let _flight = ctx.tokens.lock_key(&key).await;
    let set = fetch_token(cfg, &key, ctx, false).await?;
    Ok(NewToken {
        has_refresh_token: set.refresh_token.is_some(),
        expires_in: set
            .expires
            .map(|e| e.saturating_duration_since(Instant::now())),
        access_token: set.access_token,
    })
}

/// On a 401: drop the cached token, fetch a fresh one and return the
/// request with the new token, once.
pub async fn challenge(
    cfg: &OAuth2Auth,
    req: &PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<Option<PreparedRequest>, AuthError> {
    let key = cache_key(cfg, ctx.scope);
    let Some(cached) = ctx.tokens.get(&last_key(&key)) else {
        return Ok(None);
    };
    let ours = format!("Bearer {cached}");
    let is_ours = req
        .headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization") && h.value == ours);
    if !is_ours {
        return Ok(None);
    }
    let _flight = ctx.tokens.lock_key(&key).await;
    // Another request may have refreshed while this one waited: use its token.
    let token = match ctx.tokens.get(&key).filter(|t| *t != cached) {
        Some(t) => t,
        None => {
            ctx.tokens.invalidate(&key);
            fetch_token(cfg, &key, ctx, true).await?.access_token
        }
    };
    let mut retry = req.clone();
    set_bearer(&mut retry, &token);
    Ok(Some(retry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_separates_identities() {
        let a = OAuth2Auth {
            token_url: "u".into(),
            client_id: "c".into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.scope = Some("x".into());
        assert_ne!(cache_key(&a, ""), cache_key(&b, ""));
    }

    #[test]
    fn key_separates_secrets_without_leaking_them() {
        let a = OAuth2Auth {
            token_url: "u".into(),
            client_id: "c".into(),
            client_secret: "hunter2-secret".into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.client_secret = "other".into();
        let mut c = a.clone();
        c.password = Some("pw-secret".into());
        assert_ne!(cache_key(&a, ""), cache_key(&b, ""));
        assert_ne!(cache_key(&a, ""), cache_key(&c, ""));
        assert!(!cache_key(&a, "").contains("hunter2"));
        assert!(!cache_key(&c, "").contains("pw-secret"));
    }

    #[test]
    fn key_separates_collections() {
        let a = OAuth2Auth {
            token_url: "u".into(),
            client_id: "c".into(),
            ..Default::default()
        };
        let one = cache_key(&a, "/work/one");
        let two = cache_key(&a, "/work/two");
        assert_ne!(one, two);
        assert_ne!(one, cache_key(&a, ""));
        // The token manager reads the scope back from the key.
        let tokens = crate::auth::TokenCache::default();
        tokens.put(one, "t", None);
        let e = tokens.entries();
        assert_eq!(e[0].scope, "/work/one");
        assert_eq!(e[0].token_url, "u");
    }

    #[test]
    fn urlencodes_client_credentials() {
        assert_eq!(urlencode("a b:c+d"), "a+b%3Ac%2Bd");
    }

    #[test]
    fn excerpt_truncates() {
        assert_eq!(excerpt("é".repeat(500).as_bytes()).chars().count(), 200);
    }
}
