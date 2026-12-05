//! Field-level (semantic) diff of collection files between the working
//! tree, the index and any two revisions: per request, which of method, URL,
//! headers, params, body, auth and scripts changed, with before and after.

use serde::Serialize;
use toml::Value;

use crate::git::{Repo, validate_rev};
use crate::review::kind_of;
use crate::semantic::{Seg, render_path};
use crate::{Result, VcsError};

/// Raw diffs larger than this are cut.
const RAW_CAP: usize = 200 * 1024;

/// What to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSource {
    /// Working tree against HEAD (staged and unstaged together).
    WorkingTree,
    /// Index against HEAD: what the next commit contains.
    Staged,
    /// Working tree against the index: what is not staged yet.
    Unstaged,
    /// Two revisions (branches, tags or commit ids).
    Revs {
        /// Older side.
        old: String,
        /// Newer side.
        new: String,
    },
}

/// One changed field with its before and after text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldChange {
    /// `name`, `method`, `url`, `params`, `headers`, `body`, `auth`, `scripts`, `settings`,
    /// `docs`, a protocol section (`kind`, `websocket`, `grpc`, `kafka`, `message`, `db`)
    /// or `other`.
    pub group: &'static str,
    /// Path of the field, e.g. `headers[Accept].value` or `body.text`.
    pub path: String,
    /// Value before (`None`: the field was added).
    pub before: Option<String>,
    /// Value after (`None`: the field was removed).
    pub after: Option<String>,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    /// Path relative to the repo root (the new path for a rename).
    pub path: String,
    /// The old path when renamed.
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted` or `renamed`.
    pub status: &'static str,
    /// `request`, `environment`, `folder`, `collection` or `other`.
    pub kind: &'static str,
    /// Request name (or file name) for display.
    pub title: String,
    /// Badge for requests: the HTTP method, or the kind badge (`KAFKA`, `gRPC`, ...)
    /// for non-HTTP items, as the sidebar shows it.
    pub method: Option<String>,
    /// Field-level changes (empty for non-TOML files).
    pub fields: Vec<FieldChange>,
    /// The raw unified diff (cut at 200 KB).
    pub raw: String,
}

enum Side {
    Rev(String),
    Index,
    Work,
}

fn group_of(path: &[Seg]) -> &'static str {
    match path.first() {
        Some(Seg::Key(k)) => match k.as_str() {
            "name" => "name",
            "method" => "method",
            "url" => "url",
            "params" | "path_vars" => "params",
            "headers" => "headers",
            "body" => "body",
            "auth" => "auth",
            "scripts" | "extract" => "scripts",
            "settings" => "settings",
            "docs" => "docs",
            "kind" => "kind",
            "websocket" => "websocket",
            "grpc" => "grpc",
            "kafka" => "kafka",
            "message" => "message",
            "db" => "db",
            _ => "other",
        },
        _ => "other",
    }
}

/// The badge a request file shows where the method goes: its kind badge
/// (`KAFKA`, `MSG`, `gRPC`, ...) for non-HTTP kinds, else its HTTP method.
fn item_badge(doc: &Value, method: Option<String>) -> Option<String> {
    let kind = doc
        .get("kind")
        .cloned()
        .and_then(|k| k.try_into::<rigel_model::RequestKind>().ok())
        .unwrap_or_default();
    kind.badge().map(str::to_owned).or(method)
}

fn show(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn id_of<'a>(e: &'a Value, field: &str) -> Option<&'a str> {
    e.as_table()?.get(field)?.as_str()
}

/// The identity field (`key` or `name`) when every element has a unique one.
fn identity(a: &[Value]) -> Option<&'static str> {
    ["key", "name"].into_iter().find(|f| {
        let mut seen = std::collections::HashSet::new();
        !a.is_empty()
            && a.iter()
                .all(|e| id_of(e, f).is_some_and(|id| seen.insert(id)))
    })
}

fn find_by<'a>(arr: &'a [Value], field: &str, id: &str) -> Option<&'a Value> {
    arr.iter().find(|e| id_of(e, field) == Some(id))
}

fn walk<'a>(
    path: &mut Vec<Seg>,
    a: Option<&'a Value>,
    b: Option<&'a Value>,
    out: &mut Vec<FieldChange>,
) {
    if a == b {
        return;
    }
    match (a, b) {
        (Some(Value::Table(ta)), Some(Value::Table(tb))) => {
            let keys = ta.keys().chain(tb.keys().filter(|k| !ta.contains_key(*k)));
            for k in keys {
                path.push(Seg::Key(k.clone()));
                walk(path, ta.get(k), tb.get(k), out);
                path.pop();
            }
        }
        (Some(Value::Table(t)), None) | (None, Some(Value::Table(t))) => {
            for (k, v) in t {
                path.push(Seg::Key(k.clone()));
                if a.is_none() {
                    walk(path, None, Some(v), out);
                } else {
                    walk(path, Some(v), None, out);
                }
                path.pop();
            }
        }
        (Some(Value::Array(aa)), Some(Value::Array(ab)))
            if identity(aa).is_some() && identity(aa) == identity(ab) =>
        {
            let field = identity(aa).unwrap_or("key");
            let ids_a: Vec<&str> = aa.iter().filter_map(|e| id_of(e, field)).collect();
            let ids_b: Vec<&str> = ab.iter().filter_map(|e| id_of(e, field)).collect();
            for id in ids_a
                .iter()
                .chain(ids_b.iter().filter(|i| !ids_a.contains(i)))
            {
                let find = |arr: &'a [Value]| find_by(arr, field, id);
                path.push(Seg::Item((*id).to_owned()));
                walk(path, find(aa), find(ab), out);
                path.pop();
            }
        }
        (Some(Value::Array(arr)), None) | (None, Some(Value::Array(arr)))
            if identity(arr).is_some() =>
        {
            let field = identity(arr).unwrap_or("key");
            for e in arr {
                path.push(Seg::Item(id_of(e, field).unwrap_or_default().to_owned()));
                if a.is_none() {
                    walk(path, None, Some(e), out);
                } else {
                    walk(path, Some(e), None, out);
                }
                path.pop();
            }
        }
        _ => out.push(FieldChange {
            group: group_of(path),
            path: render_path(path),
            before: a.map(show),
            after: b.map(show),
        }),
    }
}

/// Field-level differences between two TOML documents (either may be absent or unparsable).
pub fn field_changes(old: Option<&str>, new: Option<&str>) -> Vec<FieldChange> {
    let parse = |t: Option<&str>| t.and_then(|t| toml::from_str::<Value>(t).ok());
    let (a, b) = (parse(old), parse(new));
    let mut out = Vec::new();
    walk(&mut Vec::new(), a.as_ref(), b.as_ref(), &mut out);
    out
}

fn status_of(code: char) -> &'static str {
    match code {
        'A' => "added",
        'D' => "deleted",
        'R' | 'C' => "renamed",
        _ => "modified",
    }
}

impl Repo {
    fn read_side(&self, side: &Side, path: &str) -> Option<String> {
        let spec = match side {
            Side::Rev(r) => format!("{r}:{path}"),
            Side::Index => format!(":{path}"),
            Side::Work => {
                return std::fs::read_to_string(self.root().join(path)).ok();
            }
        };
        self.run_ro(&["show", &spec])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// Semantic and raw diffs of every changed file for `src`.
    ///
    /// Blocking: run it with `spawn_blocking` from async code.
    pub fn file_diffs(&self, src: &DiffSource) -> Result<Vec<FileDiff>> {
        let (old_side, new_side, args): (Side, Side, Vec<String>) = match src {
            DiffSource::WorkingTree => (Side::Rev("HEAD".into()), Side::Work, vec!["HEAD".into()]),
            DiffSource::Staged => (
                Side::Rev("HEAD".into()),
                Side::Index,
                vec!["--cached".into()],
            ),
            DiffSource::Unstaged => (Side::Index, Side::Work, Vec::new()),
            DiffSource::Revs { old, new } => {
                validate_rev("revision", old, false)?;
                validate_rev("revision", new, false)?;
                (
                    Side::Rev(old.clone()),
                    Side::Rev(new.clone()),
                    vec![old.clone(), new.clone()],
                )
            }
        };
        let mut cmd: Vec<&str> = vec!["diff", "--name-status", "-z", "-M", "--no-ext-diff"];
        cmd.extend(args.iter().map(String::as_str));
        let listing = match self.run_ro(&cmd) {
            Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
            // No commits yet: nothing to compare against HEAD.
            Err(VcsError::Git { .. }) if self.rev("HEAD").is_err() => String::new(),
            Err(e) => return Err(e),
        };
        let mut files: Vec<(String, Option<String>, &'static str)> = Vec::new();
        let mut parts = listing.split('\0').filter(|s| !s.is_empty());
        while let Some(code) = parts.next() {
            let Some(first) = parts.next() else { break };
            let c = code.chars().next().unwrap_or('M');
            if matches!(c, 'R' | 'C') {
                let to = parts.next().unwrap_or(first);
                files.push((to.to_owned(), Some(first.to_owned()), "renamed"));
            } else {
                files.push((first.to_owned(), None, status_of(c)));
            }
        }
        if matches!(src, DiffSource::WorkingTree | DiffSource::Unstaged) {
            let out = self.run_ro(&["ls-files", "--others", "--exclude-standard", "-z"])?;
            for p in String::from_utf8_lossy(&out.stdout).split('\0') {
                if !p.is_empty() && !files.iter().any(|(f, ..)| f == p) {
                    files.push((p.to_owned(), None, "added"));
                }
            }
        }
        let mut out = Vec::with_capacity(files.len());
        for (path, old_path, status) in files {
            let old_text = (status != "added")
                .then(|| self.read_side(&old_side, old_path.as_deref().unwrap_or(&path)))
                .flatten();
            let new_text = (status != "deleted")
                .then(|| self.read_side(&new_side, &path))
                .flatten();
            let fields = if path.ends_with(".toml") {
                field_changes(old_text.as_deref(), new_text.as_deref())
            } else {
                Vec::new()
            };
            let meta = |t: &Option<String>| {
                t.as_deref()
                    .and_then(|t| toml::from_str::<Value>(t).ok())
                    .map(|v| {
                        let g = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
                        (g("name"), item_badge(&v, g("method")))
                    })
            };
            let (nm, mm) = meta(&new_text)
                .or_else(|| meta(&old_text))
                .unwrap_or_default();
            let title = nm.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_owned());
            let raw = self.raw_diff(&args, &path, old_path.as_deref(), &new_text, status);
            out.push(FileDiff {
                kind: kind_of(&path),
                path,
                old_path,
                status,
                title,
                method: mm,
                fields,
                raw,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    fn raw_diff(
        &self,
        args: &[String],
        path: &str,
        old_path: Option<&str>,
        new_text: &Option<String>,
        status: &str,
    ) -> String {
        let mut cmd: Vec<&str> = vec!["diff", "--no-ext-diff", "--no-color", "-M"];
        cmd.extend(args.iter().map(String::as_str));
        cmd.push("--");
        if let Some(o) = old_path {
            cmd.push(o);
        }
        cmd.push(path);
        let mut text = self
            .run_ro(&cmd)
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if text.is_empty() && status == "added" {
            // Untracked file: show it as all added lines.
            text = format!("--- /dev/null\n+++ b/{path}\n");
            for l in new_text.as_deref().unwrap_or("").lines() {
                text.push('+');
                text.push_str(l);
                text.push('\n');
            }
        }
        if text.len() > RAW_CAP {
            let mut end = RAW_CAP;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n... diff cut at 200 KB\n");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = r#"name = "List users"
method = "GET"
url = "{{base}}/users"

[[headers]]
key = "Accept"
value = "application/json"

[[headers]]
key = "X-Old"
value = "1"

[scripts.tests]
code = "a"
"#;

    #[test]
    fn independent_edits_become_separate_field_changes() {
        let new = OLD
            .replace("GET", "POST")
            .replace("application/json", "text/plain")
            .replace("[[headers]]\nkey = \"X-Old\"\nvalue = \"1\"\n", "")
            + "\n[[headers]]\nkey = \"X-New\"\nvalue = \"2\"\n";
        let ch = field_changes(Some(OLD), Some(&new));
        let find = |p: &str| {
            ch.iter()
                .find(|c| c.path == p)
                .unwrap_or_else(|| panic!("{p}: {ch:?}"))
        };
        assert_eq!(find("method").before.as_deref(), Some("GET"));
        assert_eq!(find("method").after.as_deref(), Some("POST"));
        assert_eq!(find("headers[Accept].value").group, "headers");
        assert_eq!(find("headers[X-Old].key").after, None);
        assert_eq!(find("headers[X-New].value").before, None);
        assert!(ch.iter().all(|c| c.path != "url" && c.path != "name"));
    }

    #[test]
    fn identical_documents_have_no_changes() {
        assert!(field_changes(Some(OLD), Some(OLD)).is_empty());
    }

    #[test]
    fn added_file_lists_every_field_and_scripts_group() {
        let ch = field_changes(None, Some(OLD));
        assert!(ch.iter().any(|c| c.path == "url" && c.before.is_none()));
        assert!(
            ch.iter()
                .any(|c| c.group == "scripts" && c.path == "scripts.tests.code")
        );
    }

    #[test]
    fn protocol_sections_get_their_own_group() {
        let old = "kind = \"kafka\"\n[kafka]\nkey = \"a\"\n[db]\nsql = \"x\"\n";
        let new = "kind = \"kafka\"\n[kafka]\nkey = \"b\"\n[db]\nsql = \"y\"\n";
        let ch = field_changes(Some(old), Some(new));
        let group = |p: &str| ch.iter().find(|c| c.path == p).map(|c| c.group);
        assert_eq!(group("kafka.key"), Some("kafka"));
        assert_eq!(group("db.sql"), Some("db"));
        let ch = field_changes(Some("x = 1"), Some("x = 2"));
        assert_eq!(ch[0].group, "other");
    }

    #[test]
    fn non_http_items_show_their_kind_badge() {
        let doc = |t: &str| toml::from_str::<Value>(t).unwrap();
        let get = Some("GET".to_owned());
        assert_eq!(
            item_badge(&doc("kind = \"kafka\"\nmethod = \"GET\""), get.clone()).as_deref(),
            Some("KAFKA")
        );
        assert_eq!(
            item_badge(&doc("kind = \"message\""), None).as_deref(),
            Some("MSG")
        );
        assert_eq!(
            item_badge(&doc("kind = \"grpc\""), None).as_deref(),
            Some("gRPC")
        );
        assert_eq!(
            item_badge(&doc("kind = \"db\""), None).as_deref(),
            Some("DB")
        );
        assert_eq!(
            item_badge(&doc("kind = \"sse\""), None).as_deref(),
            Some("SSE")
        );
        assert_eq!(
            item_badge(&doc("kind = \"websocket\""), None).as_deref(),
            Some("WS")
        );
        assert_eq!(
            item_badge(&doc("method = \"GET\""), get.clone()).as_deref(),
            Some("GET")
        );
        assert_eq!(
            item_badge(&doc("kind = \"graphql\""), get.clone()).as_deref(),
            Some("GET")
        );
        assert_eq!(
            item_badge(&doc("kind = \"bogus\""), get).as_deref(),
            Some("GET")
        );
    }

    #[test]
    fn unparsable_side_does_not_panic() {
        assert!(!field_changes(Some("= not toml"), Some(OLD)).is_empty());
    }
}
