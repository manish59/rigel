//! Pure logic of the Database window: statement splitting, completion, the
//! write guard, the result grid, connection forms and the "use in test" snippet.
//! No gpui here, so everything is unit-tested against a real SQLite file.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use rigel_db::core::{ColumnInfo, SchemaNode, TableInfo};
use rigel_db::{
    Column, ConnectionConfig, DbValue, Dialect, SchemaInfo, SqlClass, classify, config::PortValue,
};

// ---- statement splitting ----------------------------------------------------

/// One statement of a script: its byte range in the source and trimmed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    /// Byte range of the trimmed statement in the source text.
    pub range: Range<usize>,
    /// The statement without its trailing `;`.
    pub text: String,
}

/// Split a script on `;`, honouring quotes, comments and `$tag$` bodies.
/// Empty and comment-only statements are dropped.
pub fn split_statements(sql: &str) -> Vec<Stmt> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i) = (0usize, 0usize);
    let push = |out: &mut Vec<Stmt>, from: usize, to: usize| {
        let raw = &sql[from..to];
        let lead = raw.len() - raw.trim_start().len();
        let t = raw.trim();
        if !t.is_empty() && !only_comments(t) {
            out.push(Stmt {
                range: from + lead..from + lead + t.len(),
                text: t.to_owned(),
            });
        }
    };
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' | b'`' => {
                let q = b[i];
                i += 1;
                while i < b.len() {
                    if b[i] == q {
                        if b.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'$' => {
                // `$tag$ ... $tag$`
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                if b.get(j) == Some(&b'$') && !b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    let tag = &sql[i..=j];
                    match sql[j + 1..].find(tag) {
                        Some(p) => i = j + 1 + p + tag.len(),
                        None => i = b.len(),
                    }
                } else {
                    i += 1;
                }
            }
            b';' => {
                push(&mut out, start, i);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    push(&mut out, start, sql.len());
    out
}

fn only_comments(t: &str) -> bool {
    let mut rest = t.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("--") {
            rest = r.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return rest.is_empty();
        }
    }
}

/// The statement under the caret: the one containing it, else the nearest
/// before it, else the first after.
pub fn statement_at(stmts: &[Stmt], caret: usize) -> Option<&Stmt> {
    stmts
        .iter()
        .find(|s| s.range.start <= caret && caret <= s.range.end)
        .or_else(|| stmts.iter().rev().find(|s| s.range.end < caret))
        .or_else(|| stmts.first())
}

// ---- write guard ---------------------------------------------------------------

/// What to do with a run before sending it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// Safe to send.
    Run,
    /// A statement writes while the session is read-only.
    Refused(String),
    /// A write on a production connection: ask for the typed phrase first.
    NeedsConfirm {
        /// Why the statement counts as a write.
        reason: String,
    },
}

/// Decide whether `stmts` may be sent. The classifier is the same one the CLI
/// and `pm.db` use, so the three agree.
pub fn guard(
    stmts: &[String],
    kind: &str,
    allow_writes: bool,
    production: bool,
    confirmed: bool,
) -> Guard {
    let dialect = Dialect::for_kind(kind);
    for s in stmts {
        if let SqlClass::Write(reason) = classify(s, dialect) {
            if !allow_writes {
                return Guard::Refused(format!(
                    "{reason}. Turn on \"Allow writes\" for this session to run it"
                ));
            }
            if production && !confirmed {
                return Guard::NeedsConfirm { reason };
            }
        }
    }
    Guard::Run
}

/// True when `typed` is the exact confirmation phrase (the connection name).
pub fn confirm_matches(typed: &str, connection: &str) -> bool {
    !connection.is_empty() && typed.trim() == connection
}

// ---- completion ------------------------------------------------------------------

/// What a completion inserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompKind {
    /// SQL keyword.
    Keyword,
    /// Table or view.
    Table,
    /// Column.
    Column,
}

/// One completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Text shown and inserted.
    pub label: String,
    /// Kind, for the icon and ranking.
    pub kind: CompKind,
    /// Extra text (column type, owning table).
    pub detail: String,
}

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "LEFT JOIN",
    "INNER JOIN",
    "ON",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS NULL",
    "IS NOT NULL",
    "LIKE",
    "BETWEEN",
    "DISTINCT",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION",
    "EXISTS",
    "DESC",
    "ASC",
    "WITH",
    "EXPLAIN",
];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The identifier prefix ending at `caret` (byte offset), its byte range and an
/// optional `qualifier.` before it.
pub fn word_at(text: &str, caret: usize) -> (Range<usize>, String, Option<String>) {
    let caret = caret.min(text.len());
    let caret = (0..=caret)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    let before = &text[..caret];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident(*c))
        .last()
        .map_or(caret, |(i, _)| i);
    let prefix = text[start..caret].to_owned();
    let qual = text[..start].strip_suffix('.').map(|q| {
        let s = q
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_ident(*c))
            .last()
            .map_or(q.len(), |(i, _)| i);
        q[s..].to_owned()
    });
    (start..caret, prefix, qual.filter(|q| !q.is_empty()))
}

/// Tables named after FROM / JOIN / UPDATE / INTO: `(alias or name, table name)`.
pub fn referenced_tables(text: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = text
        .split(|c: char| !(is_ident(c) || c == '.' || c == '"' || c == '`'))
        .filter(|w| !w.is_empty())
        .collect();
    let stop: HashSet<&str> = [
        "WHERE", "ON", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "CROSS", "GROUP", "ORDER",
        "LIMIT", "SET", "VALUES", "UNION", "HAVING", "USING", "FULL", "NATURAL", "SELECT", "FROM",
        "AS",
    ]
    .into_iter()
    .collect();
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if !matches!(
            w.to_ascii_uppercase().as_str(),
            "FROM" | "JOIN" | "UPDATE" | "INTO"
        ) {
            continue;
        }
        let Some(raw) = words.get(i + 1) else {
            continue;
        };
        let table = raw
            .rsplit('.')
            .next()
            .unwrap_or(raw)
            .trim_matches(['"', '`'])
            .to_owned();
        if table.is_empty() || stop.contains(table.to_ascii_uppercase().as_str()) {
            continue;
        }
        let mut alias = table.clone();
        let mut j = i + 2;
        if words.get(j).is_some_and(|a| a.eq_ignore_ascii_case("AS")) {
            j += 1;
        }
        if let Some(a) = words.get(j)
            && !stop.contains(a.to_ascii_uppercase().as_str())
        {
            alias = a.trim_matches(['"', '`']).to_owned();
        }
        out.push((alias, table));
    }
    out
}

