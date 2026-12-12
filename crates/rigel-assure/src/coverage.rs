//! Coverage by service: which endpoints, tables, topics and keys the tests check, which
//! they only call, and which no test touches.
//!
//! Endpoints come from an OpenAPI / Swagger file in the project when there is one (so
//! untouched endpoints show up), else from the requests the collections send. Tables come
//! from database steps (and `rigel.db` / `pm.db` calls in scripts), topics from message and
//! Kafka steps (and `rigel.messages` / `pm.messages` calls), keys from Redis steps.
//! "Checked" means the step that touches it has at least one check; "called" means it is
//! used but nothing is asserted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rigel_model::{Collection, Request, RequestKind, ScriptLang};
use serde::Serialize;

use crate::summary::{self, sql_info};

/// How well something is covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// No test touches it.
    Never,
    /// Used by a step that asserts nothing.
    Called,
    /// Used by a step with at least one check.
    Checked,
}

/// One endpoint, table, topic or key.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// `POST /orders`, `orders`, `kafka:order-events`, `order:*`.
    pub name: String,
    /// Coverage.
    pub status: Status,
    /// Items that touch it (`collection/path`).
    pub items: Vec<String>,
}

/// Coverage of a project or collection.
#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    /// The OpenAPI file endpoints were taken from (relative to the scanned folder).
    pub spec: Option<String>,
    /// Endpoints (from the spec, then requests that match no spec operation).
    pub endpoints: Vec<Entry>,
    /// Requests that match no operation of the spec.
    pub not_in_spec: Vec<Entry>,
    /// Database tables (and MongoDB collections).
    pub tables: Vec<Entry>,
    /// Message topics, queues and channels.
    pub topics: Vec<Entry>,
    /// Redis keys (`{{variables}}` shown as `*`).
    pub keys: Vec<Entry>,
    /// Collections that could not be read.
    pub errors: Vec<String>,
}

fn counts(v: &[Entry]) -> (usize, usize, usize) {
    let n = |s| v.iter().filter(|e| e.status == s).count();
    (n(Status::Checked), n(Status::Called), n(Status::Never))
}

impl Coverage {
    /// The report as text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let section = |out: &mut String, title: &str, v: &[Entry], never: bool| {
            let (c, k, n) = counts(v);
            out.push_str(&format!("{title}: {c} checked, {k} called only"));
            if never {
                out.push_str(&format!(", {n} never touched"));
            }
            out.push('\n');
            if v.is_empty() {
                out.push_str("  (none)\n");
            }
            for e in v {
                let mark = match e.status {
                    Status::Checked => "✓",
                    Status::Called => "~",
                    Status::Never => "✗",
                };
                let by = if e.items.is_empty() {
                    String::new()
                } else {
                    let more = if e.items.len() > 3 {
                        format!(" +{}", e.items.len() - 3)
                    } else {
                        String::new()
                    };
                    format!(
                        "  ({}{more})",
                        e.items
                            .iter()
                            .take(3)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                out.push_str(&format!("  {mark} {}{by}\n", e.name));
            }
        };
        let title = match &self.spec {
            Some(s) => format!("Endpoints (from {s})"),
            None => "Endpoints (from requests in the collections; add an OpenAPI file to see untouched ones)".into(),
        };
        section(&mut out, &title, &self.endpoints, self.spec.is_some());
        if !self.not_in_spec.is_empty() {
            section(
                &mut out,
                "Requests not in the spec",
                &self.not_in_spec,
                false,
            );
        }
        section(&mut out, "Tables", &self.tables, false);
        section(&mut out, "Topics and queues", &self.topics, false);
        section(&mut out, "Redis keys", &self.keys, false);
        for e in &self.errors {
            out.push_str(&format!("error: {e}\n"));
        }
        out
    }
}

