//! No-code response extraction: `[[extract]]` rules on a request pull a value
//! out of the response into a variable, so the next request can use it as
//! `{{name}}` without a script. Applied by the engine after each response,
//! before the post-response test scripts run.

use rigel_model::{Extract, ExtractFrom, ExtractScope};
use rigel_script::{Header, VariableScopes};
use serde_json::Value;

/// What one rule did, for logs and the desktop's Variables view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    pub name: String,
    pub scope: ExtractScope,
    /// The value set, or why nothing was set.
    pub outcome: Result<String, String>,
}

/// Apply `rules` to a response, writing each found value into `vars`.
/// A rule that finds nothing leaves the variable alone and reports why.
pub fn apply(
    rules: &[Extract],
    status: u16,
    headers: &[Header],
    body: &[u8],
    vars: &mut VariableScopes,
) -> Vec<Extracted> {
    let mut out = Vec::with_capacity(rules.len());
    let mut parsed: Option<Option<Value>> = None;
    for rule in rules {
        if rule.name.trim().is_empty() {
            continue;
        }
        let found = match rule.from {
            ExtractFrom::Status => Ok(status.to_string()),
            ExtractFrom::Header => headers
                .iter()
                .find(|h| h.key.eq_ignore_ascii_case(rule.path.trim()))
                .map(|h| h.value.clone())
                .ok_or_else(|| format!("no header {:?} in the response", rule.path)),
            ExtractFrom::Regex => by_regex(&rule.path, &String::from_utf8_lossy(body)),
            ExtractFrom::Json => {
                let doc = parsed
                    .get_or_insert_with(|| serde_json::from_slice::<Value>(body).ok())
                    .as_ref();
                match doc {
                    None => Err("the response body is not JSON".to_owned()),
                    Some(v) => lookup(v, &rule.path)
                        .map(text_of)
                        .ok_or_else(|| format!("no value at {:?}", rule.path)),
                }
            }
        };
        if let Ok(v) = &found {
            let map = match rule.scope {
                ExtractScope::Environment => &mut vars.environment,
                ExtractScope::Collection => &mut vars.collection,
                ExtractScope::Global => &mut vars.globals,
            };
            map.insert(rule.name.clone(), v.clone());
            // A stale local copy would shadow the fresh value.
            vars.local.shift_remove(&rule.name);
        }
        out.push(Extracted {
            name: rule.name.clone(),
            scope: rule.scope,
            outcome: found,
        });
    }
    out
}

fn by_regex(pattern: &str, text: &str) -> Result<String, String> {
    let re = regex::Regex::new(pattern).map_err(|e| format!("invalid regex: {e}"))?;
    let caps = re
        .captures(text)
        .ok_or_else(|| format!("regex {pattern:?} did not match"))?;
    Ok(caps
        .get(1)
        .or_else(|| caps.get(0))
        .map(|m| m.as_str().to_owned())
        .unwrap_or_default())
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Resolve `data.items[0].id`, `$.a['b c']` or `[0].x` against `v`.
pub fn lookup<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let mut cur = v;
    let b = p.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'.' => i += 1,
            b'[' => {
                let end = p[i..].find(']')? + i;
                let inner = p[i + 1..end].trim();
                if let Some(q) = inner
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
                    .or_else(|| inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                {
                    cur = cur.get(q)?;
                } else {
                    cur = cur.get(inner.parse::<usize>().ok()?)?;
                }
                i = end + 1;
            }
            _ => {
                let end = p[i..].find(['.', '[']).map(|n| n + i).unwrap_or(b.len());
                let key = &p[i..end];
                cur = match cur {
                    Value::Object(m) => m.get(key)?,
                    Value::Array(a) => a.get(key.parse::<usize>().ok()?)?,
                    _ => return None,
                };
                i = end;
            }
        }
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, from: ExtractFrom, path: &str, scope: ExtractScope) -> Extract {
        Extract {
            name: name.into(),
            from,
            path: path.into(),
            scope,
        }
    }

    #[test]
    fn json_path_forms() {
        let v: Value =
            serde_json::from_str(r#"{"data":{"token":"abc","items":[{"id":7},{"id":8}]},"a b":1}"#)
                .unwrap();
        assert_eq!(lookup(&v, "data.token").unwrap(), "abc");
        assert_eq!(lookup(&v, "$.data.items[1].id").unwrap(), 8);
        assert_eq!(lookup(&v, "data.items.0.id").unwrap(), 7);
        assert_eq!(lookup(&v, "$['a b']").unwrap(), 1);
        assert!(lookup(&v, "data.nope").is_none());
        assert!(lookup(&v, "data.items[9]").is_none());
        assert_eq!(lookup(&v, "$").unwrap(), &v);
    }

    #[test]
    fn rules_write_the_chosen_scope() {
        let headers = vec![Header {
            key: "X-Request-Id".into(),
            value: "r-1".into(),
        }];
        let mut vars = VariableScopes::default();
        vars.local.insert("token".into(), "stale".into());
        let rules = vec![
            rule(
                "token",
                ExtractFrom::Json,
                "data.token",
                ExtractScope::Environment,
            ),
            rule(
                "rid",
                ExtractFrom::Header,
                "x-request-id",
                ExtractScope::Collection,
            ),
            rule("code", ExtractFrom::Status, "", ExtractScope::Global),
            rule(
                "num",
                ExtractFrom::Regex,
                r#""n":(\d+)"#,
                ExtractScope::Environment,
            ),
            rule(
                "missing",
                ExtractFrom::Json,
                "data.none",
                ExtractScope::Environment,
            ),
        ];
        let body = br#"{"data":{"token":"T0K"},"n":42}"#;
        let out = apply(&rules, 201, &headers, body, &mut vars);
        assert_eq!(vars.environment["token"], "T0K");
        assert!(!vars.local.contains_key("token"));
        assert_eq!(vars.collection["rid"], "r-1");
        assert_eq!(vars.globals["code"], "201");
        assert_eq!(vars.environment["num"], "42");
        assert!(!vars.environment.contains_key("missing"));
        assert_eq!(out.len(), 5);
        assert!(out[4].outcome.is_err());
    }

    #[test]
    fn non_json_body_and_bad_regex_report_errors() {
        let mut vars = VariableScopes::default();
        let rules = vec![
            rule("a", ExtractFrom::Json, "x", ExtractScope::Environment),
            rule("b", ExtractFrom::Regex, "(", ExtractScope::Environment),
        ];
        let out = apply(&rules, 200, &[], b"plain", &mut vars);
        assert!(out.iter().all(|e| e.outcome.is_err()));
        assert!(vars.environment.is_empty());
    }
}