fn find_table<'a>(schema: &'a SchemaInfo, name: &str) -> Option<&'a TableInfo> {
    schema
        .schemas
        .iter()
        .flat_map(|s| &s.tables)
        .find(|t| t.name.eq_ignore_ascii_case(name))
}

/// Completion candidates at `caret`, best first, at most `limit`.
///
/// `alias.` and `table.` complete that table's columns; otherwise columns of
/// tables already used in the statement come first, then tables, then keywords.
pub fn candidates(
    text: &str,
    caret: usize,
    schema: Option<&SchemaInfo>,
    limit: usize,
) -> Vec<Completion> {
    let (_, prefix, qual) = word_at(text, caret);
    let lp = prefix.to_lowercase();
    let matches = |s: &str| {
        let l = s.to_lowercase();
        l.starts_with(&lp) && l != lp
    };
    let mut out: Vec<Completion> = Vec::new();
    let col = |c: &ColumnInfo, table: &str| Completion {
        label: c.name.clone(),
        kind: CompKind::Column,
        detail: format!("{} · {table}", c.data_type),
    };
    if let Some(q) = qual {
        let refs = referenced_tables(text);
        let tname = refs
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(&q))
            .map_or(q.clone(), |(_, t)| t.clone());
        if let Some(t) = schema.and_then(|s| find_table(s, &tname)) {
            out.extend(
                t.columns
                    .iter()
                    .filter(|c| lp.is_empty() || matches(&c.name))
                    .map(|c| col(c, &t.name)),
            );
        }
        out.truncate(limit);
        return out;
    }
    if lp.is_empty() {
        return out;
    }
    let mut seen = HashSet::new();
    if let Some(schema) = schema {
        for (_, t) in referenced_tables(text) {
            if let Some(ti) = find_table(schema, &t) {
                for c in ti.columns.iter().filter(|c| matches(&c.name)) {
                    if seen.insert(c.name.to_lowercase()) {
                        out.push(col(c, &ti.name));
                    }
                }
            }
        }
        for t in schema.schemas.iter().flat_map(|s| &s.tables) {
            if matches(&t.name) {
                out.push(Completion {
                    label: t.name.clone(),
                    kind: CompKind::Table,
                    detail: format!("{} columns", t.columns.len()),
                });
            }
        }
    }
    out.extend(KEYWORDS.iter().filter(|k| matches(k)).map(|k| Completion {
        label: (*k).to_owned(),
        kind: CompKind::Keyword,
        detail: String::new(),
    }));
    out.truncate(limit);
    out
}

// ---- identifiers & snippets ------------------------------------------------------

