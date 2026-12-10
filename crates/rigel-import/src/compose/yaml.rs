//! Reading a Compose file safely: bounded YAML parsing, Docker's merge rules for override
//! files, `.env` files and `${VAR}` interpolation.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::ComposeError;

/// The largest compose, override or `.env` file read (bytes).
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// Sequence keys of a service that an override file adds to (the others are replaced).
const APPENDED: &[&str] = &["ports", "expose", "env_file", "profiles"];

/// Parse YAML with hard limits: depth, node count, anchors and alias expansion.
pub(super) fn parse_yaml(text: &str, what: &str) -> Result<Value, ComposeError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(ComposeError::TooBig(what.to_owned()));
    }
    let mut budget = serde_saphyr::Budget::default();
    budget.max_depth = 24;
    budget.max_nodes = 50_000;
    budget.max_events = 200_000;
    budget.max_aliases = 200;
    budget.max_anchors = 200;
    budget.max_merge_keys = 200;
    budget.max_documents = 1;
    budget.max_recorded_anchor_events = 50_000;
    budget.max_recorded_anchor_bytes = 2 << 20;
    budget.max_total_scalar_bytes = 4 << 20;
    let mut options = serde_saphyr::Options::default();
    options.budget = Some(budget);
    options.alias_limits.max_total_replayed_events = 50_000;
    options.alias_limits.max_replay_stack_depth = 8;
    options.alias_limits.max_alias_expansions_per_anchor = 50;
    serde_saphyr::from_str_with_options::<Value>(text, options).map_err(|e| {
        let m = e.to_string();
        let lower = m.to_ascii_lowercase();
        if lower.contains("alias") || lower.contains("budget") || lower.contains("anchor") {
            ComposeError::Bomb(what.to_owned())
        } else {
            // The first line only: the full text may quote the file.
            ComposeError::Yaml(what.to_owned(), m.lines().next().unwrap_or("").to_owned())
        }
    })
}

/// Parse a `.env` file: `KEY=value`, `export KEY=value`, quotes, comments. Later lines may
/// refer to earlier ones with `${NAME}`.
pub(super) fn parse_dotenv(text: &str) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            continue;
        }
        let rest = rest.trim_start();
        let value = if let Some(r) = rest.strip_prefix('\'') {
            r.split('\'').next().unwrap_or("").to_owned()
        } else if let Some(r) = rest.strip_prefix('"') {
            let raw = unescape_double(r);
            interpolate(&raw, &|n| out.get(n).cloned(), 0)
        } else {
            let cut = rest
                .match_indices('#')
                .find(|(i, _)| *i == 0 || rest[..*i].ends_with(char::is_whitespace))
                .map_or(rest, |(i, _)| &rest[..i]);
            interpolate(cut.trim_end(), &|n| out.get(n).cloned(), 0)
        };
        out.insert(key.to_owned(), value);
    }
    out
}

/// The text of a double-quoted `.env` value up to the closing quote, escapes resolved.
fn unescape_double(r: &str) -> String {
    let mut s = String::new();
    let mut chars = r.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('r') => s.push('\r'),
                Some('$') => s.push_str("$$"),
                Some(o) => s.push(o),
                None => s.push('\\'),
            },
            c => s.push(c),
        }
    }
    s
}

/// Parse an `env_file`: the same format as `.env`.
pub(super) fn parse_env_file(text: &str) -> Vec<(String, String)> {
    parse_dotenv(text).into_iter().collect()
}

