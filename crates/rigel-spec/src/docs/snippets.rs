//! Request snippets (curl, JavaScript, Python) for an operation, produced by
//! `rigel-codegen` from a request synthesized out of the spec.

use bytes::Bytes;
use rigel_codegen::{CodegenOptions, Target, generate};
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_script::Header;
use serde_json::Value;

use crate::model::{OperationRef, Spec};
use crate::sample::sample;

const TARGETS: [(&str, Target); 3] = [
    ("curl", Target::CurlBash),
    ("JavaScript", Target::JavascriptFetch),
    ("Python", Target::PythonRequests),
];

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(a) => a.first().map(scalar).unwrap_or_default(),
        other => other.to_string(),
    }
}

fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `(label, code)` for each snippet target.
pub fn for_operation(spec: &Spec, op: &OperationRef) -> Vec<(String, String)> {
    let Some(req) = build(spec, op) else {
        return Vec::new();
    };
    let opts = CodegenOptions::default();
    TARGETS
        .iter()
        .map(|(label, t)| ((*label).to_owned(), generate(&req, *t, &opts)))
        .collect()
}

fn param_value(spec: &Spec, file: &str, p: &Value) -> String {
    if let Some(e) = p.get("example") {
        return scalar(e);
    }
    let schema = p.get("schema").unwrap_or(p);
    let v = sample(spec, file, schema);
    if v.is_null() {
        "value".into()
    } else {
        scalar(&v)
    }
}

fn build(spec: &Spec, op: &OperationRef) -> Option<PreparedRequest> {
    let base = spec
        .servers()
        .first()
        .map(|s| s.url.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| "https://api.example.com".to_owned());
    let mut path = op.path.to_owned();
    let mut query: Vec<(String, String)> = Vec::new();
    let mut headers: Vec<Header> = Vec::new();
    let mut body_schema: Option<(String, Value, String)> = None;
    for p in spec.parameters_of(op) {
        let name = p.get("name").and_then(Value::as_str).unwrap_or("");
        let val = param_value(spec, &op.file, p);
        match p.get("in").and_then(Value::as_str) {
            Some("path") => path = path.replace(&format!("{{{name}}}"), &encode_component(&val)),
            Some("query") if p.get("required") == Some(&Value::Bool(true)) => {
                query.push((name.to_owned(), val));
            }
            Some("header") if p.get("required") == Some(&Value::Bool(true)) => {
                headers.push(Header {
                    key: name.to_owned(),
                    value: val,
                });
            }
            Some("body") => {
                if let Some(s) = p.get("schema") {
                    body_schema = Some(("application/json".into(), s.clone(), op.file.clone()));
                }
            }
            _ => {}
        }
    }
    if let Some(rb) = op.op.get("requestBody")
        && let Ok((f, rb)) = spec.deref(&op.file, rb)
        && let Some(Value::Object(c)) = rb.get("content")
    {
        let pick = c
            .iter()
            .find(|(m, _)| m.contains("json"))
            .or_else(|| c.iter().next());
        if let Some((mime, media)) = pick {
            let schema = media.get("schema").cloned().unwrap_or(Value::Null);
            let example = media.get("example").cloned().or_else(|| {
                media
                    .get("examples")
                    .and_then(Value::as_object)
                    .and_then(|m| m.values().next())
                    .and_then(|e| spec.deref(&f, e).ok())
                    .and_then(|(_, e)| e.get("value").cloned())
            });
            let value = example.unwrap_or_else(|| sample(spec, &f, &schema));
            body_schema = Some((mime.clone(), value, String::new()));
        }
    } else if let Some((_, s, f)) = body_schema.take() {
        body_schema = Some((
            "application/json".into(),
            sample(spec, &f, &s),
            String::new(),
        ));
    }

    // Auth
    let mut auth_query: Option<(String, String)> = None;
    if let Some(h) = auth(spec, op, &mut auth_query) {
        headers.push(h);
    }
    query.extend(auth_query);

    // Accept
    if let Some(Value::Object(resps)) = op.op.get("responses")
        && let Some((_, r)) = resps.iter().find(|(c, _)| c.starts_with('2'))
        && let Ok((_, rv)) = spec.deref(&op.file, r)
        && let Some(Value::Object(c)) = rv.get("content")
        && let Some(m) = c.keys().next()
    {
        headers.push(Header {
            key: "Accept".into(),
            value: m.clone(),
        });
    }

    let body = match body_schema {
        None => PreparedBody::None,
        Some((mime, value, _)) => {
            headers.push(Header {
                key: "Content-Type".into(),
                value: mime.clone(),
            });
            if mime.contains("x-www-form-urlencoded") {
                let text = match &value {
                    Value::Object(m) => m
                        .iter()
                        .map(|(k, v)| {
                            format!("{}={}", encode_component(k), encode_component(&scalar(v)))
                        })
                        .collect::<Vec<_>>()
                        .join("&"),
                    other => scalar(other),
                };
                PreparedBody::Bytes(Bytes::from(text))
            } else if mime.contains("json") || mime.contains("+") {
                PreparedBody::Bytes(Bytes::from(
                    serde_json::to_string_pretty(&value).unwrap_or_default(),
                ))
            } else {
                PreparedBody::Bytes(Bytes::from(scalar(&value)))
            }
        }
    };

    let mut url = format!("{base}{path}");
    if !query.is_empty() {
        url.push('?');
        url.push_str(
            &query
                .iter()
                .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
                .collect::<Vec<_>>()
                .join("&"),
        );
    }
    Some(PreparedRequest {
        method: op.method.to_uppercase(),
        url,
        headers,
        body,
    })
}

/// Placeholder credentials for the first security requirement that applies.
fn auth(spec: &Spec, op: &OperationRef, query: &mut Option<(String, String)>) -> Option<Header> {
    let reqs = op
        .op
        .get("security")
        .or_else(|| spec.main.value.get("security"))?
        .as_array()?;
    let first = reqs
        .iter()
        .filter_map(Value::as_object)
        .find(|o| !o.is_empty())?;
    let name = first.keys().next()?;
    let ptr = if spec.dialect.is_oas3() {
        format!(
            "/components/securitySchemes/{}",
            crate::source::escape(name)
        )
    } else {
        format!("/securityDefinitions/{}", crate::source::escape(name))
    };
    let scheme = crate::model::get_pointer(&spec.main.value, &ptr)?;
    match scheme.get("type").and_then(Value::as_str)? {
        "http" => {
            let s = scheme
                .get("scheme")
                .and_then(Value::as_str)
                .unwrap_or("bearer");
            let v = if s.eq_ignore_ascii_case("basic") {
                "Basic <credentials>".to_owned()
            } else {
                "Bearer <token>".to_owned()
            };
            Some(Header {
                key: "Authorization".into(),
                value: v,
            })
        }
        "basic" => Some(Header {
            key: "Authorization".into(),
            value: "Basic <credentials>".into(),
        }),
        "oauth2" | "openIdConnect" => Some(Header {
            key: "Authorization".into(),
            value: "Bearer <access_token>".into(),
        }),
        "apiKey" => {
            let n = scheme.get("name").and_then(Value::as_str)?.to_owned();
            match scheme.get("in").and_then(Value::as_str) {
                Some("header") => Some(Header {
                    key: n,
                    value: "<api_key>".into(),
                }),
                Some("query") => {
                    *query = Some((n, "<api_key>".into()));
                    None
                }
                _ => None,
            }
        }
        _ => None,
    }
}