/// Quote an identifier for `kind` unless it is a plain lower-case word.
pub fn quote_ident(kind: &str, name: &str) -> String {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    if plain {
        return name.to_owned();
    }
    match Dialect::for_kind(kind) {
        Dialect::MySql => format!("`{}`", name.replace('`', "``")),
        Dialect::MsSql => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

/// A preview statement for a table in the connection's dialect (first 100 rows).
pub fn preview_sql(kind: &str, schema: &str, table: &str) -> String {
    let t = quote_ident(kind, table);
    let q = match Dialect::for_kind(kind) {
        Dialect::Postgres | Dialect::MsSql if !schema.is_empty() && schema != "main" => {
            format!("{}.{t}", quote_ident(kind, schema))
        }
        _ => t,
    };
    match Dialect::for_kind(kind) {
        Dialect::MsSql => format!("SELECT TOP 100 * FROM {q}"),
        Dialect::Generic => format!(
            "SELECT {}",
            serde_json::json!({"op": "find", "target": table, "args": {"limit": 100}})
        ),
        _ => format!("SELECT * FROM {q} LIMIT 100"),
    }
}

/// A `pm.db.query` call plus an assertion template, ready to paste into a script.
pub fn test_snippet(connection: &str, sql: &str) -> String {
    let sql_js = serde_json::Value::String(sql.trim().trim_end_matches(';').trim().to_owned());
    let name_js = serde_json::Value::String(connection.to_owned());
    format!(
        "const rows = await pm.db.query({name_js}, {sql_js}, []);\n\
         pm.test(\"query returns the expected rows\", () => {{\n  \
         pm.expect(rows.length).to.be.above(0);\n  \
         // pm.expect(rows[0].<column>).to.eql(<expected>);\n}});\n"
    )
}

// ---- results grid ----------------------------------------------------------------

/// Rows kept in memory for one result. Rendering only touches visible rows.
#[derive(Debug, Default)]
pub struct Grid {
    /// Columns.
    pub columns: Vec<Column>,
    /// Loaded rows.
    pub rows: Vec<Vec<DbValue>>,
    /// Column widths in logical px.
    pub widths: Vec<f32>,
    /// The server had more rows than the cap.
    pub truncated: bool,
    /// Wall time of the statement.
    pub elapsed_ms: u64,
    /// The selected cell `(row, column)`.
    pub selected: Option<(usize, usize)>,
    /// Incoming rows still to drop (reloading with a higher cap).
    skip: usize,
}

/// Minimum column width in px.
pub const MIN_COL: f32 = 48.0;

impl Grid {
    /// Start a fresh result with these columns.
    pub fn begin(columns: Vec<Column>) -> Self {
        let widths = columns
            .iter()
            .map(|c| ((c.name.chars().count() as f32) * 8.0 + 28.0).clamp(80.0, 260.0))
            .collect();
        Self {
            columns,
            widths,
            ..Self::default()
        }
    }

    /// Continue the same result with a higher row cap: the rows already held
    /// arrive again and are dropped.
    pub fn begin_extend(&mut self) {
        self.skip = self.rows.len();
        self.truncated = false;
    }

    /// Append a batch (dropping rows already held after [`Grid::begin_extend`]).
    pub fn push_batch(&mut self, mut batch: Vec<Vec<DbValue>>) {
        if self.skip > 0 {
            let d = self.skip.min(batch.len());
            batch.drain(..d);
            self.skip -= d;
        }
        let first = self.rows.is_empty();
        self.rows.extend(batch);
        if first {
            // Widen columns from the first rows (cheap sample).
            for r in self.rows.iter().take(50) {
                for (i, v) in r.iter().enumerate() {
                    if let Some(w) = self.widths.get_mut(i) {
                        let n = v.display().chars().take(40).count() as f32;
                        *w = w.max((n * 7.4 + 20.0).min(320.0));
                    }
                }
            }
        }
    }

    /// Text of one cell, shortened for drawing.
    pub fn cell_label(&self, r: usize, c: usize) -> Option<String> {
        let v = self.rows.get(r)?.get(c)?;
        let s = v.display();
        Some(if s.chars().count() > 300 {
            let mut t: String = s.chars().take(300).collect();
            t.push('…');
            t
        } else {
            s.replace('\n', " ")
        })
    }

    /// Full text of one cell (NULL is empty).
    pub fn cell_text(&self, r: usize, c: usize) -> Option<String> {
        let v = self.rows.get(r)?.get(c)?;
        Some(match v {
            DbValue::Null => String::new(),
            v => v.display(),
        })
    }

    /// One row as tab-separated text.
    pub fn row_text(&self, r: usize) -> Option<String> {
        let row = self.rows.get(r)?;
        Some(
            row.iter()
                .map(|v| match v {
                    DbValue::Null => String::new(),
                    v => v.display().replace(['\t', '\n'], " "),
                })
                .collect::<Vec<_>>()
                .join("\t"),
        )
    }

    /// All loaded rows as RFC 4180 CSV (header first, NULL empty).
    pub fn to_csv(&self) -> String {
        fn field(s: &str) -> String {
            if s.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_owned()
            }
        }
        let mut out = String::with_capacity(self.rows.len() * 24);
        let head: Vec<String> = self.columns.iter().map(|c| field(&c.name)).collect();
        out.push_str(&head.join(","));
        out.push_str("\r\n");
        for r in &self.rows {
            let line: Vec<String> = r
                .iter()
                .map(|v| match v {
                    DbValue::Null => String::new(),
                    v => field(&v.display()),
                })
                .collect();
            out.push_str(&line.join(","));
            out.push_str("\r\n");
        }
        out
    }

    fn row_json(&self, r: &[DbValue]) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for (c, v) in self.columns.iter().zip(r) {
            let mut key = c.name.clone();
            let mut n = 2;
            while m.contains_key(&key) {
                key = format!("{}_{n}", c.name);
                n += 1;
            }
            m.insert(key, v.to_json());
        }
        serde_json::Value::Object(m)
    }

    /// All loaded rows as a pretty JSON array of objects.
    pub fn to_json(&self) -> String {
        let arr: Vec<_> = self.rows.iter().map(|r| self.row_json(r)).collect();
        serde_json::to_string_pretty(&arr).unwrap_or_default()
    }

    /// One row as a JSON object.
    pub fn row_as_json(&self, r: usize) -> Option<String> {
        let row = self.rows.get(r)?;
        serde_json::to_string_pretty(&self.row_json(row)).ok()
    }

    /// Resize a column (clamped).
    pub fn set_width(&mut self, c: usize, w: f32) {
        if let Some(x) = self.widths.get_mut(c) {
            *x = w.clamp(MIN_COL, 1200.0);
        }
    }

    /// Total content width in px.
    pub fn total_width(&self) -> f32 {
        self.widths.iter().sum::<f32>() + 40.0
    }
}

// ---- connection tree ---------------------------------------------------------------

/// What a tree row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A connection from `databases/`.
    Connection,
    /// A schema (or database / keyspace).
    Schema,
    /// A table, view or collection.
    Table,
    /// A column.
    Column,
    /// An index.
    Index,
    /// Loading or error placeholder.
    Note,
}

/// One visible row of the connection / schema tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// Nesting depth.
    pub depth: usize,
    /// Row kind.
    pub kind: RowKind,
    /// Display text.
    pub label: String,
    /// Dim text after the label (type, kind).
    pub detail: String,
    /// Stable key (also the expansion key).
    pub key: String,
    /// Can expand.
    pub expandable: bool,
    /// Is expanded.
    pub expanded: bool,
}

/// Schema loading state of one connection, as the tree needs it.
#[derive(Debug, Clone)]
pub enum SchemaState {
    /// Connecting or introspecting.
    Loading,
    /// Loaded.
    Ready(SchemaInfo),
    /// Failed with a message.
    Failed(String),
}

/// Key of a connection row.
pub fn conn_key(name: &str) -> String {
    format!("c:{name}")
}

/// Key of a schema row.
pub fn schema_key(conn: &str, schema: &str) -> String {
    format!("s:{conn}/{schema}")
}

/// Key of a table row.
pub fn table_key(conn: &str, schema: &str, table: &str) -> String {
    format!("t:{conn}/{schema}/{table}")
}

fn leaf(depth: usize, kind: RowKind, label: &str, detail: String, key: String) -> TreeRow {
    TreeRow {
        depth,
        kind,
        label: label.to_owned(),
        detail,
        key,
        expandable: false,
        expanded: false,
    }
}