/// Replace `$$`, `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `${VAR:+alt}`,
/// `${VAR+alt}`, `${VAR:?err}` and `${VAR?err}`. A variable with no value (and no default)
/// becomes `{{VAR}}`: a Rigel variable the person fills in. The process environment is
/// never read.
pub fn interpolate(s: &str, vars: &dyn Fn(&str) -> Option<String>, depth: u8) -> String {
    if depth > 8 || !s.contains('$') {
        return s.to_owned();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            Some('$') => {
                out.push('$');
                i += 2;
            }
            Some('{') => match closing_brace(&chars, i + 2) {
                Some(end) => {
                    let inner: String = chars[i + 2..end].iter().collect();
                    out.push_str(&expand_braced(&inner, vars, depth));
                    i = end + 1;
                }
                None => {
                    out.push('$');
                    i += 1;
                }
            },
            Some(c) if c.is_ascii_alphabetic() || *c == '_' => {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let name: String = chars[i + 1..j].iter().collect();
                out.push_str(&match vars(&name) {
                    Some(v) => v,
                    None => format!("{{{{{name}}}}}"),
                });
                i = j;
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// Index of the `}` that closes a `${` whose content starts at `from` (nesting counted).
fn closing_brace(chars: &[char], from: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '$' if chars.get(i + 1) == Some(&'{') => {
                depth += 1;
                i += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn expand_braced(inner: &str, vars: &dyn Fn(&str) -> Option<String>, depth: u8) -> String {
    let name_end = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(inner.len());
    let (name, op) = inner.split_at(name_end);
    if name.is_empty() {
        return format!("${{{inner}}}");
    }
    let value = vars(name);
    let non_empty = value.as_deref().is_some_and(|v| !v.is_empty());
    let unresolved = || format!("{{{{{name}}}}}");
    let arg = |n: usize| interpolate(&op[n..], vars, depth + 1);
    match op {
        "" => value.unwrap_or_else(unresolved),
        _ if op.starts_with(":-") => {
            if non_empty {
                value.unwrap_or_default()
            } else {
                arg(2)
            }
        }
        _ if op.starts_with('-') => value.unwrap_or_else(|| arg(1)),
        _ if op.starts_with(":?") => {
            if non_empty {
                value.unwrap_or_default()
            } else {
                unresolved()
            }
        }
        _ if op.starts_with('?') => value.unwrap_or_else(unresolved),
        _ if op.starts_with(":+") => {
            if non_empty {
                arg(2)
            } else {
                String::new()
            }
        }
        _ if op.starts_with('+') => {
            if value.is_some() {
                arg(1)
            } else {
                String::new()
            }
        }
        _ => format!("${{{inner}}}"),
    }
}

/// Interpolate every string value of `v` (not the keys).
pub(super) fn interpolate_tree(v: &mut Value, vars: &dyn Fn(&str) -> Option<String>) {
    match v {
        Value::String(s) => {
            if s.contains('$') {
                *s = interpolate(s, vars, 0);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| interpolate_tree(x, vars)),
        Value::Object(o) => o.values_mut().for_each(|x| interpolate_tree(x, vars)),
        _ => {}
    }
}

/// A scalar as text (numbers and booleans too); `None` for null, lists and maps.
pub(super) fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Turn `environment` (a `KEY=value` list or a map) into a map; `KEY` alone has no value
/// and is dropped. `env_file` becomes a list of paths.
pub(super) fn normalize_service(svc: &mut Value) {
    let Some(o) = svc.as_object_mut() else {
        return;
    };
    if let Some(env) = o.get_mut("environment") {
        let mut m = Map::new();
        match env {
            Value::Array(a) => {
                for item in a.iter() {
                    if let Some(t) = scalar_text(item)
                        && let Some((k, v)) = t.split_once('=')
                    {
                        m.insert(k.trim().to_owned(), Value::String(v.to_owned()));
                    }
                }
            }
            Value::Object(src) => {
                for (k, v) in src.iter() {
                    if let Some(t) = scalar_text(v) {
                        m.insert(k.clone(), Value::String(t));
                    }
                }
            }
            _ => {}
        }
        *env = Value::Object(m);
    }
    if let Some(ef) = o.get_mut("env_file") {
        let path_of = |m: &Map<String, Value>| m.get("path").cloned().filter(Value::is_string);
        let paths: Vec<Value> = match ef {
            Value::String(s) => vec![Value::String(s.clone())],
            Value::Array(a) => a
                .iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(Value::String(s.clone())),
                    Value::Object(m) => path_of(m),
                    _ => None,
                })
                .collect(),
            Value::Object(m) => path_of(m).into_iter().collect(),
            _ => Vec::new(),
        };
        *ef = Value::Array(paths);
    }
}

/// Merge an override file's service into the base one the way `docker compose` does:
/// maps merge by key, `ports`, `expose`, `env_file` and `profiles` are added to, everything
/// else (including `command`) is replaced.
pub(super) fn merge_service(base: &mut Value, over: Value) {
    let (Some(b), Value::Object(o)) = (base.as_object_mut(), over) else {
        return;
    };
    for (k, v) in o {
        match (b.get_mut(&k), v) {
            (Some(Value::Array(ba)), Value::Array(oa)) if APPENDED.contains(&k.as_str()) => {
                for x in oa {
                    if !ba.contains(&x) {
                        ba.push(x);
                    }
                }
            }
            (Some(Value::Object(bm)), Value::Object(om)) => {
                for (mk, mv) in om {
                    bm.insert(mk, mv);
                }
            }
            (_, v) => {
                b.insert(k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn interpolation_follows_compose() {
        let vars = |n: &str| match n {
            "A" => Some("a".to_owned()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        assert_eq!(interpolate("x-${A}-$A", &vars, 0), "x-a-a");
        assert_eq!(interpolate("${NOPE:-fb}", &vars, 0), "fb");
        assert_eq!(interpolate("${EMPTY:-fb}", &vars, 0), "fb");
        assert_eq!(interpolate("${EMPTY-fb}", &vars, 0), "");
        assert_eq!(interpolate("${A:-${NOPE:-deep}}", &vars, 0), "a");
        assert_eq!(interpolate("${NOPE:-${A}}", &vars, 0), "a");
        assert_eq!(interpolate("${A:+yes}", &vars, 0), "yes");
        assert_eq!(interpolate("${NOPE:+yes}", &vars, 0), "");
        assert_eq!(interpolate("pa$$word", &vars, 0), "pa$word");
        assert_eq!(interpolate("${NOPE}", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("$NOPE", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("${NOPE:?must be set}", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("cost $5 ${open", &none, 0), "cost $5 ${open");
    }

    #[test]
    fn dotenv_reads_quotes_comments_and_references() {
        let m = parse_dotenv(
            "# c\nA=1\nexport B = two # note\nC=\"x y\\n$A\"\nD='lit $A'\nE=a#b\nbad line\nF=${A}${B}\n",
        );
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two");
        assert_eq!(m["C"], "x y\n1");
        assert_eq!(m["D"], "lit $A");
        assert_eq!(m["E"], "a#b");
        assert_eq!(m["F"], "1two");
    }

    #[test]
    fn environment_lists_and_maps_become_one_shape() {
        let mut v =
            serde_json::json!({"environment": ["A=1", "B", "C=x=y"], "env_file": ".env.db"});
        normalize_service(&mut v);
        assert_eq!(v["environment"], serde_json::json!({"A": "1", "C": "x=y"}));
        assert_eq!(v["env_file"], serde_json::json!([".env.db"]));
        let mut v = serde_json::json!({"environment": {"A": 1, "B": null, "C": true}});
        normalize_service(&mut v);
        assert_eq!(v["environment"], serde_json::json!({"A": "1", "C": "true"}));
    }

    #[test]
    fn overrides_add_ports_and_replace_the_rest() {
        let mut base = serde_json::json!({
            "image": "redis", "ports": ["6379:6379"], "command": "a",
            "environment": {"A": "1", "B": "2"}
        });
        merge_service(
            &mut base,
            serde_json::json!({
                "ports": ["6380:6379"], "command": "b", "environment": {"B": "3"}
            }),
        );
        assert_eq!(base["ports"], serde_json::json!(["6379:6379", "6380:6379"]));
        assert_eq!(base["command"], "b");
        assert_eq!(base["environment"], serde_json::json!({"A": "1", "B": "3"}));
    }
}
