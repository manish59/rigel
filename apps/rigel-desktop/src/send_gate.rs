//! Blocks an HTTP send whose `{{variables}}` nothing can set at send time.
//!
//! A variable may still be set when the request runs: by a pre-request script
//! (on the request, an ancestor folder or the collection), a collection or
//! global variable, the active environment, a dynamic variable (`$guid`) or a
//! template expression with a default. Only when none of these applies is the
//! send refused, with the same message as message items. The CLI keeps its own
//! behaviour (it sends the literal text).

use rigel_model::{Auth, Body, Collection, Folder, Item, Request};
use rigel_script::VariableScopes;

use crate::panels::protocols::model::leftover_vars;

/// True when a pre-request script runs before `req`: its own, or one on the
/// collection or a folder of `chain` (a skeleton holding only the ancestors).
pub fn has_pre_request(req: &Request, chain: &Collection) -> bool {
    fn has(s: &Option<rigel_model::Script>) -> bool {
        s.as_ref().is_some_and(|s| !s.code.trim().is_empty())
    }
    fn folder(f: &Folder) -> bool {
        has(&f.scripts.pre_request)
            || f.items.iter().any(|i| match i {
                Item::Folder(sub) => folder(sub),
                Item::Request(_) => false,
            })
    }
    has(&req.scripts.pre_request) || has(&chain.meta.scripts.pre_request) || folder(&chain.root)
}

/// Names of `{{variables}}` in what `req` sends (URL, query, path values,
/// headers, body, effective auth) that nothing can set: empty when a
/// pre-request script runs (`scripted`) or every name resolves in `scopes`
/// (dynamic variables and template expressions included).
pub fn unset_vars(
    req: &Request,
    inherited_auth: &Auth,
    scripted: bool,
    scopes: &VariableScopes,
) -> Vec<String> {
    if scripted {
        return Vec::new();
    }
    let mut texts: Vec<&str> = vec![&req.url];
    for kv in req.params.iter().chain(&req.headers).filter(|k| k.enabled) {
        texts.push(&kv.key);
        texts.push(&kv.value);
    }
    for kv in &req.path_vars {
        texts.push(&kv.value);
    }
    match &req.body {
        Body::None => {}
        Body::Raw { text, .. } | Body::Json { text } => texts.push(text),
        Body::FormUrlencoded { fields } => {
            for kv in fields.iter().filter(|k| k.enabled) {
                texts.push(&kv.key);
                texts.push(&kv.value);
            }
        }
        Body::Multipart { parts } => {
            for p in parts.iter().filter(|p| p.enabled) {
                texts.push(&p.key);
                match &p.file {
                    Some(f) => texts.push(f),
                    None => texts.push(&p.value),
                }
            }
        }
        Body::Graphql { query, variables } => {
            texts.push(query);
            if let Some(v) = variables {
                texts.push(v);
            }
        }
        Body::Binary { path, .. } => texts.push(path),
    }
    let auth = if req.auth.is_inherit() {
        inherited_auth
    } else {
        &req.auth
    };
    let mut auth_texts = Vec::new();
    if let Ok(v) = serde_json::to_value(auth) {
        strings(&v, &mut auth_texts);
    }
    let resolved: Vec<String> = texts
        .into_iter()
        .chain(auth_texts.iter().map(String::as_str))
        .filter(|t| t.contains("{{"))
        .map(|t| rigel_engine::interpolate(t, scopes))
        .collect();
    let refs: Vec<&str> = resolved.iter().map(String::as_str).collect();
    leftover_vars(&refs)
}

fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) if s.contains("{{") => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(m) => m.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{KeyValue, Script, Scripts};

    fn req_with_header(v: &str) -> Request {
        let mut r = Request::new("r", "GET", "http://127.0.0.1/{{path}}");
        r.headers.push(KeyValue::new("Authorization", v));
        r
    }

    fn scopes(pairs: &[(&str, &str)]) -> VariableScopes {
        let mut s = VariableScopes::default();
        for (k, v) in pairs {
            s.environment.insert((*k).into(), (*v).into());
        }
        s
    }

    fn script(code: &str) -> Option<Script> {
        Some(Script {
            lang: Default::default(),
            code: code.into(),
        })
    }

    #[test]
    fn unset_variable_blocks() {
        let r = req_with_header("Bearer {{token}}");
        let left = unset_vars(&r, &Auth::None, false, &scopes(&[("path", "x")]));
        assert_eq!(left, ["token"]);
        let msg = crate::panels::protocols::model::unresolved_error(&left).unwrap();
        assert_eq!(
            msg,
            "Variable token is not set. Select an environment or define it."
        );
    }

    #[test]
    fn every_scope_counts() {
        let r = req_with_header("Bearer {{token}}");
        let mut s = scopes(&[("path", "x")]);
        s.collection.insert("token".into(), "c".into());
        assert!(unset_vars(&r, &Auth::None, false, &s).is_empty());
        let mut s = scopes(&[("path", "x")]);
        s.globals.insert("token".into(), "g".into());
        assert!(unset_vars(&r, &Auth::None, false, &s).is_empty());
        let s = scopes(&[("path", "x"), ("token", "e")]);
        assert!(unset_vars(&r, &Auth::None, false, &s).is_empty());
    }

    #[test]
    fn a_pre_request_script_may_set_it() {
        let r = req_with_header("Bearer {{token}}");
        assert!(unset_vars(&r, &Auth::None, true, &VariableScopes::default()).is_empty());
    }

    #[test]
    fn dynamic_variables_and_defaults_resolve() {
        let s = scopes(&[("path", "x")]);
        let r = req_with_header("{{$guid}}");
        assert!(unset_vars(&r, &Auth::None, false, &s).is_empty());
        let r = req_with_header("{{ token | default(\"anon\") }}");
        assert!(unset_vars(&r, &Auth::None, false, &s).is_empty());
    }

    #[test]
    fn body_query_and_inherited_auth_are_checked() {
        let s = scopes(&[("path", "x")]);
        let mut r = Request::new("r", "POST", "http://h/{{path}}");
        r.params.push(KeyValue::new("q", "{{query}}"));
        r.body = Body::Json {
            text: "{\"id\": \"{{user_id}}\", \"raw\": {{\"a\":1}}}".into(),
        };
        let inherited = Auth::Bearer {
            token: "{{api_key}}".into(),
        };
        assert_eq!(
            unset_vars(&r, &inherited, false, &s),
            ["query", "user_id", "api_key"]
        );
        // Disabled rows are not sent, so they do not block.
        r.params[0].enabled = false;
        r.body = Body::None;
        r.auth = Auth::None;
        assert!(unset_vars(&r, &inherited, false, &s).is_empty());
    }

    #[test]
    fn pre_request_scripts_anywhere_in_the_chain_count() {
        let r = Request::new("r", "GET", "http://h");
        let mut chain = crate::exec::skeleton(std::path::Path::new("/nonexistent"), None);
        assert!(!has_pre_request(&r, &chain));
        chain.meta.scripts.pre_request = script("pm.environment.set('token','x')");
        assert!(has_pre_request(&r, &chain));
        chain.meta.scripts = Scripts::default();
        chain.root.items.push(Item::Folder(Folder {
            name: "a".into(),
            seq: 0,
            path: "a".into(),
            auth: Auth::Inherit,
            scripts: Scripts {
                pre_request: script("x"),
                ..Default::default()
            },
            items: vec![],
        }));
        assert!(has_pre_request(&r, &chain));
        let mut own = r.clone();
        own.scripts.pre_request = script("  ");
        let empty = crate::exec::skeleton(std::path::Path::new("/nonexistent"), None);
        assert!(!has_pre_request(&own, &empty), "blank script sets nothing");
        own.scripts.pre_request = script("pm.variables.set('token','x')");
        assert!(has_pre_request(&own, &empty));
    }
}