fn table_rows(
    conn: &str,
    sch: &SchemaNode,
    t: &TableInfo,
    expanded: &HashSet<String>,
    out: &mut Vec<TreeRow>,
) {
    let key = table_key(conn, &sch.name, &t.name);
    let open = expanded.contains(&key);
    out.push(TreeRow {
        depth: 2,
        kind: RowKind::Table,
        label: t.name.clone(),
        detail: match t.kind {
            rigel_db::core::TableKind::Table => String::new(),
            rigel_db::core::TableKind::View => "view".into(),
        },
        key: key.clone(),
        expandable: true,
        expanded: open,
    });
    if !open {
        return;
    }
    for c in &t.columns {
        let d = format!(
            "{}{}{}",
            c.data_type,
            if c.primary_key { " · PK" } else { "" },
            if c.nullable { "" } else { " · not null" }
        );
        out.push(leaf(
            3,
            RowKind::Column,
            &c.name,
            d,
            format!("{key}/c:{}", c.name),
        ));
    }
    for ix in &t.indexes {
        let d = format!(
            "{}({})",
            if ix.unique { "unique " } else { "" },
            ix.columns.join(", ")
        );
        out.push(leaf(
            3,
            RowKind::Index,
            &ix.name,
            d,
            format!("{key}/i:{}", ix.name),
        ));
    }
}

/// Flatten the tree. Columns and indexes of a table are only materialised while it is expanded.
pub fn flatten(
    conns: &[(String, String)],
    expanded: &HashSet<String>,
    states: &HashMap<String, SchemaState>,
) -> Vec<TreeRow> {
    let mut out = Vec::new();
    for (name, kind) in conns {
        let ck = conn_key(name);
        let open = expanded.contains(&ck);
        out.push(TreeRow {
            depth: 0,
            kind: RowKind::Connection,
            label: name.clone(),
            detail: kind.clone(),
            key: ck,
            expandable: true,
            expanded: open,
        });
        if !open {
            continue;
        }
        let note = |t: &str| leaf(1, RowKind::Note, t, String::new(), format!("n:{name}/{t}"));
        match states.get(name) {
            None | Some(SchemaState::Loading) => {
                out.push(note("Loading…"));
            }
            Some(SchemaState::Failed(e)) => out.push(note(e)),
            Some(SchemaState::Ready(info)) => {
                if info.schemas.iter().all(|s| s.tables.is_empty()) {
                    out.push(note("No tables"));
                }
                for sch in &info.schemas {
                    let sk = schema_key(name, &sch.name);
                    let sopen = expanded.contains(&sk);
                    out.push(TreeRow {
                        depth: 1,
                        kind: RowKind::Schema,
                        label: sch.name.clone(),
                        detail: sch.tables.len().to_string(),
                        key: sk,
                        expandable: true,
                        expanded: sopen,
                    });
                    if sopen {
                        for t in &sch.tables {
                            table_rows(name, sch, t, expanded, &mut out);
                        }
                    }
                }
            }
        }
    }
    out
}

// ---- history ------------------------------------------------------------------------

/// One entry of a connection's query history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// The SQL as run.
    pub sql: String,
    /// It finished without error.
    pub ok: bool,
    /// Milliseconds it took.
    pub ms: u64,
}

/// Entries kept per connection.
pub const HISTORY_CAP: usize = 100;

/// Push to the front, dropping an identical previous entry and trimming to the cap.
pub fn push_history(h: &mut Vec<HistoryEntry>, e: HistoryEntry) {
    h.retain(|x| x.sql != e.sql);
    h.insert(0, e);
    h.truncate(HISTORY_CAP);
}

// ---- new connection form -------------------------------------------------------------

/// Connection kinds the form offers: `(kind, label, default port)`.
pub const KINDS: &[(&str, &str, Option<u16>)] = &[
    ("postgres", "PostgreSQL", Some(5432)),
    ("mysql", "MySQL", Some(3306)),
    ("mssql", "SQL Server", Some(1433)),
    ("sqlite", "SQLite", None),
    ("mongodb", "MongoDB", Some(27017)),
    ("redis", "Redis", Some(6379)),
    ("dynamodb", "DynamoDB", None),
];

/// Default port of `kind`, if it has one.
pub fn default_port(kind: &str) -> Option<u16> {
    KINDS.iter().find(|(k, _, _)| *k == kind).and_then(|k| k.2)
}

/// One input of the connection form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// File name (stem) in `databases/`.
    Name,
    /// Host name.
    Host,
    /// Port.
    Port,
    /// Database name (Redis: db index).
    Database,
    /// SQLite file path.
    File,
    /// User name.
    User,
    /// Password value (stored in the keychain) or secret variable name.
    Password,
    /// Connection URL value (stored in the keychain) or secret variable name.
    Url,
    /// AWS region (DynamoDB).
    Region,
    /// Custom endpoint, e.g. DynamoDB Local.
    Endpoint,
    /// AWS credentials profile.
    Profile,
}

/// The kind connects with a full URL as an alternative to host and port.
pub fn offers_url(kind: &str) -> bool {
    matches!(kind, "mongodb" | "redis")
}

/// The inputs shown for `kind`, in order. Only settings the driver reads are offered.
pub fn fields_for(kind: &str, use_url: bool) -> Vec<Field> {
    use Field::*;
    match kind {
        "sqlite" => vec![Name, File],
        "dynamodb" => vec![Name, Region, Endpoint, Profile],
        "mongodb" | "redis" if use_url => vec![Name, Url, Database],
        _ => vec![Name, Host, Port, Database, User, Password],
    }
}

/// Label of `field` for `kind`.
pub fn field_label(kind: &str, field: Field, existing_secret: bool) -> &'static str {
    match field {
        Field::Name => "Name",
        Field::Host => "Host",
        Field::Port => "Port",
        Field::Database if kind == "redis" => "DB index",
        Field::Database => "Database",
        Field::File => "Database file",
        Field::User => "User",
        Field::Password if existing_secret => "Password variable",
        Field::Password => "Password",
        Field::Url if existing_secret => "URL variable",
        Field::Url => "Connection URL",
        Field::Region => "Region",
        Field::Endpoint => "Endpoint",
        Field::Profile => "AWS profile",
    }
}

