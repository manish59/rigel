//! Unknown-key detection and line lookup for TOML files.
//!
//! The model types accept unknown keys silently (older and newer files load), so a typo such
//! as `[db] query = "..."` would be dropped without a word. [`unknown_keys`] finds such keys
//! generically: a key the typed value does not serialize back is a candidate, and it is
//! unknown when replacing its value by one of a different type still deserializes to the same
//! typed value (serde ignored it).

use serde::Serialize;
use serde::de::DeserializeOwned;

/// One step of a key path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seg {
    /// Table key.
    Key(String),
    /// Array index.
    Idx(usize),
}

/// `db.query`, `headers[0].foo`.
pub(crate) fn path_text(path: &[Seg]) -> String {
    let mut s = String::new();
    for seg in path {
        match seg {
            Seg::Key(k) => {
                if !s.is_empty() {
                    s.push('.');
                }
                s.push_str(k);
            }
            Seg::Idx(i) => s.push_str(&format!("[{i}]")),
        }
    }
    s
}

fn diff(orig: &toml::Table, back: &toml::Table, path: &mut Vec<Seg>, out: &mut Vec<Vec<Seg>>) {
    for (k, v) in orig {
        path.push(Seg::Key(k.clone()));
        match (v, back.get(k)) {
            // A table the typed value dropped entirely: the table itself is a candidate, and
            // so is each key inside it. A known table whose keys are all unknown (`[scripts]
            // test = "..."`) serializes back as nothing, and only its keys are unknown.
            (toml::Value::Table(a), None) => {
                out.push(path.clone());
                diff(a, &toml::Table::new(), path, out);
            }
            (_, None) => out.push(path.clone()),
            (toml::Value::Table(a), Some(toml::Value::Table(b))) => diff(a, b, path, out),
            (toml::Value::Array(a), Some(toml::Value::Array(b))) => {
                for (i, (x, y)) in a.iter().zip(b).enumerate() {
                    if let (toml::Value::Table(x), toml::Value::Table(y)) = (x, y) {
                        path.push(Seg::Idx(i));
                        diff(x, y, path, out);
                        path.pop();
                    }
                }
            }
            _ => {}
        }
        path.pop();
    }
}