/// OpenAPI / Swagger files in `root` (two levels deep; hidden, vendor and build folders
/// skipped), best match first.
pub fn find_specs(root: &Path) -> Vec<PathBuf> {
    fn is_spec(name: &str) -> bool {
        let n = name.to_ascii_lowercase();
        let ext_ok = [".yaml", ".yml", ".json"].iter().any(|e| n.ends_with(e));
        ext_ok && (n.starts_with("openapi") || n.starts_with("swagger") || n.contains(".openapi."))
    }
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if p.is_file() && is_spec(&name) {
                out.push(p);
            } else if p.is_dir()
                && depth > 0
                && !name.starts_with('.')
                && !["node_modules", "target", "vendor", "dist", "build"].contains(&name.as_str())
            {
                walk(&p, depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 2, &mut out);
    out
}

/// Normalised path segments of a request URL: no scheme/host/base variable/query; variable
/// segments become `{}`.
pub fn url_segments(url: &str) -> Vec<String> {
    let mut u = url.trim();
    // A leading `{{base_url}}`-style variable stands for scheme + host (+ base path).
    if u.starts_with("{{")
        && let Some(end) = u.find("}}")
    {
        u = &u[end + 2..];
    }
    if let Some(p) = u.find("://") {
        u = &u[p + 3..];
        u = u.find('/').map_or("", |s| &u[s..]);
    }
    let u = u.split(['?', '#']).next().unwrap_or("");
    u.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let var = (s.starts_with("{{") && s.ends_with("}}"))
                || (s.starts_with('{') && s.ends_with('}'))
                || s.starts_with(':')
                || s.chars().all(|c| c.is_ascii_digit())
                || (s.len() == 36 && s.chars().filter(|c| *c == '-').count() == 4);
            if var { "{}".to_owned() } else { s.to_owned() }
        })
        .collect()
}

/// Whether request segments `req` hit the spec path `spec` (spec `{x}` matches anything;
/// a base path before the spec path is allowed).
fn matches_path(spec: &[String], req: &[String]) -> bool {
    if req.len() < spec.len() {
        return false;
    }
    let tail = &req[req.len() - spec.len()..];
    spec.iter()
        .zip(tail)
        .all(|(s, r)| s == "{}" || s.eq_ignore_ascii_case(r))
}

/// The operation `req` hits: the longest matching spec path, then the one with the fewest
/// path parameters.
fn best_op(ops: &[(String, Vec<String>)], method: &str, req: &[String]) -> Option<usize> {
    ops.iter()
        .enumerate()
        .filter(|(_, (m, segs))| m == method && matches_path(segs, req))
        .max_by_key(|(_, (_, segs))| {
            (
                segs.len(),
                std::cmp::Reverse(segs.iter().filter(|s| *s == "{}").count()),
            )
        })
        .map(|(i, _)| i)
}

struct Use {
    item: String,
    checked: bool,
}

fn add(map: &mut BTreeMap<String, Vec<Use>>, name: String, item: &str, checked: bool) {
    map.entry(name).or_default().push(Use {
        item: item.to_owned(),
        checked,
    });
}

fn entries(map: BTreeMap<String, Vec<Use>>) -> Vec<Entry> {
    map.into_iter()
        .map(|(name, uses)| Entry {
            status: if uses.iter().any(|u| u.checked) {
                Status::Checked
            } else {
                Status::Called
            },
            items: uses.into_iter().map(|u| u.item).collect(),
            name,
        })
        .collect()
}

fn key_pattern(k: &str) -> String {
    let mut out = String::new();
    let mut rest = k;
    while let Some(s) = rest.find("{{") {
        out.push_str(&rest[..s]);
        out.push('*');
        rest = rest[s..].find("}}").map_or("", |e| &rest[s + e + 2..]);
    }
    out.push_str(rest);
    out
}

/// String arguments of `call(` in a script: `(first, second)` string literals.
fn calls<'a>(code: &'a str, call: &str) -> Vec<Vec<&'a str>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(p) = code[from..].find(call) {
        let start = from + p + call.len();
        let end = code[start..].find(')').map_or(code.len(), |e| start + e);
        let args = &code[start..end];
        let mut lits = Vec::new();
        let mut rest = args;
        while let Some(s) = crate::script::first_string(rest) {
            lits.push(s);
            let off = (s.as_ptr() as usize - rest.as_ptr() as usize) + s.len() + 1;
            rest = rest.get(off..).unwrap_or("");
        }
        out.push(lits);
        from = end.max(start);
    }
    out
}

/// What one item touches (endpoint, tables, topics, keys) into the maps.
struct Maps {
    requests: Vec<(String, Vec<String>, String, bool)>,
    tables: BTreeMap<String, Vec<Use>>,
    topics: BTreeMap<String, Vec<Use>>,
    keys: BTreeMap<String, Vec<Use>>,
}