/// Hint shown in an empty `field` for `kind`. Always reads as an example, never as a value.
pub fn field_hint(kind: &str, field: Field, existing_secret: bool) -> String {
    match field {
        Field::Name => "e.g. orders-db (file name in databases/)".into(),
        Field::Host => "e.g. db.internal or {{db_host}}".into(),
        Field::Port => format!("e.g. {}", default_port(kind).unwrap_or(5432)),
        Field::Database => match kind {
            "redis" => "e.g. 0 (optional)".into(),
            "mongodb" => "e.g. shop (optional, default test)".into(),
            _ => "e.g. shop (optional)".into(),
        },
        Field::File => "e.g. /path/to/app.sqlite".into(),
        Field::User => "e.g. app_user".into(),
        Field::Password if existing_secret => "e.g. DB_PASSWORD (name of a secret variable)".into(),
        Field::Password => "saved in the OS keychain, never in the collection".into(),
        Field::Url if existing_secret => "e.g. DB_URL (name of a secret variable)".into(),
        Field::Url if kind == "redis" => {
            "e.g. redis://user:pass@host:6379 (saved in the keychain)".into()
        }
        Field::Url => "e.g. mongodb+srv://user:pass@cluster/db (saved in the keychain)".into(),
        Field::Region => "e.g. us-east-1".into(),
        Field::Endpoint => "optional, e.g. http://localhost:8000 for DynamoDB Local".into(),
        Field::Profile => "optional, e.g. default (from ~/.aws)".into(),
    }
}

/// Raw form values. Fields the kind does not use are ignored.
#[derive(Clone, Default)]
pub struct Form {
    /// Driver kind.
    pub kind: String,
    /// File name (stem) in `databases/`.
    pub name: String,
    /// Host or `{{var}}`.
    pub host: String,
    /// Port text or `{{var}}`.
    pub port: String,
    /// Database name (Redis: db index).
    pub database: String,
    /// SQLite file path.
    pub file: String,
    /// User.
    pub user: String,
    /// The password itself, or (with `existing_secret`) the NAME of a secret variable.
    pub password: String,
    /// The connection URL itself, or (with `existing_secret`) the NAME of a secret variable.
    pub url: String,
    /// MongoDB / Redis: connect with a URL instead of host and port.
    pub use_url: bool,
    /// Advanced: the password / URL fields hold existing secret variable names.
    pub existing_secret: bool,
    /// DynamoDB region.
    pub region: String,
    /// DynamoDB endpoint.
    pub endpoint: String,
    /// DynamoDB credentials profile.
    pub profile: String,
    /// Environments the connection exists in (empty: all).
    pub environments: Vec<String>,
    /// Editing: credential fields that already have a saved value (left empty, they keep it).
    pub saved_secrets: Vec<Field>,
}

/// Hint in an edited connection's credential fields.
pub const KEEP_HINT: &str = "Leave empty to keep the saved value";

impl std::fmt::Debug for Form {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Form")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("existing_secret", &self.existing_secret)
            .finish_non_exhaustive()
    }
}

/// A validation problem, tied to the field it is about when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormError {
    /// The field to mark, if any.
    pub field: Option<Field>,
    /// Plain-words message.
    pub msg: String,
}

impl FormError {
    fn at(field: Field, msg: impl Into<String>) -> Self {
        Self {
            field: Some(field),
            msg: msg.into(),
        }
    }
}

/// What Save writes: the on-disk config (references only) and the secret values to put in
/// the keychain first, as `(variable name, value)`.
pub struct Built {
    /// File stem in `databases/`.
    pub name: String,
    /// Config written to `databases/<name>.toml`. Has no secret values.
    pub config: ConnectionConfig,
    /// Secret values typed into the form, keyed by the generated variable name.
    pub secrets: Vec<(String, String)>,
}

impl std::fmt::Debug for Built {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.secrets.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("Built")
            .field("name", &self.name)
            .field("config", &self.config)
            .field("secrets", &names)
            .finish()
    }
}

/// A secret reference is a variable name, never the secret itself.
pub fn valid_secret_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.len() <= 64
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Generated secret variable name: `DB_<NAME>_<WHAT>`, upper-case, `_` for anything else.
pub fn secret_var_name(conn: &str, what: &str) -> String {
    let mut stem: String = conn
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    stem.truncate(64usize.saturating_sub(4 + what.len()));
    format!("DB_{stem}_{what}")
}

fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Turn a password / URL field into a reference. A typed value gets a generated variable
/// name and is queued for the keychain; with `existing_secret` the field is the name.
fn secret_ref(
    f: &Form,
    conn: &str,
    field: Field,
    value: &str,
    what: &str,
    secrets: &mut Vec<(String, String)>,
) -> Result<Option<String>, FormError> {
    if f.existing_secret {
        let Some(n) = opt(value) else {
            return Ok(None);
        };
        if !valid_secret_name(&n) {
            return Err(FormError::at(
                field,
                "Enter the NAME of a secret variable (like DB_PASSWORD), not the secret \
                 itself. To type the secret, turn off \"Use an existing secret variable\"",
            ));
        }
        return Ok(Some(n));
    }
    // A typed secret is kept exactly as typed (spaces may be part of it).
    if value.is_empty() {
        return Ok(None);
    }
    let var = secret_var_name(conn, what);
    secrets.push((var.clone(), value.to_owned()));
    Ok(Some(var))
}

