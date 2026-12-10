//! "What this tests": a plain-English summary of a folder, collection or item, built from
//! the files alone (no AI, no network). One line per check; a step that checks nothing is
//! flagged; code that is not recognised shows its test name and asks for a review.

use std::path::{Path, PathBuf};

use rigel_model::{Collection, Folder, Request, RequestKind, Script};
use serde::Serialize;

use crate::script::{self, Finding};

/// What a summary line says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// A recognised check.
    Check,
    /// A value saved for later steps.
    Save,
    /// A check that is not recognised: review the code.
    Custom,
    /// A problem: the step checks nothing, or a check always passes.
    Warning,
    /// Context (listening on a source, checks inherited from a folder).
    Note,
}

/// One line of a step's summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    /// What kind of line it is.
    pub kind: LineKind,
    /// The text, e.g. `HTTP status is 201`.
    pub text: String,
}

/// The summary of one item (one step of a test).
#[derive(Debug, Clone, Serialize)]
pub struct StepSummary {
    /// 1-based position in run order.
    pub n: usize,
    /// Item path inside the collection.
    pub path: String,
    /// Item name.
    pub name: String,
    /// `http`, `db`, `message`, ...
    pub kind: String,
    /// What the step does, e.g. `POST {{base_url}}/orders`.
    pub action: String,
    /// Checks, saves and warnings.
    pub lines: Vec<Line>,
    /// The step has no check of its own nor from a folder.
    pub no_check: bool,
}

/// The summary of a folder, collection or item.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    /// Folder (or collection / item) name.
    pub title: String,
    /// Path inside the collection (empty: the whole collection).
    pub scope: String,
    /// Steps in run order.
    pub steps: Vec<StepSummary>,
    /// Recognised checks.
    pub checks: usize,
    /// Checks that need a review (custom logic).
    pub custom: usize,
    /// Steps that check nothing.
    pub unchecked_steps: usize,
}

impl Summary {
    /// The summary as plain text, one line per check.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "{} ({} step{})\n",
            self.title,
            self.steps.len(),
            if self.steps.len() == 1 { "" } else { "s" }
        );
        for s in &self.steps {
            out.push_str(&format!("{}. {}: {}\n", s.n, s.name, s.action));
            for l in &s.lines {
                out.push_str("   ");
                out.push_str(mark(l.kind));
                out.push(' ');
                out.push_str(&l.text);
                out.push('\n');
            }
        }
        out.push_str(&format!(
            "{} check{}, {} to review, {} step{} without a check\n",
            self.checks,
            if self.checks == 1 { "" } else { "s" },
            self.custom,
            self.unchecked_steps,
            if self.unchecked_steps == 1 { "" } else { "s" },
        ));
        out
    }

    /// One string per line (for compact MCP results).
    pub fn lines(&self) -> Vec<String> {
        self.to_text().lines().map(str::to_owned).collect()
    }
}

/// The marker shown before a line in text output.
pub fn mark(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Check => "✓",
        LineKind::Save => "→",
        LineKind::Custom => "?",
        LineKind::Warning => "⚠",
        LineKind::Note => "·",
    }
}

/// Summarise `scope` (an item path, a folder path, or empty for the whole collection).
pub fn summarize(collection: &Collection, scope: &str) -> Result<Summary, String> {
    let scope = scope.trim_matches('/');
    let flat = collection.flatten();
    let selected: Vec<_> = flat
        .iter()
        .filter(|(anc, item)| {
            scope.is_empty()
                || item.path == scope
                || anc.iter().any(|f| !f.path.is_empty() && f.path == scope)
        })
        .collect();
    if selected.is_empty() {
        return Err(format!("nothing at `{scope}` in this collection"));
    }
    let title = if scope.is_empty() {
        collection.meta.name.clone()
    } else if let Some((_, it)) = selected.iter().find(|(_, it)| it.path == scope) {
        it.request.name.clone()
    } else {
        selected
            .first()
            .and_then(|(anc, _)| anc.iter().find(|f| f.path == scope))
            .map(|f| f.name.clone())
            .unwrap_or_else(|| scope.to_owned())
    };
    let mut steps = Vec::new();
    for (i, (anc, item)) in selected.iter().enumerate() {
        steps.push(step(i + 1, &item.path, &item.request, anc));
    }
    let count = |k: LineKind| {
        steps
            .iter()
            .flat_map(|s: &StepSummary| &s.lines)
            .filter(|l| l.kind == k)
            .count()
    };
    Ok(Summary {
        title,
        scope: scope.to_owned(),
        checks: count(LineKind::Check),
        custom: count(LineKind::Custom),
        unchecked_steps: steps.iter().filter(|s| s.no_check).count(),
        steps,
    })
}

