//! Turning a model [`Request`] into bytes on the wire, and back.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use rigel_model::{ApiKeyLocation, Auth, Body, Request, RequestSettings};
use rigel_script::{Header, ScriptRequest, VariableScopes};
use thiserror::Error;

use crate::vars::interpolate;

/// A fully resolved request: no `{{variables}}` left, auth applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<Header>,
    pub body: PreparedBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedBody {
    None,
    Bytes(Vec<u8>),
    Multipart(Vec<PreparedPart>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPart {
    pub key: String,
    pub value: Vec<u8>,
    pub file_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Timing {
    /// Time until response headers arrived.
    pub headers_ms: u64,
    /// Time until the full body was read.
    pub total_ms: u64,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub status_text: String,
    pub http_version: String,
    pub final_url: String,
    pub headers: Vec<Header>,
    pub body: Bytes,
    pub timing: Timing,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Error)]
pub enum HttpError {
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("{0}")]
    Transport(String),
    #[error("request timed out after {0} ms")]
    Timeout(u64),
}

// ---------------------------------------------------------------------------
// Preparation
// ---------------------------------------------------------------------------

/// The request as pre-request scripts see it: URL with enabled params
/// appended, enabled headers, raw body text. Nothing is interpolated yet.
pub fn script_view(req: &Request) -> ScriptRequest {
    let mut url = req.url.clone();
    let params: Vec<_> = req.params.iter().filter(|p| p.enabled).collect();
    if !params.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        let joined: Vec<String> = params
            .iter()
            .map(|p| {
                if p.value.is_empty() {
                    p.key.clone()
                } else {
                    format!("{}={}", p.key, p.value)
                }
            })
            .collect();
        url.push_str(&joined.join("&"));
    }
    ScriptRequest {
        method: req.method.to_uppercase(),
        url,
        headers: req
            .headers
            .iter()
            .filter(|h| h.enabled)
            .map(|h| Header {
                key: h.key.clone(),
                value: h.value.clone(),
            })
            .collect(),
        body: match &req.body {
            Body::Raw { text, .. } | Body::Json { text } => Some(text.clone()),
            Body::Graphql { query, .. } => Some(query.clone()),
            _ => None,
        },
    }
}

fn has_header(headers: &[Header], name: &str) -> bool {
    headers.iter().any(|h| h.key.eq_ignore_ascii_case(name))
}

fn set_default_header(headers: &mut Vec<Header>, name: &str, value: &str) {
    if !has_header(headers, name) {
        headers.push(Header {
            key: name.to_owned(),
            value: value.to_owned(),
        });
    }
}

