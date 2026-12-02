//! OAuth 2.0 client-credentials and password grants with token caching.
//!
//! SPEC: docs/tasks/auth-oauth2.md

use std::time::{Duration, Instant};

use base64::Engine as _;
use rigel_model::{OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, RequestSettings};
use rigel_script::Header;
use url::form_urlencoded;

use super::{AuthContext, AuthError};
use crate::http::{PreparedBody, PreparedRequest};

fn has_auth_header(req: &PreparedRequest) -> bool {
    req.headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization"))
}

fn cache_key(cfg: &OAuth2Auth) -> String {
    let grant = match cfg.grant {
        OAuth2Grant::ClientCredentials => "client_credentials",
        OAuth2Grant::Password => "password",
        OAuth2Grant::AuthorizationCode => "authorization_code",
        OAuth2Grant::Implicit => "implicit",
        OAuth2Grant::DeviceCode => "device_code",
    };
    [
        cfg.token_url.as_str(),
        cfg.client_id.as_str(),
        grant,
        cfg.scope.as_deref().unwrap_or(""),
        cfg.audience.as_deref().unwrap_or(""),
        cfg.username.as_deref().unwrap_or(""),
    ]
    .join("\n")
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

async fn fetch_token(
    cfg: &OAuth2Auth,
    key: &str,
    ctx: &AuthContext<'_>,
) -> Result<String, AuthError> {
    if cfg.token_url.trim().is_empty() {
        return Err(AuthError::Config("oauth2: token_url is empty".into()));
    }
    let mut form = form_urlencoded::Serializer::new(String::new());
    match cfg.grant {
        OAuth2Grant::ClientCredentials => {
            form.append_pair("grant_type", "client_credentials");
        }
        OAuth2Grant::Password => {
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
            form.append_pair("grant_type", "password");
            form.append_pair("username", u);
            form.append_pair("password", p);
        }
        OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit | OAuth2Grant::DeviceCode => {
            return Err(AuthError::Unimplemented("OAuth 2.0 interactive grants"));
        }
    }
    if let Some(s) = cfg.scope.as_deref().filter(|s| !s.is_empty()) {
        form.append_pair("scope", s);
    }
    if let Some(a) = cfg.audience.as_deref().filter(|s| !s.is_empty()) {
        form.append_pair("audience", a);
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
    match cfg.client_auth {
        OAuth2ClientAuth::BasicHeader => {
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
        OAuth2ClientAuth::Body => {
            form.append_pair("client_id", &cfg.client_id);
            if !cfg.client_secret.is_empty() {
                form.append_pair("client_secret", &cfg.client_secret);
            }
        }
    }
    let token_req = PreparedRequest {
        method: "POST".into(),
        url: cfg.token_url.clone(),
        headers,
        body: PreparedBody::Bytes(form.finish().into_bytes().into()),
    };
    let resp = ctx
        .http
        .send(&token_req, &RequestSettings::default())
        .await
        .map_err(|e| AuthError::Token(format!("token request failed: {e}")))?;
    let json: Option<serde_json::Value> = serde_json::from_slice(&resp.body).ok();

    if !(200..300).contains(&resp.status) {
        let mut msg = format!("token endpoint returned HTTP {}", resp.status);
        let field = |name: &str| {
            json.as_ref()
                .and_then(|j| j.get(name))
                .and_then(|e| e.as_str())
        };
        if let Some(err) = field("error") {
            msg.push_str(&format!(": {err}"));
            if let Some(d) = field("error_description") {
                msg.push_str(&format!(" ({d})"));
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
    let Some(token) = json
        .get("access_token")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
    else {
        return Err(AuthError::Token(format!(
            "token response has no access_token: {}",
            excerpt(&resp.body)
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
    ctx.tokens.put(key, token, expires);
    // Remember what we handed out even if it is already expired, so
    // `challenge` can still recognise the header as ours.
    ctx.tokens.put(last_key(key), token, None);
    Ok(token.to_owned())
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
    fn urlencodes_client_credentials() {
        assert_eq!(urlencode("a b:c+d"), "a+b%3Ac%2Bd");
    }

    #[test]
    fn excerpt_truncates() {
        assert_eq!(excerpt("é".repeat(500).as_bytes()).chars().count(), 200);
    }
}
