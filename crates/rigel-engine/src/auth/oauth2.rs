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
#[path = "oauth2_flow.rs"]
pub mod oauth2_flow;

fn has_auth_header(req: &PreparedRequest) -> bool {
    req.headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization"))
}

fn cache_key(cfg: &OAuth2Auth) -> String {
    use sha2::{Digest, Sha256};
    let grant = grant_name(cfg.grant);
    // Secret material is part of the identity, but only as a hash.
    let mut h = Sha256::new();
    for part in [
        cfg.client_secret.as_str(),
        cfg.password.as_deref().unwrap_or(""),
        cfg.refresh_token.as_deref().unwrap_or(""),
    ] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    let secrets = hex::encode(&h.finalize()[..8]);
    [
        cfg.token_url.as_str(),
        cfg.client_id.as_str(),
        grant,
        cfg.scope.as_deref().unwrap_or(""),
        cfg.audience.as_deref().unwrap_or(""),
        cfg.username.as_deref().unwrap_or(""),
        secrets.as_str(),
    ]
    .join("\n")
}

fn grant_name(g: OAuth2Grant) -> &'static str {
    match g {
        OAuth2Grant::ClientCredentials => "client_credentials",
        OAuth2Grant::Password => "password",
        OAuth2Grant::AuthorizationCode => "authorization_code",
        OAuth2Grant::Implicit => "implicit",
        OAuth2Grant::DeviceCode => "device_code",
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
    match cfg.client_auth {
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
    ctx.http
        .send(
            &req,
            // Never follow redirects: a 307/308 would re-POST secrets elsewhere.
            &RequestSettings {
                follow_redirects: false,
                ..RequestSettings::default()
            },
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

async fn fetch_token(
    cfg: &OAuth2Auth,
    key: &str,
    ctx: &AuthContext<'_>,
) -> Result<String, AuthError> {
    if cfg.token_url.trim().is_empty() {
        return Err(AuthError::Config("oauth2: token_url is empty".into()));
    }
    // A refresh token (cached from an earlier exchange, else configured)
    // is tried first, with no browser.
    let mut refresh_err = None;
    if cfg.grant != OAuth2Grant::ClientCredentials {
        let rkey = refresh_key(key);
        let rt = ctx
            .tokens
            .get(&rkey)
            .or_else(|| cfg.refresh_token.clone().filter(|t| !t.is_empty()));
        if let Some(rt) = rt {
            match refresh(cfg, &rt, ctx).await {
                Ok(mut set) => {
                    // Servers may omit a new refresh token; keep the old one.
                    set.refresh_token.get_or_insert(rt);
                    store(key, &set, ctx);
                    return Ok(set.access_token);
                }
                Err(e) => {
                    ctx.tokens.invalidate(&rkey);
                    refresh_err = Some(e);
                }
            }
        }
    }
    let set = match cfg.grant {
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
            let resp = post_form(cfg, &cfg.token_url, &pairs, ctx).await?;
            parse_token_response(&resp)?
        }
        OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit | OAuth2Grant::DeviceCode => {
            if !ctx.interactive {
                return Err(refresh_err.unwrap_or_else(|| {
                    AuthError::Config(format!(
                        "oauth2 {} grant needs an interactive login; run with --interactive or set refresh_token",
                        grant_name(cfg.grant)
                    ))
                }));
            }
            oauth2_flow::run(cfg, ctx).await?
        }
    };
    store(key, &set, ctx);
    Ok(set.access_token)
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
    let key = cache_key(cfg);
    let token = match ctx.tokens.get(&key) {
        Some(t) => t,
        None => fetch_token(cfg, &key, ctx).await?,
    };
    set_bearer(req, &token);
    Ok(())
}

/// On a 401: drop the cached token, fetch a fresh one and return the
/// request with the new token, once.
pub async fn challenge(
    cfg: &OAuth2Auth,
    req: &PreparedRequest,
    ctx: &AuthContext<'_>,
) -> Result<Option<PreparedRequest>, AuthError> {
    let key = cache_key(cfg);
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
    ctx.tokens.invalidate(&key);
    let token = fetch_token(cfg, &key, ctx).await?;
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
        assert_ne!(cache_key(&a), cache_key(&b));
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
        assert_ne!(cache_key(&a), cache_key(&b));
        assert_ne!(cache_key(&a), cache_key(&c));
        assert!(!cache_key(&a).contains("hunter2"));
        assert!(!cache_key(&c).contains("pw-secret"));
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