/// Resolve variables, apply auth and encode the body.
///
/// `view` is the (possibly script-modified) [`script_view`] of `req`;
/// `base_dir` is the collection root, for file uploads.
pub fn prepare(
    req: &Request,
    view: &ScriptRequest,
    auth: &Auth,
    vars: &VariableScopes,
    base_dir: &Path,
) -> Result<PreparedRequest, HttpError> {
    let i = |s: &str| interpolate(s, vars);

    let mut url = i(view.url.trim());
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    let mut headers: Vec<Header> = view
        .headers
        .iter()
        .map(|h| Header {
            key: i(&h.key),
            value: i(&h.value),
        })
        .collect();

    match auth {
        // Applied after preparation by `crate::auth`.
        Auth::Inherit
        | Auth::None
        | Auth::Digest(_)
        | Auth::OAuth2(_)
        | Auth::AwsSigV4(_)
        | Auth::Jwt(_) => {}
        Auth::Basic { username, password } => {
            let token = base64::engine::general_purpose::STANDARD.encode(format!(
                "{}:{}",
                i(username),
                i(password)
            ));
            set_default_header(&mut headers, "Authorization", &format!("Basic {token}"));
        }
        Auth::Bearer { token } => {
            set_default_header(
                &mut headers,
                "Authorization",
                &format!("Bearer {}", i(token)),
            );
        }
        Auth::ApiKey {
            key,
            value,
            location,
        } => match location {
            ApiKeyLocation::Header => set_default_header(&mut headers, &i(key), &i(value)),
            ApiKeyLocation::Query => {
                let pair: String = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair(&i(key), &i(value))
                    .finish();
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&pair);
            }
        },
    }

    let script_body = view.body.as_deref();
    let body = match &req.body {
        Body::None => PreparedBody::None,
        Body::Raw { text, content_type } => {
            if let Some(ct) = content_type {
                set_default_header(&mut headers, "Content-Type", &i(ct));
            } else {
                set_default_header(&mut headers, "Content-Type", "text/plain");
            }
            PreparedBody::Bytes(i(script_body.unwrap_or(text)).into_bytes())
        }
        Body::Json { text } => {
            set_default_header(&mut headers, "Content-Type", "application/json");
            PreparedBody::Bytes(i(script_body.unwrap_or(text)).into_bytes())
        }
        Body::Graphql { query, variables } => {
            set_default_header(&mut headers, "Content-Type", "application/json");
            let vars_json = match variables.as_deref().map(&i) {
                Some(v) if !v.trim().is_empty() => serde_json::from_str::<serde_json::Value>(&v)
                    .map_err(|e| {
                        HttpError::Invalid(format!("GraphQL variables are not valid JSON: {e}"))
                    })?,
                _ => serde_json::Value::Object(Default::default()),
            };
            let payload = serde_json::json!({ "query": i(script_body.unwrap_or(query)), "variables": vars_json });
            PreparedBody::Bytes(payload.to_string().into_bytes())
        }
        Body::FormUrlencoded { fields } => {
            set_default_header(
                &mut headers,
                "Content-Type",
                "application/x-www-form-urlencoded",
            );
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for f in fields.iter().filter(|f| f.enabled) {
                ser.append_pair(&i(&f.key), &i(&f.value));
            }
            PreparedBody::Bytes(ser.finish().into_bytes())
        }
        Body::Multipart { parts } => {
            let mut out = Vec::new();
            for p in parts.iter().filter(|p| p.enabled) {
                match &p.file {
                    Some(file) => {
                        let path = base_dir.join(i(file));
                        let value = std::fs::read(&path).map_err(|e| {
                            HttpError::Invalid(format!("cannot read {}: {e}", path.display()))
                        })?;
                        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                        out.push(PreparedPart {
                            key: i(&p.key),
                            value,
                            file_name,
                        });
                    }
                    None => out.push(PreparedPart {
                        key: i(&p.key),
                        value: i(&p.value).into_bytes(),
                        file_name: None,
                    }),
                }
            }
            PreparedBody::Multipart(out)
        }
        Body::Binary { path } => {
            let path = base_dir.join(i(path));
            set_default_header(&mut headers, "Content-Type", "application/octet-stream");
            PreparedBody::Bytes(
                std::fs::read(&path).map_err(|e| {
                    HttpError::Invalid(format!("cannot read {}: {e}", path.display()))
                })?,
            )
        }
    };

    Ok(PreparedRequest {
        method: i(&view.method).to_uppercase(),
        url,
        headers,
        body,
    })
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// Sends prepared requests. Cheap to clone; shares connection pools and
/// one cookie jar across all requests (like a browser session).
#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Inner>,
}

struct Inner {
    jar: Arc<reqwest::cookie::Jar>,
    clients: Mutex<HashMap<(bool, bool), reqwest::Client>>,
    default_timeout: Option<Duration>,
    user_agent: String,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(None)
    }
}

impl HttpClient {
    pub fn new(default_timeout: Option<Duration>) -> Self {
        Self {
            inner: Arc::new(Inner {
                jar: Arc::new(reqwest::cookie::Jar::default()),
                clients: Mutex::new(HashMap::new()),
                default_timeout,
                user_agent: format!("Rigel/{}", env!("CARGO_PKG_VERSION")),
            }),
        }
    }