fn slot<'a>(v: &'a mut toml::Value, path: &[Seg]) -> Option<&'a mut toml::Value> {
    let mut cur = v;
    for seg in path {
        cur = match (seg, cur) {
            (Seg::Key(k), toml::Value::Table(t)) => t.get_mut(k)?,
            (Seg::Idx(i), toml::Value::Array(a)) => a.get_mut(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Key paths of `orig` that deserializing into `T` ignores. `typed` must be `orig` parsed.
pub(crate) fn unknown_keys<T>(orig: &toml::Table, typed: &T) -> Vec<Vec<Seg>>
where
    T: Serialize + DeserializeOwned + PartialEq,
{
    let Ok(toml::Value::Table(back)) = toml::Value::try_from(typed) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    diff(orig, &back, &mut Vec::new(), &mut candidates);
    let mut unknown: Vec<Vec<Seg>> = candidates
        .into_iter()
        .filter(|path| {
            let mut probe = toml::Value::Table(orig.clone());
            let Some(s) = slot(&mut probe, path) else {
                return false;
            };
            *s = match s {
                toml::Value::String(_) => toml::Value::Integer(7_777_777),
                _ => toml::Value::String("\u{1}rigel-probe".into()),
            };
            matches!(probe.try_into::<T>(), Ok(t) if t == *typed)
        })
        .collect();
    // An unknown table is reported once, not once more for every key inside it.
    let tables = unknown.clone();
    unknown.retain(|p| !tables.iter().any(|t| t.len() < p.len() && p.starts_with(t)));
    unknown
}

/// A short hint for an unknown key (common mistakes first).
pub(crate) fn unknown_key_hint(path: &[Seg]) -> String {
    let leaf = path
        .iter()
        .rev()
        .find_map(|s| match s {
            Seg::Key(k) => Some(k.as_str()),
            Seg::Idx(_) => None,
        })
        .unwrap_or("");
    let parent = path
        .iter()
        .rev()
        .skip(1)
        .find_map(|s| match s {
            Seg::Key(k) => Some(k.as_str()),
            Seg::Idx(_) => None,
        })
        .unwrap_or("");
    let l = leaf.to_ascii_lowercase().replace('-', "_");
    let s = match (parent, l.as_str()) {
        ("db", "query" | "statement" | "stmt") => "the statement goes in `sql`",
        ("db", "parameters" | "args" | "bind" | "binds" | "values") => {
            "bound values go in `params = [\"{{order_id}}\"]`"
        }
        ("db" | "message" | "kafka", "conn" | "connection_name" | "database" | "db") => {
            "name the connection with `connection = \"<file name without .toml>\"`"
        }
        ("message", "topic" | "queue" | "channel" | "subject") => {
            "set `source = \"kafka:<topic>\"` (or sqs:, redis:channel:, amqp:, nats:, mqtt:)"
        }
        (_, "language" | "language_id") => {
            "the script language key is `lang` (\"python\" or \"js\")"
        }
        (_, "script" | "source" | "body") if is_hook(parent) => {
            "the script text goes in `code = '''...'''`"
        }
        ("scripts", "test" | "tests_script" | "post_response" | "post_request" | "post") => {
            "assertions go in `[scripts.tests]`"
        }
        ("scripts", "prerequest" | "pre" | "before" | "pre_request_script") => {
            "use `[scripts.pre_request]`"
        }
        ("", "variables") => {
            "collection variables were removed (ADR 0030): put each variable in every file of \
             environments/"
        }
        ("", "query" | "query_params") => "query parameters are `[[params]]` tables (key, value)",
        ("", "header") => "headers are `[[headers]]` tables (key, value)",
        ("", "tests" | "test" | "pre_request") => {
            "scripts live under `[scripts.tests]` / `[scripts.pre_request]` with `lang` and `code`"
        }
        _ => "remove it, or check the name against docs/file-format.md",
    };
    s.to_owned()
}

fn is_hook(name: &str) -> bool {
    matches!(name, "pre_request" | "tests" | "setup" | "teardown")
}

/// 1-based line of byte offset `at` in `text`.
pub(crate) fn line_at(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].matches('\n').count() + 1
}

/// The first line holding `needle`.
pub(crate) fn line_of(text: &str, needle: &str) -> Option<usize> {
    text.find(needle).map(|i| line_at(text, i))
}

/// The line a key path is written on: the table header for a table, else the `key =` line
/// (looked up after the parent table's header when there is one).
pub(crate) fn line_of_key(text: &str, path: &[Seg]) -> Option<usize> {
    let keys: Vec<&str> = path
        .iter()
        .filter_map(|s| match s {
            Seg::Key(k) => Some(k.as_str()),
            Seg::Idx(_) => None,
        })
        .collect();
    let leaf = *keys.last()?;
    let dotted = keys.join(".");
    let lines: Vec<&str> = text.lines().collect();
    let header = |l: &str, name: &str| {
        let t = l.trim();
        t == format!("[{name}]") || t == format!("[[{name}]]")
    };
    // A table of its own.
    if let Some(i) = lines.iter().position(|l| header(l, &dotted)) {
        return Some(i + 1);
    }
    let is_assign = |l: &str| {
        let t = l.trim_start();
        let rest = t
            .strip_prefix(leaf)
            .or_else(|| t.strip_prefix(&format!("\"{leaf}\"")))
            .or_else(|| t.strip_prefix(&format!("'{leaf}'")));
        rest.is_some_and(|r| r.trim_start().starts_with('=') || r.starts_with('.'))
    };
    let start = if keys.len() > 1 {
        let parent = keys[..keys.len() - 1].join(".");
        lines.iter().position(|l| header(l, &parent)).unwrap_or(0)
    } else {
        0
    };
    lines
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, l)| is_assign(l))
        .or_else(|| lines.iter().enumerate().find(|(_, l)| is_assign(l)))
        .map(|(i, _)| i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::Request;

    fn unknown(text: &str) -> Vec<String> {
        let t: toml::Table = text.parse().unwrap();
        let r: Request = toml::from_str(text).unwrap();
        unknown_keys(&t, &r).iter().map(|p| path_text(p)).collect()
    }

    #[test]
    fn finds_typos_and_keeps_defaults() {
        let text = "name = \"x\"\nseq = 0\nkind = \"db\"\n[db]\nconnection = \"pg\"\nquery = \"SELECT 1\"\n\
                    [[headers]]\nkey = \"a\"\nvalue = \"b\"\nenabled = true\nfoo = 1\n";
        assert_eq!(unknown(text), ["db.query", "headers[0].foo"]);
        assert!(unknown("name = \"x\"\nmethod = \"GET\"\nurl = \"http://a\"\n").is_empty());
        assert_eq!(unknown("name = \"x\"\n[surprise]\na = 1\n"), ["surprise"]);
    }

    #[test]
    fn key_lines() {
        let text = "name = \"x\"\n[db]\nconnection = \"pg\"\nquery = \"q\"\n";
        let p = vec![Seg::Key("db".into()), Seg::Key("query".into())];
        assert_eq!(line_of_key(text, &p), Some(4));
        assert_eq!(line_of_key(text, &[Seg::Key("db".into())]), Some(2));
    }
}