/// Validate the form and build the on-disk config. Typed secrets become references to
/// generated variable names; their values travel separately in [`Built::secrets`].
pub fn build_config(f: &Form) -> Result<Built, FormError> {
    let name = f.name.trim();
    if name.is_empty() {
        return Err(FormError::at(Field::Name, "Give the connection a name"));
    }
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(FormError::at(
            Field::Name,
            "Use a simple name: no slashes, not starting with a dot",
        ));
    }
    if !KINDS.iter().any(|(k, _, _)| *k == f.kind) {
        return Err(FormError {
            field: None,
            msg: format!("Unknown kind `{}`", f.kind),
        });
    }
    let fields = fields_for(&f.kind, f.use_url && offers_url(&f.kind));
    let has = |x: Field| fields.contains(&x);
    let mut c = ConnectionConfig::new(f.kind.clone());
    let mut secrets = Vec::new();
    if has(Field::Host) {
        c.host = opt(&f.host);
        if c.host.is_none() {
            return Err(FormError::at(Field::Host, "Host is required"));
        }
    }
    if has(Field::Port)
        && let Some(p) = opt(&f.port)
    {
        c.port = Some(match p.parse::<u16>() {
            Ok(n) if n > 0 => PortValue::Num(n),
            _ if p.contains("{{") => PortValue::Text(p),
            _ => {
                return Err(FormError::at(
                    Field::Port,
                    format!("Port `{p}` is not a number from 1 to 65535"),
                ));
            }
        });
    }
    if has(Field::Database) {
        c.database = opt(&f.database);
        if f.kind == "redis"
            && let Some(d) = &c.database
            && !d.contains("{{")
            && d.parse::<u32>().is_err()
        {
            return Err(FormError::at(
                Field::Database,
                "The Redis DB index is a number, like 0",
            ));
        }
    }
    if has(Field::File) {
        c.database = opt(&f.file);
        if c.database.is_none() {
            return Err(FormError::at(
                Field::File,
                "Choose the SQLite file, or create a new one",
            ));
        }
    }
    if has(Field::User)
        && let Some(u) = opt(&f.user)
    {
        // The user name is a credential too: keychain, never the file.
        let var = secret_var_name(name, "USER");
        secrets.push((var.clone(), u));
        c.user_var = Some(var);
    }
    if has(Field::Password) {
        c.password_var = secret_ref(
            f,
            name,
            Field::Password,
            &f.password,
            "PASSWORD",
            &mut secrets,
        )?;
    }
    if has(Field::Url) {
        c.url_var = secret_ref(f, name, Field::Url, &f.url, "URL", &mut secrets)?;
        if c.url_var.is_none() && !f.saved_secrets.contains(&Field::Url) {
            return Err(FormError::at(Field::Url, "Connection URL is required"));
        }
    }
    if has(Field::Region) {
        let Some(r) = opt(&f.region) else {
            return Err(FormError::at(
                Field::Region,
                "Region is required, like us-east-1",
            ));
        };
        c.options.insert("region".into(), r);
    }
    if has(Field::Endpoint)
        && let Some(e) = opt(&f.endpoint)
    {
        if !(e.starts_with("http://") || e.starts_with("https://") || e.contains("{{")) {
            return Err(FormError::at(
                Field::Endpoint,
                "The endpoint is a URL, like http://localhost:8000",
            ));
        }
        c.options.insert("endpoint".into(), e);
    }
    if has(Field::Profile)
        && let Some(p) = opt(&f.profile)
    {
        c.options.insert("profile".into(), p);
    }
    c.environments = f.environments.clone();
    Ok(Built {
        name: name.to_owned(),
        config: c,
        secrets,
    })
}

// ---- per-environment connections -------------------------------------------------------

/// One environment of the collection, as the per-environment table needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvInfo {
    /// Environment name.
    pub name: String,
    /// Red / production-named environment (same rule as the send guard).
    pub production: bool,
    /// Its non-secret variables, `(key, value)`.
    pub vars: Vec<(String, String)>,
}

/// Fields entered once per environment: everything but the name.
pub fn env_fields(kind: &str, use_url: bool) -> Vec<Field> {
    fields_for(kind, use_url)
        .into_iter()
        .filter(|f| *f != Field::Name)
        .collect()
}

/// Lower-case slug for variable names: ASCII letters and digits, `_` otherwise.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        let c = if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '_'
        };
        if !(c == '_' && out.ends_with('_')) {
            out.push(c);
        }
    }
    let t = out.trim_matches('_');
    if t.is_empty() { "db".into() } else { t.into() }
}

fn field_suffix(kind: &str, f: Field) -> &'static str {
    match f {
        Field::Host => "host",
        Field::Port => "port",
        Field::Database if kind == "redis" => "db_index",
        Field::Database => "database",
        Field::File => "file",
        Field::User => "user",
        Field::Region => "region",
        Field::Endpoint => "endpoint",
        Field::Profile => "profile",
        Field::Name | Field::Password | Field::Url => "value",
    }
}

/// The environment variable for `field` of connection `conn`: `<conn>_db_<field>`, with
/// `_2`, `_3`… when another connection already uses that name (`taken`).
pub fn env_var_name(conn: &str, kind: &str, field: Field, taken: &HashSet<String>) -> String {
    let base = format!("{}_db_{}", slug(conn), field_suffix(kind, field));
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

/// `Some(name)` when `s` is exactly one `{{name}}` reference.
pub fn whole_ref(s: &str) -> Option<&str> {
    let inner = s.trim().strip_prefix("{{")?.strip_suffix("}}")?.trim();
    (!inner.is_empty() && !inner.contains(['{', '}'])).then_some(inner)
}

/// Every `{{var}}` the connection's settings use (host, port, database, user, options).
pub fn config_vars(c: &ConnectionConfig) -> Vec<String> {
    let mut texts: Vec<&str> = [&c.host, &c.database, &c.user]
        .into_iter()
        .filter_map(|o| o.as_deref())
        .collect();
    if let Some(PortValue::Text(t)) = &c.port {
        texts.push(t);
    }
    texts.extend(c.options.values().map(String::as_str));
    let mut out = Vec::new();
    for t in texts {
        let mut rest = t;
        while let Some(i) = rest.find("{{") {
            let Some(j) = rest[i + 2..].find("}}") else {
                break;
            };
            let name = rest[i + 2..i + 2 + j].trim();
            // Dynamic helpers (`{{$guid}}`) and filters are not plain variables.
            if !name.is_empty()
                && !name.starts_with('$')
                && !name.contains(['|', ' '])
                && !out.iter().any(|x| x == name)
            {
                out.push(name.to_owned());
            }
            rest = &rest[i + 2 + j + 2..];
        }
    }
    out
}

/// The values typed into one environment's row of the table.
#[derive(Clone, Default)]
pub struct EnvValues {
    /// Environment name.
    pub env: String,
    /// Field values (password / URL included, as typed).
    pub values: HashMap<Field, String>,
}

/// What Save writes for a per-environment connection.
pub struct EnvBuilt {
    /// File stem in `databases/`.
    pub name: String,
    /// Config with `{{variables}}` only (and secret names).
    pub config: ConnectionConfig,
    /// Non-secret values per environment: `(env, [(variable, value)])`.
    pub env_vars: Vec<(String, Vec<(String, String)>)>,
    /// Secrets for the keychain, per environment: `(env, variable, value)`.
    pub secrets: Vec<(String, String, String)>,
}

impl std::fmt::Debug for EnvBuilt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<(&str, &str)> = self
            .secrets
            .iter()
            .map(|(e, n, _)| (e.as_str(), n.as_str()))
            .collect();
        f.debug_struct("EnvBuilt")
            .field("name", &self.name)
            .field("config", &self.config)
            .field("env_vars", &self.env_vars)
            .field("secrets", &names)
            .finish()
    }
}