/// Load the collection holding `path` (a collection, folder or item file) and summarise it.
pub fn summarize_path(path: &Path) -> Result<Summary, String> {
    let (root, scope) = locate(path)?;
    let c = rigel_model::fs::load_collection(&root).map_err(|e| e.to_string())?;
    summarize(&c, &scope)
}

/// The collection root holding `path` and the path inside it (`/`-separated).
pub fn locate(path: &Path) -> Result<(PathBuf, String), String> {
    let abs = rigel_model::portable::canonicalize(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let start = if abs.is_file() {
        abs.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        abs.clone()
    };
    let root = start
        .ancestors()
        .find(|a| a.join(rigel_model::fs::COLLECTION_FILE).is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            format!(
                "{} is not inside a collection (no {} above it)",
                path.display(),
                rigel_model::fs::COLLECTION_FILE
            )
        })?;
    let mut scope = abs
        .strip_prefix(&root)
        .unwrap_or(Path::new(""))
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if scope.ends_with(rigel_model::fs::FOLDER_FILE) {
        scope = scope
            .trim_end_matches(rigel_model::fs::FOLDER_FILE)
            .trim_end_matches('/')
            .to_owned();
    }
    if scope == rigel_model::fs::COLLECTION_FILE {
        scope.clear();
    }
    Ok((root, scope))
}

/// Summarise one item; `anc` are its folders (root first) whose `tests` scripts also run.
pub fn step(n: usize, path: &str, r: &Request, anc: &[&Folder]) -> StepSummary {
    let mut lines = Vec::new();
    let mut own_checks = 0usize;
    if let Some(pre) = &r.scripts.pre_request {
        for t in script::analyze(&pre.code, pre.lang) {
            for f in t.findings {
                match f {
                    Finding::Listen(s) => lines.push(Line {
                        kind: LineKind::Note,
                        text: format!("starts listening on {s} before it runs"),
                    }),
                    Finding::Save { var, from } => lines.push(Line {
                        kind: LineKind::Save,
                        text: format!("sets {var} from {from} before it runs"),
                    }),
                    _ => {}
                }
            }
        }
    }
    for ex in &r.extract {
        let from = match ex.from {
            rigel_model::ExtractFrom::Json => format!("response field `{}`", ex.path),
            rigel_model::ExtractFrom::Header => format!("header {}", ex.path),
            rigel_model::ExtractFrom::Regex => format!("the body (pattern `{}`)", ex.path),
            rigel_model::ExtractFrom::Status => "the HTTP status".into(),
        };
        lines.push(Line {
            kind: LineKind::Save,
            text: format!("saves {} from {from}", ex.name),
        });
    }
    if let Some(s) = &r.scripts.tests {
        own_checks += script_lines(s, &mut lines);
    }
    let inherited: usize = anc
        .iter()
        .filter_map(|f| f.scripts.tests.as_ref())
        .map(|s| {
            script::analyze(&s.code, s.lang)
                .iter()
                .map(|t| t.checks().count() + usize::from(t.has_custom()))
                .sum::<usize>()
        })
        .sum();
    let no_check = own_checks == 0 && inherited == 0;
    if no_check {
        lines.push(Line {
            kind: LineKind::Warning,
            text: "no check: this step asserts nothing".into(),
        });
    } else if own_checks == 0 {
        lines.push(Line {
            kind: LineKind::Note,
            text: format!("checked only by its folder's tests script ({inherited} check(s))"),
        });
    }
    StepSummary {
        n,
        path: path.to_owned(),
        name: r.name.clone(),
        kind: r.kind.as_str().to_owned(),
        action: action(r),
        lines,
        no_check,
    }
}

