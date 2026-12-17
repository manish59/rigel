//! Reviewed "not a secret" overrides (ADR 0048): `not-secret.toml` at the project root lists
//! fields a person checked and found not to be credentials, so the literal-secret check stops
//! flagging them. Only a person writes this file (in review); agents' write tools refuse it.
//! Every entry is listed by `rigel validate`, so an override never hides silently.
//!
//! An override covers the key-name check only (a field named like a credential, holding a
//! literal value). A value a provider detector recognises (AWS, GitHub, Stripe, JWT, private
//! keys, ...) is flagged whatever the file says.

use std::path::Path;

use serde::Serialize;

/// File name of the overrides, at the project root (or the collection root outside a project).
pub const NOT_SECRET_FILE: &str = "not-secret.toml";

/// Keys an `[[not_secret]]` entry may hold.
const ENTRY_KEYS: [&str; 3] = ["path", "key", "reason"];

/// One reviewed override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretOverride {
    /// File the field is in, `/`-separated and relative to the project root.
    pub path: String,
    /// Field: a header, query parameter or variable name, or an auth field (`token`).
    pub key: String,
    /// Why it is not a secret (written by the reviewer).
    pub reason: String,
    /// 1-based line of the entry in `not-secret.toml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// True when the entry matched a field in this validation.
    pub used: bool,
}

/// A problem in the overrides file: (line, message, hint).
pub(crate) type FileProblem = (Option<usize>, String, String);

/// Parse `<root>/not-secret.toml`: the valid entries and the problems of the file. A missing
/// file is no overrides and no problem.
pub(crate) fn load(root: &Path) -> (Vec<SecretOverride>, Vec<FileProblem>) {
    let path = root.join(NOT_SECRET_FILE);
    // Never follow a symlink: the reviewed file must be the one in the repository.
    let is_file = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file());
    if !is_file {
        return (Vec::new(), Vec::new());
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) => (
            Vec::new(),
            vec![(None, format!("cannot read the file: {e}"), String::new())],
        ),
    }
}

/// Parse the text of `not-secret.toml`.
pub(crate) fn parse(text: &str) -> (Vec<SecretOverride>, Vec<FileProblem>) {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    let table = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => {
            let line = e.span().map(|s| super::keys::line_at(text, s.start));
            problems.push((
                line,
                format!("invalid TOML: {}", e.message().trim()),
                "fix the syntax; each entry is `[[not_secret]]` with path, key and reason".into(),
            ));
            return (out, problems);
        }
    };
    for k in table.keys().filter(|k| *k != "not_secret") {
        problems.push((
            super::keys::line_of(text, k),
            format!("unknown key `{k}`"),
            "the file holds only `[[not_secret]]` entries".into(),
        ));
    }
    let Some(entries) = table.get("not_secret") else {
        return (out, problems);
    };
    let Some(entries) = entries.as_array() else {
        problems.push((
            super::keys::line_of(text, "not_secret"),
            "`not_secret` must be an array of tables (`[[not_secret]]`)".into(),
            String::new(),
        ));
        return (out, problems);
    };
    // Lines of each `[[not_secret]]` header, in order, to place problems.
    let headers: Vec<usize> = text
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("[[not_secret]]"))
        .map(|(i, _)| i + 1)
        .collect();
    for (i, e) in entries.iter().enumerate() {
        let line = headers.get(i).copied();
        let Some(t) = e.as_table() else {
            problems.push((line, "an entry must be a table".into(), String::new()));
            continue;
        };
        let mut ok = true;
        for k in t.keys().filter(|k| !ENTRY_KEYS.contains(&k.as_str())) {
            ok = false;
            problems.push((
                line,
                format!("unknown key `{k}` in a `[[not_secret]]` entry"),
                "an entry holds `path`, `key` and `reason` only".into(),
            ));
        }
        let field = |k: &str| {
            t.get(k)
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let (path, key, reason) = (field("path"), field("key"), field("reason"));
        for (name, v) in [("path", &path), ("key", &key), ("reason", &reason)] {
            if v.is_none() {
                ok = false;
                problems.push((
                    line,
                    format!("the entry has no `{name}`"),
                    "every override needs `path` (file relative to the project root), `key` \
                     (the field) and `reason` (why it is not a secret)"
                        .into(),
                ));
            }
        }
        let (Some(path), Some(key), Some(reason)) = (path, key, reason) else {
            continue;
        };
        if path.contains("..") || path.starts_with('/') || path.contains('\\') {
            ok = false;
            problems.push((
                line,
                "`path` must be a file inside the project, relative to its root (no `..`)".into(),
                String::new(),
            ));
        }
        if ok {
            out.push(SecretOverride {
                path,
                key,
                reason,
                line,
                used: false,
            });
        }
    }
    (out, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_and_reports_unknown_keys() {
        let (o, p) = parse(
            "[[not_secret]]\npath = \"collections/a/x.req.toml\"\nkey = \"session_page\"\nreason = \"a page number\"\n\n[[not_secret]]\npath = \"x\"\nkey = \"k\"\n\n[[not_secret]]\npath = \"../x\"\nkey = \"k\"\nreason = \"r\"\nextra = 1\n",
        );
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].key, "session_page");
        assert_eq!(o[0].line, Some(1));
        assert!(p.iter().any(|(_, m, _)| m.contains("no `reason`")), "{p:?}");
        assert!(p.iter().any(|(_, m, _)| m.contains("unknown key `extra`")));
        assert!(p.iter().any(|(_, m, _)| m.contains("no `..`")));
        let (o, p) = parse("other = 1\n");
        assert!(o.is_empty() && p[0].1.contains("unknown key `other`"));
    }
}