fn check_name(name: &str) -> Result<(), FormError> {
    if name.is_empty() {
        return Err(FormError::at(Field::Name, "Give the connection a name"));
    }
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(FormError::at(
            Field::Name,
            "Use a simple name: no slashes, not starting with a dot",
        ));
    }
    Ok(())
}

/// Validate one environment's value of a non-secret `field`.
fn check_env_value(kind: &str, env: &str, field: Field, v: &str) -> Result<(), FormError> {
    let bad = |m: &str| Err(FormError::at(field, format!("{env}: {m}")));
    let templ = v.contains("{{");
    match field {
        Field::Host if v.is_empty() => bad("Host is required"),
        Field::File if v.is_empty() => bad("Choose the SQLite file"),
        Field::Region if v.is_empty() => bad("Region is required, like us-east-1"),
        Field::Port if !v.is_empty() && !templ && !matches!(v.parse::<u16>(), Ok(n) if n > 0) => {
            bad(&format!("Port `{v}` is not a number from 1 to 65535"))
        }
        Field::Database
            if kind == "redis" && !v.is_empty() && !templ && v.parse::<u32>().is_err() =>
        {
            bad("The Redis DB index is a number, like 0")
        }
        Field::Endpoint
            if !v.is_empty()
                && !templ
                && !(v.starts_with("http://") || v.starts_with("https://")) =>
        {
            bad("The endpoint is a URL, like http://localhost:8000")
        }
        _ => Ok(()),
    }
}

/// Build a connection whose settings differ per environment. Each field becomes a
/// `{{<conn>_db_<field>}}` variable (or the variable the shared value already names); each
/// environment gets its own values, and typed passwords / URLs go to that environment's
/// keychain entry. `taken` holds variables other connections use, to avoid collisions.
pub fn build_env_config(
    f: &Form,
    rows: &[EnvValues],
    taken: &HashSet<String>,
    root: &std::path::Path,
) -> Result<EnvBuilt, FormError> {
    let name = f.name.trim();
    check_name(name)?;
    if !KINDS.iter().any(|(k, _, _)| *k == f.kind) {
        return Err(FormError {
            field: None,
            msg: format!("Unknown kind `{}`", f.kind),
        });
    }
    if rows.is_empty() {
        return Err(FormError {
            field: None,
            msg: "Add an environment first".into(),
        });
    }
    let use_url = f.use_url && offers_url(&f.kind);
    let mut c = ConnectionConfig::new(f.kind.clone());
    let mut taken = taken.clone();
    let mut env_vars: Vec<(String, Vec<(String, String)>)> =
        rows.iter().map(|r| (r.env.clone(), Vec::new())).collect();
    let mut secrets = Vec::new();
    let shared = |field: Field| -> &str {
        match field {
            Field::Host => &f.host,
            Field::Port => &f.port,
            Field::Database => &f.database,
            Field::File => &f.file,
            Field::User => &f.user,
            Field::Region => &f.region,
            Field::Endpoint => &f.endpoint,
            Field::Profile => &f.profile,
            Field::Name | Field::Password | Field::Url => "",
        }
    };
    for field in env_fields(&f.kind, use_url) {
        if matches!(field, Field::Password | Field::Url | Field::User) {
            let what = match field {
                Field::Password => "PASSWORD",
                Field::User => "USER",
                _ => "URL",
            };
            let var = secret_var_name(name, what);
            let mut any = false;
            for r in rows {
                let v = r.values.get(&field).map(String::as_str).unwrap_or("");
                // A user name is trimmed; passwords and URLs are kept exactly as typed.
                let v = if field == Field::User { v.trim() } else { v };
                if v.is_empty() {
                    if field == Field::Url && !f.saved_secrets.contains(&Field::Url) {
                        return Err(FormError::at(
                            field,
                            format!("{}: Connection URL is required", r.env),
                        ));
                    }
                    continue;
                }
                any = true;
                secrets.push((r.env.clone(), var.clone(), v.to_owned()));
            }
            if any {
                match field {
                    Field::Password => c.password_var = Some(var),
                    Field::User => c.user_var = Some(var),
                    _ => c.url_var = Some(var),
                }
            }
            continue;
        }
        let values: Vec<String> = rows
            .iter()
            .map(|r| {
                let v = r.values.get(&field).map(|s| s.trim()).unwrap_or("");
                if field == Field::File {
                    sqlite_path(root, v)
                } else {
                    v.to_owned()
                }
            })
            .collect();
        for (r, v) in rows.iter().zip(&values) {
            check_env_value(&f.kind, &r.env, field, v)?;
        }
        if values.iter().all(String::is_empty) {
            continue;
        }
        let var = match whole_ref(shared(field)) {
            Some(existing) => existing.to_owned(),
            None => env_var_name(name, &f.kind, field, &taken),
        };
        taken.insert(var.clone());
        let reference = format!("{{{{{var}}}}}");
        match field {
            Field::Host => c.host = Some(reference),
            Field::Port => c.port = Some(PortValue::Text(reference)),
            Field::Database | Field::File => c.database = Some(reference),
            Field::User => {}
            Field::Region => {
                c.options.insert("region".into(), reference);
            }
            Field::Endpoint => {
                c.options.insert("endpoint".into(), reference);
            }
            Field::Profile => {
                c.options.insert("profile".into(), reference);
            }
            Field::Name | Field::Password | Field::Url => {}
        }
        for ((_, list), v) in env_vars.iter_mut().zip(values) {
            list.push((var.clone(), v));
        }
    }
    c.environments = f.environments.clone();
    Ok(EnvBuilt {
        name: name.to_owned(),
        config: c,
        env_vars,
        secrets,
    })
}