/// Lines for one tests script; returns how many checks (recognised or custom) it has.
fn script_lines(s: &Script, lines: &mut Vec<Line>) -> usize {
    let mut checks = 0;
    for t in script::analyze(&s.code, s.lang) {
        let n_checks = t.checks().count();
        for f in &t.findings {
            match f {
                Finding::Check {
                    text,
                    always_passes,
                    ..
                } => {
                    if *always_passes {
                        lines.push(Line {
                            kind: LineKind::Warning,
                            text: format!(
                                "{}{text}",
                                t.name
                                    .as_ref()
                                    .map(|n| format!("“{n}”: "))
                                    .unwrap_or_default()
                            ),
                        });
                    } else {
                        checks += 1;
                        lines.push(Line {
                            kind: LineKind::Check,
                            text: text.clone(),
                        });
                    }
                }
                Finding::Save { var, from } => lines.push(Line {
                    kind: LineKind::Save,
                    text: format!("saves {var} from {from}"),
                }),
                Finding::Custom | Finding::Listen(_) => {}
            }
        }
        let saves = t.findings.iter().any(|f| matches!(f, Finding::Save { .. }));
        let only_saves = saves && n_checks == 0 && !t.has_custom();
        // A named test with code we do not recognise (or a raise/throw): review it.
        if t.has_custom() || (t.name.is_some() && n_checks == 0 && !only_saves && t.has_code) {
            checks += 1;
            lines.push(Line {
                kind: LineKind::Custom,
                text: format!(
                    "{}custom logic, review the code",
                    t.name
                        .as_ref()
                        .map(|n| format!("“{n}”: "))
                        .unwrap_or_default()
                ),
            });
        }
    }
    checks
}

/// What an item does, e.g. `POST {{base_url}}/orders` or `queries orders on orders-db`.
pub fn action(r: &Request) -> String {
    match r.kind {
        RequestKind::Db => match &r.db {
            Some(db) => db_action(&db.connection, &db.sql, &db.params),
            None => "database query (no [db] section)".into(),
        },
        RequestKind::Message => match &r.message {
            Some(m) => {
                let conn = if m.connection.is_empty() {
                    String::new()
                } else {
                    format!(" (connection {})", m.connection)
                };
                if let Some(p) = &m.publish {
                    let key = if p.key.is_empty() {
                        String::new()
                    } else {
                        format!(" with key {}", p.key)
                    };
                    format!("publishes a message to {}{key}{conn}", m.source)
                } else if let Some(w) = &m.wait {
                    let secs = if w.timeout_ms == 0 {
                        "the default time".to_owned()
                    } else {
                        format_ms(w.timeout_ms)
                    };
                    let mut what = Vec::new();
                    if let Some(f) = &w.filter {
                        if let Some(k) = &f.key {
                            what.push(format!("key is {k}"));
                        }
                        if let Some(b) = &f.body_contains {
                            what.push(format!("body contains \"{b}\""));
                        }
                        if let Some(p) = &f.json_path {
                            what.push(match &f.json_value {
                                Some(v) => format!("{p} is {v}"),
                                None => format!("{p} is present"),
                            });
                        }
                    }
                    let filter = if what.is_empty() {
                        "any message".to_owned()
                    } else {
                        format!("a message where {}", what.join(" and "))
                    };
                    format!("waits up to {secs} on {}{conn} for {filter}", m.source)
                } else {
                    format!("message step on {}{conn}", m.source)
                }
            }
            None => "message step (no [message] section)".into(),
        },
        RequestKind::Kafka => match &r.kafka {
            Some(k) if k.consume.is_some() => format!("consumes from Kafka topic {}", k.topic),
            Some(k) => format!("produces to Kafka topic {}", k.topic),
            None => "Kafka step".into(),
        },
        RequestKind::Mail => match &r.mail {
            Some(m) => format!(
                "sends an e-mail \"{}\" to {}",
                m.subject,
                m.to.first().map_or("nobody", String::as_str)
            ),
            None => "e-mail step".into(),
        },
        k if k.is_http_like() => format!("{} {}", r.method.to_uppercase(), r.url),
        k => format!("{} {}", k.as_str(), r.url),
    }
}