fn collect(maps: &mut Maps, label: &str, r: &Request, checked: bool) {
    match r.kind {
        RequestKind::Db => {
            if let Some(db) = &r.db {
                db_statement(maps, label, &db.sql, checked);
            }
        }
        RequestKind::Message => {
            if let Some(m) = &r.message {
                // A wait fails when no message arrives: it is a check in itself.
                let wait = m.wait.is_some();
                add(&mut maps.topics, m.source.clone(), label, checked || wait);
            }
        }
        RequestKind::Kafka => {
            if let Some(k) = &r.kafka {
                add(
                    &mut maps.topics,
                    format!("kafka:{}", k.topic),
                    label,
                    checked,
                );
            }
        }
        k if k.is_http_like() => {
            maps.requests.push((
                r.method.to_uppercase(),
                url_segments(&r.url),
                label.to_owned(),
                checked,
            ));
        }
        _ => {}
    }
    for s in [&r.scripts.pre_request, &r.scripts.tests]
        .into_iter()
        .flatten()
    {
        // `rigel.` is read as its alias `pm.`.
        let code = &*rigel_script::api_name::to_pm(&s.code, s.lang == ScriptLang::Python);
        for q in ["pm.db.query(", "pm.db.one(", "pm.db.exec("] {
            for args in calls(code, q) {
                if let Some(sql) = args.get(1) {
                    db_statement(maps, label, sql, checked);
                }
            }
        }
        for args in calls(code, "pm.db.get(") {
            if let Some(k) = args.get(1) {
                add(&mut maps.keys, key_pattern(k), label, checked);
            }
        }
        let wait = if s.lang == ScriptLang::Python {
            "pm.messages.wait_for("
        } else {
            "pm.messages.waitFor("
        };
        for args in calls(code, wait) {
            if let Some(src) = args.first() {
                add(&mut maps.topics, (*src).to_owned(), label, true);
            }
        }
        for args in calls(code, "pm.messages.publish(") {
            if let Some(src) = args.first() {
                add(&mut maps.topics, (*src).to_owned(), label, checked);
            }
        }
    }
}

fn db_statement(maps: &mut Maps, label: &str, sql: &str, checked: bool) {
    let t = sql.trim();
    if let Some(json) = t
        .strip_prefix("SELECT ")
        .or_else(|| t.strip_prefix("select "))
        .map(str::trim)
        .filter(|j| j.starts_with('{'))
    {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
            let op = v.get("op").and_then(|o| o.as_str()).unwrap_or("");
            let target = v.get("target").and_then(|o| o.as_str()).unwrap_or("");
            if matches!(
                op,
                "find" | "find_one" | "aggregate" | "count" | "insert_one"
            ) {
                add(&mut maps.tables, target.to_owned(), label, checked);
            } else if !target.is_empty() {
                add(&mut maps.keys, key_pattern(target), label, checked);
            }
        }
        return;
    }
    for t in sql_info(t).tables {
        add(&mut maps.tables, t, label, checked);
    }
}