/// Why a connection cannot resolve in `env`: the first `{{variable}}` with no value.
/// The connection exists, but not in the active environment.
pub fn other_env_message(name: &str, env: &str, envs: &[String]) -> String {
    format!(
        "Connection '{name}' is not available in environment '{env}' (exists in {})",
        envs.join(", ")
    )
}

/// "N more in other environments" under a filtered connection list.
pub fn hidden_hint(n: usize, env: Option<&str>) -> String {
    let what = if n == 1 { "connection" } else { "connections" };
    match env {
        Some(e) => format!("{n} more {what} in other environments (not offered in {e})"),
        None => format!("{n} more {what} in other environments"),
    }
}

/// Title of the sign-in prompt.
pub fn sign_in_title(conn: &str, env: Option<&str>) -> String {
    match env {
        Some(e) => format!("Sign in to {conn} ({e})"),
        None => format!("Sign in to {conn}"),
    }
}

/// A kind a database item can use (every connection in `databases/` today).
pub fn is_db_kind(kind: &str) -> bool {
    KINDS.iter().any(|(k, _, _)| *k == kind)
}

/// An item names a connection that has no `databases/<name>.toml` in its collection.
pub fn missing_conn_message(name: &str) -> String {
    format!("Connection '{name}' is not in this collection")
}

pub fn missing_var_message(var: &str, env: Option<&str>) -> String {
    match env {
        Some(e) => format!(
            "{{{{{var}}}}} has no value in environment {e}. Set it in the environment editor, \
             or pick another environment"
        ),
        None => format!(
            "{{{{{var}}}}} has no value: no environment is selected. Pick the environment this \
             connection is set up for"
        ),
    }
}

/// The SQLite path to store: a relative path is taken from the collection root (the app's
/// working directory is arbitrary). `{{vars}}` and `:memory:` stay as typed.
pub fn sqlite_path(root: &std::path::Path, raw: &str) -> String {
    let t = raw.trim();
    let p = std::path::Path::new(t);
    if t.is_empty() || t == ":memory:" || t.contains("{{") || p.is_absolute() {
        return t.to_owned();
    }
    root.join(p).to_string_lossy().into_owned()
}

/// A first query for a new connection of `kind`, so Run works right away. Document and
/// key-value kinds preview the first collection / table of `schema` when one is known.
pub fn starter_query(kind: &str, schema: Option<&SchemaInfo>) -> String {
    let first = schema.and_then(|s| {
        s.schemas
            .iter()
            .find_map(|sc| sc.tables.first().map(|t| (sc.name.clone(), t.name.clone())))
    });
    match kind {
        "sqlite" => {
            "SELECT name, type FROM sqlite_master\nWHERE type IN ('table', 'view')\nORDER BY name;"
                .into()
        }
        "postgres" => "SELECT table_schema, table_name FROM information_schema.tables\n\
                       WHERE table_schema NOT IN ('pg_catalog', 'information_schema')\n\
                       ORDER BY 1, 2;"
            .into(),
        "mysql" => "SELECT table_schema, table_name FROM information_schema.tables\n\
                    WHERE table_schema = DATABASE()\nORDER BY 2;"
            .into(),
        "mssql" => {
            "SELECT TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES\nORDER BY 1, 2;".into()
        }
        "redis" => format!(
            "SELECT {}",
            serde_json::json!({"op": "scan", "args": {"match": "*", "count": 100}})
        ),
        _ => match first {
            Some((s, t)) => preview_sql(kind, &s, &t),
            None => String::new(),
        },
    }
}

/// Explain a connection error in plain words, keeping the driver's text as detail.
pub fn friendly_error(kind: &str, raw: &str) -> String {
    let l = raw.to_lowercase();
    let why = if l.contains("secret `") && l.contains("not found") {
        return format!(
            "{raw}. Edit databases/<name>.toml or add the secret in the environment editor"
        );
    } else if kind == "sqlite"
        && (l.contains("unable to open database file") || l.contains("code: 14"))
    {
        "The SQLite file is missing or cannot be opened: check the path"
    } else if l.contains("connection refused")
        || l.contains("os error 61")
        || l.contains("os error 111")
        || l.contains("os error 10061")
    {
        "Cannot reach the server: nothing answers on that host and port. Is the database running?"
    } else if l.contains("failed to lookup address")
        || l.contains("nodename nor servname")
        || l.contains("name or service not known")
        || l.contains("no such host")
    {
        "Unknown host: check the host name"
    } else if l.contains("timed out") || l.contains("timeout") {
        "The server did not answer in time: check the host, port and firewall"
    } else if l.contains("password authentication failed")
        || l.contains("access denied")
        || l.contains("login failed")
        || l.contains("authentication failed")
        || l.contains("auth failed")
        || l.contains("wrongpass")
        || l.contains("noauth")
    {
        "The server rejected the user name or password"
    } else if l.contains("does not exist") || l.contains("unknown database") {
        "The server answered, but that database does not exist"
    } else {
        return raw.to_owned();
    };
    format!("{why} ({raw})")
}

#[cfg(test)]
mod tests;