fn format_ms(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// A database statement in plain English.
pub fn db_action(connection: &str, sql: &str, params: &[String]) -> String {
    let sql = sql.trim();
    // Redis / MongoDB statements: `SELECT {"op": ..., "target": ...}`.
    if let Some(json) = sql
        .strip_prefix("SELECT ")
        .or_else(|| sql.strip_prefix("select "))
        .map(str::trim)
        .filter(|j| j.starts_with('{'))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(json)
    {
        let op = v.get("op").and_then(|o| o.as_str()).unwrap_or("?");
        let target = v.get("target").and_then(|o| o.as_str()).unwrap_or("?");
        return match op {
            "find" | "find_one" | "aggregate" | "count" => {
                format!("{op} in collection {target} on {connection}")
            }
            _ => format!("Redis {} {target} on {connection}", op.to_uppercase()),
        };
    }
    let filled = fill_params(sql, params);
    let info = sql_info(&filled);
    let verb = match info.verb.as_str() {
        "select" | "with" => "reads",
        "insert" => "inserts into",
        "update" => "updates",
        "delete" => "deletes from",
        "" => "runs SQL on",
        other => return format!("runs {} on {connection}", other.to_uppercase()),
    };
    let tables = if info.tables.is_empty() {
        String::new()
    } else {
        format!(" {}", info.tables.join(", "))
    };
    let filter = info
        .filter
        .map(|w| format!(" where {w}"))
        .unwrap_or_default();
    if info.verb.is_empty() {
        format!("{verb} {connection}")
    } else {
        format!("{verb}{tables} on {connection}{filter}")
    }
}

/// `$1`, `?`, `@P1`, `:1` placeholders replaced by their params (for reading only).
fn fill_params(sql: &str, params: &[String]) -> String {
    let mut out = String::with_capacity(sql.len());
    let b = sql.as_bytes();
    let mut i = 0;
    let mut q = 0usize;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let ch = b[i];
        if let Some(c) = quote {
            if ch == c {
                quote = None;
            }
            out.push(ch as char);
            i += 1;
            continue;
        }
        if ch == b'\'' || ch == b'"' {
            quote = Some(ch);
            out.push(ch as char);
            i += 1;
            continue;
        }
        let numbered = |start: usize| {
            let digits: String = sql[start..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            (!digits.is_empty()).then(|| (digits.parse::<usize>().unwrap_or(0), digits.len()))
        };
        if ch == b'?' {
            match params.get(q) {
                Some(p) => out.push_str(p),
                None => out.push('?'),
            }
            q += 1;
            i += 1;
            continue;
        }
        let prefix = if ch == b'$' || ch == b':' {
            1
        } else if sql[i..].starts_with("@P") || sql[i..].starts_with("@p") {
            2
        } else {
            0
        };
        if prefix > 0
            && let Some((n, len)) = numbered(i + prefix)
            && n >= 1
            && let Some(p) = params.get(n - 1)
        {
            out.push_str(p);
            i += prefix + len;
            continue;
        }
        // Copy one UTF-8 character.
        let ch_len = sql[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&sql[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// What a SQL statement touches: verb, tables, WHERE clause.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SqlInfo {
    /// First keyword, lower case.
    pub verb: String,
    /// Tables named after FROM / JOIN / INTO / UPDATE.
    pub tables: Vec<String>,
    /// The WHERE clause, shortened.
    pub filter: Option<String>,
}

/// Read the verb, tables and WHERE clause of a SQL statement (no full parse).
pub fn sql_info(sql: &str) -> SqlInfo {
    let words: Vec<&str> = sql.split_whitespace().collect();
    let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    let verb = lower.first().cloned().unwrap_or_default();
    let mut tables = Vec::new();
    for (i, w) in lower.iter().enumerate() {
        let next_is_table = matches!(w.as_str(), "from" | "join" | "into")
            || (w == "update" && i == 0)
            || (w == "table" && i > 0);
        if next_is_table && let Some(t) = words.get(i + 1) {
            let t = t
                .trim_matches(|c: char| c == ',' || c == ';' || c == '(' || c == ')')
                .trim_matches(['"', '`', '[', ']']);
            if !t.is_empty()
                && !t.starts_with('(')
                && !t.eq_ignore_ascii_case("select")
                && !tables.iter().any(|x: &String| x == t)
            {
                tables.push(t.to_owned());
            }
        }
    }
    let filter = lower.iter().position(|w| w == "where").map(|p| {
        let end = lower[p + 1..]
            .iter()
            .position(|w| {
                matches!(
                    w.as_str(),
                    "order" | "group" | "limit" | "returning" | "having" | "offset"
                )
            })
            .map_or(words.len(), |e| p + 1 + e);
        let w = words[p + 1..end].join(" ");
        let w = w.trim_end_matches(';').to_owned();
        if w.chars().count() > 120 {
            format!("{}…", w.chars().take(120).collect::<String>())
        } else {
            w
        }
    });
    SqlInfo {
        verb,
        tables,
        filter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_in_plain_english() {
        assert_eq!(
            db_action(
                "orders-db",
                "SELECT status FROM orders WHERE id = $1 LIMIT 1",
                &["{{order_id}}".into()]
            ),
            "reads orders on orders-db where id = {{order_id}}"
        );
        assert_eq!(
            db_action(
                "cache",
                r#"SELECT {"op": "get", "target": "order:{{id}}"}"#,
                &[]
            ),
            "Redis GET order:{{id}} on cache"
        );
        assert_eq!(
            sql_info("update accounts set x = 1 where id = ?").tables,
            ["accounts"]
        );
    }
}