/// Coverage of the project or collection at `root` (`spec`: an OpenAPI file to use instead
/// of looking for one).
pub fn coverage(root: &Path, spec: Option<&Path>) -> Coverage {
    let project = rigel_model::project::find_project(root).unwrap_or_else(|| root.to_path_buf());
    let collections = if root.join(rigel_model::fs::COLLECTION_FILE).is_file() {
        vec![root.to_path_buf()]
    } else {
        rigel_model::project::find_collections(root)
    };
    let mut maps = Maps {
        requests: Vec::new(),
        tables: BTreeMap::new(),
        topics: BTreeMap::new(),
        keys: BTreeMap::new(),
    };
    let mut errors = Vec::new();
    let several = collections.len() > 1;
    for dir in &collections {
        match rigel_model::fs::load_collection(dir) {
            Ok(c) => collect_collection(&mut maps, &c, several),
            Err(e) => errors.push(format!(
                "{}: {}",
                dir.display(),
                e.to_string().lines().next().unwrap_or("")
            )),
        }
    }
    let spec_path = spec
        .map(Path::to_path_buf)
        .or_else(|| find_specs(&project).into_iter().next());
    let mut spec_ops: Option<Vec<(String, String)>> = None;
    let mut spec_name = None;
    if let Some(p) = &spec_path {
        match rigel_spec::Spec::load(p) {
            Ok(s) => {
                spec_ops = Some(
                    s.operations()
                        .iter()
                        .map(|o| (o.method.to_uppercase(), o.path.to_owned()))
                        .collect(),
                );
                spec_name = Some(crate::author::rel(&project, p));
            }
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
    }
    let (endpoints, not_in_spec) = match spec_ops {
        Some(ops) => {
            let parsed: Vec<(String, Vec<String>)> = ops
                .iter()
                .map(|(m, p)| (m.clone(), url_segments(p)))
                .collect();
            let mut uses: Vec<Vec<Use>> = (0..ops.len()).map(|_| Vec::new()).collect();
            let mut used = vec![false; maps.requests.len()];
            for (i, (m, req, label, checked)) in maps.requests.iter().enumerate() {
                if let Some(o) = best_op(&parsed, m, req) {
                    used[i] = true;
                    uses[o].push(Use {
                        item: label.clone(),
                        checked: *checked,
                    });
                }
            }
            let eps: Vec<Entry> = ops
                .into_iter()
                .zip(uses)
                .map(|((method, path), uses)| Entry {
                    name: format!("{method} {path}"),
                    status: if uses.is_empty() {
                        Status::Never
                    } else if uses.iter().any(|u| u.checked) {
                        Status::Checked
                    } else {
                        Status::Called
                    },
                    items: uses.into_iter().map(|u| u.item).collect(),
                })
                .collect();
            let mut extra = BTreeMap::new();
            for (i, (m, req, label, checked)) in maps.requests.iter().enumerate() {
                if !used[i] {
                    add(
                        &mut extra,
                        format!("{m} /{}", req.join("/")),
                        label,
                        *checked,
                    );
                }
            }
            (eps, entries(extra))
        }
        None => {
            let mut map = BTreeMap::new();
            for (m, req, label, checked) in &maps.requests {
                add(&mut map, format!("{m} /{}", req.join("/")), label, *checked);
            }
            (entries(map), Vec::new())
        }
    };
    Coverage {
        spec: spec_name,
        endpoints,
        not_in_spec,
        tables: entries(maps.tables),
        topics: entries(maps.topics),
        keys: entries(maps.keys),
        errors,
    }
}

fn collect_collection(maps: &mut Maps, c: &Collection, prefix: bool) {
    for (anc, item) in c.flatten() {
        let s = summary::step(0, &item.path, &item.request, &anc);
        let label = if prefix {
            format!("{}/{}", c.meta.name, item.path)
        } else {
            item.path.clone()
        };
        collect(maps, &label, &item.request, !s.no_check);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_normalise() {
        assert_eq!(
            url_segments("{{base_url}}/orders/{{id}}?x=1"),
            ["orders", "{}"]
        );
        assert_eq!(
            url_segments("https://api.x.dev/v1/orders/42"),
            ["v1", "orders", "{}"]
        );
        assert!(matches_path(
            &url_segments("/orders/{id}"),
            &url_segments("https://h/v1/orders/42")
        ));
        assert_eq!(key_pattern("order:{{id}}:x"), "order:*:x");
    }

    /// What `collect` records for a request whose test script is `code`:
    /// `(tables, topics, checked)`.
    fn uses_of(code: &str, lang: ScriptLang) -> (Vec<String>, Vec<String>, bool) {
        let mut r = Request::new("orders", "GET", "{{base_url}}/orders");
        r.scripts.tests = Some(rigel_model::Script {
            lang,
            code: code.to_owned(),
        });
        let s = summary::step(0, "orders", &r, &[]);
        let mut maps = Maps {
            requests: Vec::new(),
            tables: BTreeMap::new(),
            topics: BTreeMap::new(),
            keys: BTreeMap::new(),
        };
        collect(&mut maps, "orders", &r, !s.no_check);
        let checked = maps.requests.iter().all(|r| r.3);
        (
            maps.tables.into_keys().collect(),
            maps.topics.into_keys().collect(),
            checked,
        )
    }

    #[test]
    fn rigel_calls_count_like_pm() {
        let js = "rigel.test('stored', () => {\n  const rows = rigel.db.query('orders-db', 'SELECT id FROM orders WHERE id = $1', [1]);\n  rigel.expect(rows.length).to.equal(1);\n});\nrigel.messages.publish('kafka:orders', {});\n";
        let got = uses_of(js, ScriptLang::Js);
        assert_eq!(got, uses_of(&js.replace("rigel.", "pm."), ScriptLang::Js));
        assert_eq!(got.0, ["orders"]);
        assert_eq!(got.1, ["kafka:orders"]);
        assert!(got.2, "rigel.test / rigel.expect count as a check");
        let py = "def _c():\n    assert rigel.response.code == 200\n\nrigel.test('ok', _c)\nrigel.messages.wait_for('kafka:paid')\n";
        let got = uses_of(py, ScriptLang::Python);
        assert_eq!(
            got,
            uses_of(&py.replace("rigel.", "pm."), ScriptLang::Python)
        );
        assert_eq!(got.1, ["kafka:paid"]);
        assert!(got.2);
        // Without a check, the same calls are "called only".
        assert!(
            !uses_of(
                "rigel.db.query('orders-db', 'SELECT 1 FROM orders');",
                ScriptLang::Js
            )
            .2
        );
    }
}
