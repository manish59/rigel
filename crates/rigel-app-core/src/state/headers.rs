//! Read-only preview of the headers the engine adds on its own.
//!
//! Nothing is sent and no file is read. The logic mirrors
//! `rigel_engine::http::prepare` (content type per body mode, auth header)
//! and the transport defaults (User-Agent, Accept, Host, Content-Length).

use std::collections::BTreeSet;

use rigel_engine::interpolate;
use rigel_model::{ApiKeyLocation, Auth, Body, Request};
use rigel_script::VariableScopes;
use serde::{Deserialize, Serialize};

use super::variables::MASK;

/// Shown where a value is only known at send time.
pub const COMPUTED: &str = "<calculated when request is sent>";

/// Why an auto header exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoHeaderSource {
    /// From the URL.
    Url,
    /// From the HTTP client.
    Transport,
    /// From the body mode.
    Body,
    /// From the auth settings.
    Auth,
    /// From the cookie jar.
    Cookies,
}

/// What will happen to an auto header at send time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoHeaderState {
    /// Sent as shown.
    Active,
    /// A user header with the same name wins.
    Overridden,
    /// The user turned it off.
    Disabled,
}

/// One engine-generated header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoHeader {
    /// Header name.
    pub name: String,
    /// Value to display (secrets masked).
    pub value: String,
    /// Why it exists.
    pub source: AutoHeaderSource,
    /// Whether it will be sent.
    pub state: AutoHeaderState,
}

/// Inputs for [`auto_headers`].
pub struct PreviewInput<'a> {
    /// The request being edited.
    pub request: &'a Request,
    /// Effective auth (after inheritance).
    pub auth: &'a Auth,
    /// Variables for interpolation.
    pub vars: &'a VariableScopes,
    /// `Cookie` header value for this URL from the cookie jar, if any.
    pub cookies: Option<&'a str>,
    /// Lowercased names the user turned off.
    pub disabled: &'a BTreeSet<String>,
}

fn host_of(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.is_empty() {
        return None;
    }
    // Default ports are not sent in Host.
    let https = url.starts_with("https://");
    let authority = authority
        .strip_suffix(if https { ":443" } else { ":80" })
        .unwrap_or(authority);
    Some(authority.to_owned())
}

fn body_bytes_len(body: &Body, vars: &VariableScopes) -> Option<usize> {
    let i = |s: &str| interpolate(s, vars);
    match body {
        Body::None => Some(0),
        Body::Raw { text, .. } | Body::Json { text } => Some(i(text).len()),
        Body::Graphql { query, variables } => {
            let v = variables.as_deref().map(i).unwrap_or_default();
            let vars_json = if v.trim().is_empty() {
                serde_json::Value::Object(Default::default())
            } else {
                serde_json::from_str(&v).ok()?
            };
            let payload = serde_json::json!({ "query": i(query), "variables": vars_json });
            Some(payload.to_string().len())
        }
        Body::FormUrlencoded { fields } => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for f in fields.iter().filter(|f| f.enabled) {
                ser.append_pair(&i(&f.key), &i(&f.value));
            }
            Some(ser.finish().len())
        }
        Body::Multipart { .. } | Body::Binary { .. } => None,
    }
}

fn masked(prefix: &str) -> String {
    if prefix.is_empty() {
        MASK.to_owned()
    } else {
        format!("{prefix} {MASK}")
    }
}