    fn client(
        &self,
        follow_redirects: bool,
        verify_tls: bool,
    ) -> Result<reqwest::Client, HttpError> {
        let mut clients = self.inner.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = clients.get(&(follow_redirects, verify_tls)) {
            return Ok(c.clone());
        }
        let client = reqwest::Client::builder()
            .cookie_provider(self.inner.jar.clone())
            .redirect(if follow_redirects {
                reqwest::redirect::Policy::limited(10)
            } else {
                reqwest::redirect::Policy::none()
            })
            .tls_danger_accept_invalid_certs(!verify_tls)
            .user_agent(self.inner.user_agent.clone())
            .build()
            .map_err(|e| HttpError::Transport(error_chain(&e)))?;
        clients.insert((follow_redirects, verify_tls), client.clone());
        Ok(client)
    }

    pub async fn send(
        &self,
        req: &PreparedRequest,
        settings: &RequestSettings,
    ) -> Result<HttpResponse, HttpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|_| HttpError::Invalid(format!("invalid method {:?}", req.method)))?;
        let url = reqwest::Url::parse(&req.url)
            .map_err(|e| HttpError::Invalid(format!("invalid URL {:?}: {e}", req.url)))?;
        let client = self.client(settings.follow_redirects, settings.verify_tls)?;

        let mut builder = client.request(method, url);
        for h in &req.headers {
            builder = builder.header(h.key.as_str(), h.value.as_str());
        }
        builder = match &req.body {
            PreparedBody::None => builder,
            PreparedBody::Bytes(b) => builder.body(b.clone()),
            PreparedBody::Multipart(parts) => {
                let mut form = reqwest::multipart::Form::new();
                for p in parts {
                    let mut part = reqwest::multipart::Part::bytes(p.value.clone());
                    if let Some(name) = &p.file_name {
                        part = part.file_name(name.clone());
                    }
                    form = form.part(p.key.clone(), part);
                }
                builder.multipart(form)
            }
        };
        let timeout = settings
            .timeout_ms
            .map(Duration::from_millis)
            .or(self.inner.default_timeout);

        let start = Instant::now();
        let fut = async {
            let resp = builder.send().await?;
            let headers_ms = start.elapsed().as_millis() as u64;
            let status = resp.status();
            let http_version = format!("{:?}", resp.version());
            let final_url = resp.url().to_string();
            let headers = resp
                .headers()
                .iter()
                .map(|(k, v)| Header {
                    key: k.as_str().to_owned(),
                    value: String::from_utf8_lossy(v.as_bytes()).into_owned(),
                })
                .collect();
            let body = resp.bytes().await?;
            Ok::<_, reqwest::Error>(HttpResponse {
                status: status.as_u16(),
                status_text: status.canonical_reason().unwrap_or("").to_owned(),
                http_version,
                final_url,
                headers,
                body,
                timing: Timing {
                    headers_ms,
                    total_ms: start.elapsed().as_millis() as u64,
                },
            })
        };

        let result = match timeout {
            Some(t) => tokio::time::timeout(t, fut)
                .await
                .map_err(|_| HttpError::Timeout(t.as_millis() as u64))?,
            None => fut.await,
        };
        result.map_err(|e| HttpError::Transport(error_chain(&e)))
    }
}

