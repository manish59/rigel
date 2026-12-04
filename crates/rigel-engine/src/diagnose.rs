//! Pre-send diagnostics: problems that would otherwise go out on the wire
//! silently (a template that fails to evaluate is sent as written; a secret
//! with no value is sent as an empty string). Each becomes a run warning.

use std::collections::BTreeSet;

use rigel_model::{Auth, Body, Request};
use rigel_script::{ScriptRequest, VariableScopes};

use crate::single::RuntimeLog;
use crate::template::{TemplateCtx, preview};

/// Record warnings for `req` (after its pre-request scripts) on `log`.
/// Warnings are deduplicated per run: one per request for template errors,
/// one per secret for empty secrets.
pub(crate) fn check_request(
    req: &Request,
    view: &ScriptRequest,
    auth: &Auth,
    vars: &VariableScopes,
    secret_keys: &BTreeSet<String>,
    log: &RuntimeLog,
) {
    let texts = request_texts(req, view);
    if let Some(w) = template_warning(&req.name, &texts, vars) {
        log.warn(&w);
    }
    if secret_keys.is_empty() {
        return;
    }
    // Auth fields are scanned as their serialized form: `{{name}}` survives
    // JSON escaping, and only names are read from it.
    let auth_text = serde_json::to_string(auth).unwrap_or_default();
    let all = texts
        .iter()
        .map(|(_, t)| *t)
        .chain(std::iter::once(auth_text.as_str()));
    for key in empty_secrets(all, secret_keys, vars) {
        log.warn(&empty_secret_message(&key));
    }
}

/// The texts of a request that are interpolated before sending, with where
/// each came from.
fn request_texts<'a>(req: &'a Request, view: &'a ScriptRequest) -> Vec<(&'static str, &'a str)> {
    let mut out: Vec<(&'static str, &'a str)> = vec![("URL", view.url.as_str())];
    for h in &view.headers {
        out.push(("header", h.key.as_str()));
        out.push(("header", h.value.as_str()));
    }
    match (&req.body, view.body.as_deref()) {
        (Body::None, Some(t))
        | (Body::Raw { .. }, Some(t))
        | (Body::Json { .. }, Some(t))
        | (Body::Graphql { .. }, Some(t)) => out.push(("body", t)),
        (Body::Raw { text, .. }, None) | (Body::Json { text }, None) => {
            out.push(("body", text.as_str()));
        }
        (Body::Graphql { query, .. }, None) => out.push(("body", query.as_str())),
        (Body::FormUrlencoded { fields }, _) => {
            for f in fields.iter().filter(|f| f.enabled) {
                out.push(("body", f.key.as_str()));
                out.push(("body", f.value.as_str()));
            }
        }
        (Body::Multipart { parts }, _) => {
            for p in parts.iter().filter(|p| p.enabled && p.file.is_none()) {
                out.push(("body", p.value.as_str()));
            }
        }
        _ => {}
    }
    if let Body::Graphql {
        variables: Some(v), ..
    } = &req.body
    {
        out.push(("GraphQL variables", v.as_str()));
    }
    out
}

/// The first template error in `texts`, as a warning naming the request.
fn template_warning(
    request: &str,
    texts: &[(&'static str, &str)],
    vars: &VariableScopes,
) -> Option<String> {
    for (place, text) in texts {
        if !(text.contains("{{") || text.contains("{%")) {
            continue;
        }
        // A fresh seeded context: checking must not draw from the run's stream.
        if let Err(e) = preview(text, vars, &TemplateCtx::with_seed(Some(0))) {
            let line = e.line.map(|l| format!(" (line {l})")).unwrap_or_default();
            return Some(format!(
                "request {request:?}: template error in the {place}{line}: {}; \
                 it was sent without evaluating the template",
                e.message
            ));
        }
    }
    None
}

/// Secret-flagged names referenced as `{{name}}` in `texts` whose value is empty.
fn empty_secrets<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    secret_keys: &BTreeSet<String>,
    vars: &VariableScopes,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for text in texts {
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            let after = &rest[start + 2..];
            let Some(end) = crate::vars::find_close(after) else {
                break;
            };
            let name = after[..end].trim();
            if secret_keys.contains(name) && vars.resolve(name) == Some("") {
                out.insert(name.to_owned());
            }
            rest = &after[end + 2..];
        }
    }
    out
}

fn empty_secret_message(key: &str) -> String {
    let env: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "secret {key:?} has no value and is sent as an empty string \
         (CLI: set RIGEL_SECRET_{env} or pass -e {key}=...)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_script::Header;

    fn view(url: &str, body: Option<&str>) -> ScriptRequest {
        ScriptRequest {
            method: "POST".into(),
            url: url.into(),
            headers: vec![Header {
                key: "X-Api-Key".into(),
                value: "{{api_key}}".into(),
            }],
            body: body.map(str::to_owned),
        }
    }

    fn request(body: Body) -> Request {
        let mut r = Request::new("Create", "POST", "http://x");
        r.body = body;
        r
    }

    fn vars() -> VariableScopes {
        let mut v = VariableScopes::default();
        v.environment.insert("api_key".into(), String::new());
        v.environment.insert("host".into(), "h".into());
        v
    }

    fn warnings(req: &Request, view: &ScriptRequest, keys: &[&str]) -> Vec<String> {
        let log = RuntimeLog::default();
        let keys: BTreeSet<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        check_request(req, view, &Auth::None, &vars(), &keys, &log);
        log.finish().warnings
    }

    #[test]
    fn broken_expression_warns_once_with_the_place() {
        let req = request(Body::Json {
            text: "{\n \"n\": {{ 1 + }}\n}".into(),
        });
        let w = warnings(&req, &view("http://{{host}}/x", None), &[]);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("\"Create\""), "{}", w[0]);
        assert!(w[0].contains("in the body (line 2)"), "{}", w[0]);
    }

    #[test]
    fn valid_templates_do_not_warn() {
        let req = request(Body::Json {
            text: r#"{"n": {{ 1 + 1 }}, "d": {{ {"a":1}|tojson }}, "m": "{{missing}}"}"#.into(),
        });
        assert!(warnings(&req, &view("http://{{host}}/x", None), &[]).is_empty());
    }

    #[test]
    fn empty_secret_warns_once_per_secret() {
        let req = request(Body::Json {
            text: r#"{"k": "{{ api_key }}"}"#.into(),
        });
        let w = warnings(&req, &view("http://{{host}}/x", None), &["api_key", "host"]);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("RIGEL_SECRET_API_KEY"), "{}", w[0]);
        // Not a secret: no warning.
        assert!(warnings(&req, &view("http://x", None), &["other"]).is_empty());
    }

    #[test]
    fn empty_secret_in_auth_warns() {
        let log = RuntimeLog::default();
        let keys: BTreeSet<String> = ["tok".to_owned()].into();
        let mut v = vars();
        v.environment.insert("tok".into(), String::new());
        let auth = Auth::Bearer {
            token: "{{tok}}".into(),
        };
        let req = request(Body::None);
        let view = ScriptRequest {
            url: "http://x".into(),
            ..ScriptRequest::default()
        };
        check_request(&req, &view, &auth, &v, &keys, &log);
        assert_eq!(log.finish().warnings.len(), 1);
    }
}