fn auth_headers(auth: &Auth, vars: &VariableScopes) -> Vec<(String, String)> {
    let auth_h = |v: String| vec![("Authorization".to_owned(), v)];
    match auth {
        Auth::Inherit | Auth::None => vec![],
        Auth::Basic { .. } => auth_h(masked("Basic")),
        Auth::Bearer { .. } | Auth::Asap(_) => auth_h(masked("Bearer")),
        Auth::ApiKey {
            key,
            location: ApiKeyLocation::Header,
            ..
        } => {
            let name = interpolate(key, vars);
            if name.trim().is_empty() {
                vec![]
            } else {
                vec![(name, MASK.to_owned())]
            }
        }
        Auth::ApiKey { .. } => vec![],
        Auth::Digest(_) => auth_h("Digest <computed after the server's challenge>".to_owned()),
        Auth::OAuth2(_) => auth_h("Bearer <token fetched when request is sent>".to_owned()),
        Auth::AwsSigV4(a) => {
            let mut v = auth_h(masked("AWS4-HMAC-SHA256"));
            v.push(("X-Amz-Date".to_owned(), COMPUTED.to_owned()));
            if a.session_token.is_some() {
                v.push(("X-Amz-Security-Token".to_owned(), MASK.to_owned()));
            }
            v
        }
        Auth::Jwt(j) => match j.location {
            ApiKeyLocation::Query => vec![],
            ApiKeyLocation::Header => {
                auth_h(masked(j.header_prefix.as_deref().unwrap_or("Bearer")))
            }
        },
        Auth::OAuth1(o) => match o.placement {
            rigel_model::OAuth1Placement::Header => auth_h(masked("OAuth")),
            _ => vec![],
        },
        Auth::Ntlm(_) => auth_h("NTLM <negotiated when request is sent>".to_owned()),
        Auth::Hawk(_) => auth_h(masked("Hawk")),
        Auth::Akamai(_) => auth_h(masked("EG1-HMAC-SHA256")),
    }
}

/// Compute the auto-generated headers in the order they appear on the wire.
pub fn auto_headers(input: &PreviewInput<'_>) -> Vec<AutoHeader> {
    let req = input.request;
    let i = |s: &str| interpolate(s, input.vars);
    let mut raw: Vec<(String, String, AutoHeaderSource)> = Vec::new();

    let url = i(&req.url);
    if let Some(host) = host_of(&url) {
        raw.push(("Host".into(), host, AutoHeaderSource::Url));
    }
    raw.push((
        "User-Agent".into(),
        format!("Rigel/{}", env!("CARGO_PKG_VERSION")),
        AutoHeaderSource::Transport,
    ));
    raw.push(("Accept".into(), "*/*".into(), AutoHeaderSource::Transport));
    raw.push((
        "Accept-Encoding".into(),
        "gzip, deflate, br, zstd".into(),
        AutoHeaderSource::Transport,
    ));

    let content_type = match &req.body {
        Body::None => None,
        Body::Raw { content_type, .. } => Some(
            content_type
                .as_deref()
                .map(i)
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "text/plain".to_owned()),
        ),
        Body::Json { .. } | Body::Graphql { .. } => Some("application/json".to_owned()),
        Body::FormUrlencoded { .. } => Some("application/x-www-form-urlencoded".to_owned()),
        Body::Multipart { .. } => Some("multipart/form-data; boundary=<calculated>".to_owned()),
        Body::Binary { content_type, .. } => Some(
            content_type
                .as_deref()
                .map(i)
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
        ),
    };
    if let Some(ct) = content_type {
        raw.push(("Content-Type".into(), ct, AutoHeaderSource::Body));
    }

    let method = req.method.to_ascii_uppercase();
    let has_body = !req.body.is_none();
    if has_body || matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
        let len = body_bytes_len(&req.body, input.vars)
            .map(|n| n.to_string())
            .unwrap_or_else(|| COMPUTED.to_owned());
        raw.push(("Content-Length".into(), len, AutoHeaderSource::Body));
    }

    for (n, v) in auth_headers(input.auth, input.vars) {
        raw.push((n, v, AutoHeaderSource::Auth));
    }
    if let Some(c) = input.cookies.filter(|c| !c.is_empty()) {
        raw.push(("Cookie".into(), c.to_owned(), AutoHeaderSource::Cookies));
    }

    raw.into_iter()
        .map(|(name, value, source)| {
            let lower = name.to_ascii_lowercase();
            let state = if input.disabled.contains(&lower) {
                AutoHeaderState::Disabled
            } else if req
                .headers
                .iter()
                .any(|h| h.enabled && i(&h.key).eq_ignore_ascii_case(&name))
            {
                AutoHeaderState::Overridden
            } else {
                AutoHeaderState::Active
            };
            AutoHeader {
                name,
                value,
                source,
                state,
            }
        })
        .collect()
}