/// Flatten an error and its sources into one readable line.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let s_msg = s.to_string();
        if !msg.contains(&s_msg) {
            msg.push_str(": ");
            msg.push_str(&s_msg);
        }
        src = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{KeyValue, MultipartPart};

    fn vars() -> VariableScopes {
        let mut v = VariableScopes::default();
        v.environment
            .insert("base".into(), "https://api.example.com".into());
        v.environment.insert("token".into(), "t0k".into());
        v.environment.insert("name".into(), "Ada Lovelace".into());
        v
    }

    fn prep(req: &Request, auth: &Auth) -> PreparedRequest {
        prepare(req, &script_view(req), auth, &vars(), Path::new(".")).unwrap()
    }

    #[test]
    fn url_params_headers_and_bearer() {
        let mut r = Request::new("x", "get", "{{base}}/users");
        r.params = vec![
            KeyValue::new("q", "{{name}}"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("off", "1")
            },
        ];
        r.headers = vec![KeyValue::new("X-Trace", "1")];
        let p = prep(
            &r,
            &Auth::Bearer {
                token: "{{token}}".into(),
            },
        );
        assert_eq!(p.method, "GET");
        assert_eq!(p.url, "https://api.example.com/users?q=Ada Lovelace");
        assert_eq!(
            p.headers,
            vec![
                Header {
                    key: "X-Trace".into(),
                    value: "1".into()
                },
                Header {
                    key: "Authorization".into(),
                    value: "Bearer t0k".into()
                },
            ]
        );
    }

    #[test]
    fn explicit_header_beats_auth_and_api_key_in_query() {
        let mut r = Request::new("x", "GET", "example.com/a?x=1");
        r.headers = vec![KeyValue::new("authorization", "Custom")];
        let p = prep(
            &r,
            &Auth::Basic {
                username: "u".into(),
                password: "p".into(),
            },
        );
        assert_eq!(p.headers.len(), 1);
        assert_eq!(p.url, "http://example.com/a?x=1");

        let p = prep(
            &Request::new("x", "GET", "{{base}}"),
            &Auth::ApiKey {
                key: "api key".into(),
                value: "{{token}}".into(),
                location: ApiKeyLocation::Query,
            },
        );
        assert_eq!(p.url, "https://api.example.com?api+key=t0k");
    }

    #[test]
    fn bodies() {
        let mut r = Request::new("x", "POST", "{{base}}");
        r.body = Body::Json {
            text: r#"{"name": "{{name}}"}"#.into(),
        };
        let p = prep(&r, &Auth::None);
        assert_eq!(
            p.body,
            PreparedBody::Bytes(br#"{"name": "Ada Lovelace"}"#.to_vec())
        );
        assert!(p.headers.iter().any(|h| h.value == "application/json"));

        r.body = Body::FormUrlencoded {
            fields: vec![KeyValue::new("n", "{{name}}"), KeyValue::new("a&b", "c=d")],
        };
        assert_eq!(
            prep(&r, &Auth::None).body,
            PreparedBody::Bytes(b"n=Ada+Lovelace&a%26b=c%3Dd".to_vec())
        );

        r.body = Body::Graphql {
            query: "{ me { id } }".into(),
            variables: Some(r#"{"n": "{{name}}"}"#.into()),
        };
        let PreparedBody::Bytes(b) = prep(&r, &Auth::None).body else {
            panic!()
        };
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["variables"]["n"], "Ada Lovelace");

        r.body = Body::Multipart {
            parts: vec![MultipartPart {
                key: "k".into(),
                value: "{{token}}".into(),
                file: None,
                enabled: true,
            }],
        };
        assert_eq!(
            prep(&r, &Auth::None).body,
            PreparedBody::Multipart(vec![PreparedPart {
                key: "k".into(),
                value: b"t0k".to_vec(),
                file_name: None
            }])
        );
    }

    #[test]
    fn script_modified_body_wins() {
        let mut r = Request::new("x", "POST", "{{base}}");
        r.body = Body::Json { text: "{}".into() };
        let mut view = script_view(&r);
        view.body = Some(r#"{"changed": "{{token}}"}"#.into());
        let p = prepare(&r, &view, &Auth::None, &vars(), Path::new(".")).unwrap();
        assert_eq!(
            p.body,
            PreparedBody::Bytes(br#"{"changed": "t0k"}"#.to_vec())
        );
    }
}
