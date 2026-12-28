//! Find a value across tables: a bounded, read-only, schema-driven search.
//!
//! The search reads the schema, picks the columns whose type can hold the needle, and probes
//! each one with a parameterised `SELECT COUNT(*) FROM (SELECT 1 ... LIMIT n)`. The needle is
//! always a bound parameter (never spliced into SQL); schema and column names are quoted.
//!
//! **Cost.** A probe on an unindexed column scans the table, and one probe runs per column,
//! so the search is capped by column count, by a total time budget and by a per-probe limit
//! on counted matches. Hits report table, column and a capped match count, never row data.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::classify::Dialect;
use crate::core::{
    ColumnInfo, DbError, DbResult, DbValue, QueryOptions, SchemaInfo, TableInfo, TableKind,
};
use crate::session::Database;

/// Longest needle accepted, in characters.
pub const MAX_NEEDLE_CHARS: usize = 256;

/// How the needle is compared with a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    /// The cell, as text, equals the needle (can use an index on text columns).
    #[default]
    Exact,
    /// The cell, as text, contains the needle (always a scan).
    Contains,
}

/// Limits and filters for [`find_value`].
#[derive(Debug, Clone)]
pub struct FindOptions {
    /// Exact or substring match.
    pub mode: MatchMode,
    /// Probe at most this many columns; the report is marked truncated beyond it.
    pub max_columns: usize,
    /// Count at most this many matching rows per column.
    pub max_matches_per_column: u32,
    /// Stop after this long in total.
    pub total_timeout: Duration,
    /// Per-probe limits; `None` uses the connection's defaults.
    pub query: Option<QueryOptions>,
    /// Search views too.
    pub include_views: bool,
    /// Only search this schema (`main` for SQLite, the database for MySQL).
    pub schema: Option<String>,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            mode: MatchMode::Exact,
            max_columns: 200,
            max_matches_per_column: 5,
            total_timeout: Duration::from_secs(60),
            query: None,
            include_views: false,
            schema: None,
        }
    }
}

/// A column that holds the needle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindHit {
    /// Schema name.
    pub schema: String,
    /// Table or view name.
    pub table: String,
    /// Column name.
    pub column: String,
    /// Matching rows counted (at most the per-column cap).
    pub matches: u64,
    /// More rows than `matches` may exist (the cap was reached).
    pub capped: bool,
}

/// Outcome of a search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FindReport {
    /// Columns that hold the needle.
    pub hits: Vec<FindHit>,
    /// Columns probed.
    pub columns_searched: usize,
    /// Columns skipped because their type cannot hold the needle (binary, JSON, dates, ...).
    pub columns_skipped: usize,
    /// Probes the server rejected or that timed out (their errors are not reported).
    pub columns_failed: usize,
    /// The column cap or the time budget stopped the search early.
    pub truncated: bool,
}

/// One planned probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Schema name.
    pub schema: String,
    /// Table name.
    pub table: String,
    /// Column name.
    pub column: String,
    /// Parameterised SQL (one parameter, the needle or its `LIKE` pattern).
    pub sql: String,
    /// The bound parameter.
    pub param: String,
}

/// Quote an identifier for `dialect` (the quote character is doubled inside).
pub fn quote_ident(dialect: Dialect, name: &str) -> String {
    match dialect {
        Dialect::MySql => format!("\u{60}{}\u{60}", name.replace('\u{60}', "\u{60}\u{60}")),
        Dialect::MsSql => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

fn placeholder(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "$1",
        Dialect::MsSql => "@P1",
        _ => "?",
    }
}

/// Character types the server compares with a string as they are.
const PLAIN_TEXT_TOKENS: &[&str] = &[
    "char",
    "varchar",
    "nvarchar",
    "nchar",
    "text",
    "tinytext",
    "mediumtext",
    "longtext",
    "clob",
    "character",
    "citext",
];

/// The column as text. Character columns stay bare, so an index on them can serve the probe.
fn text_of(dialect: Dialect, col: &ColumnInfo) -> String {
    let c = quote_ident(dialect, &col.name);
    let lower = col.data_type.to_ascii_lowercase();
    let base = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .find(|t| !t.is_empty())
        .unwrap_or("");
    let legacy = dialect == Dialect::MsSql && base == "text";
    if PLAIN_TEXT_TOKENS.contains(&base) && !lower.contains('[') && !legacy {
        return c;
    }
    match dialect {
        Dialect::MySql => format!("CAST({c} AS CHAR)"),
        Dialect::MsSql => format!("CAST({c} AS NVARCHAR(MAX))"),
        _ => format!("CAST({c} AS TEXT)"),
    }
}

/// Escape `%`, `_` and `[` (and the escape character `!`) for a `LIKE ... ESCAPE '!'` pattern.
pub fn like_pattern(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for c in needle.chars() {
        if matches!(c, '!' | '%' | '_' | '[') {
            out.push('!');
        }
        out.push(c);
    }
    out.push('%');
    out
}

const TEXT_TOKENS: &[&str] = &[
    "char",
    "varchar",
    "nvarchar",
    "nchar",
    "text",
    "tinytext",
    "mediumtext",
    "longtext",
    "ntext",
    "string",
    "citext",
    "clob",
    "character",
    "bpchar",
    "uuid",
    "uniqueidentifier",
    "enum",
    "name",
];

const NUMBER_TOKENS: &[&str] = &[
    "int",
    "integer",
    "bigint",
    "smallint",
    "tinyint",
    "mediumint",
    "int2",
    "int4",
    "int8",
    "serial",
    "bigserial",
    "smallserial",
    "numeric",
    "decimal",
    "float",
    "float4",
    "float8",
    "double",
    "real",
    "money",
    "number",
];

/// Whether a column of declared type `data_type` can hold `needle`: text-like columns always,
/// numeric ones only for a numeric needle, an untyped column (SQLite) always.
pub fn column_can_hold(data_type: &str, needle: &str) -> bool {
    let lower = data_type.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| TEXT_TOKENS.contains(t)) {
        return true;
    }
    tokens.iter().any(|t| NUMBER_TOKENS.contains(t))
        && !needle.is_empty()
        && needle.trim().parse::<f64>().is_ok()
}

fn probe_sql(
    dialect: Dialect,
    schema: &str,
    table: &str,
    col: &ColumnInfo,
    mode: MatchMode,
    cap: u32,
) -> String {
    let from = if schema.is_empty() {
        quote_ident(dialect, table)
    } else {
        format!(
            "{}.{}",
            quote_ident(dialect, schema),
            quote_ident(dialect, table)
        )
    };
    let cast = text_of(dialect, col);
    let ph = placeholder(dialect);
    let cond = match mode {
        MatchMode::Exact => format!("{cast} = {ph}"),
        MatchMode::Contains => format!("{cast} LIKE {ph} ESCAPE '!'"),
    };
    match dialect {
        Dialect::MsSql => {
            format!("SELECT COUNT(*) FROM (SELECT TOP {cap} 1 AS x FROM {from} WHERE {cond}) AS q")
        }
        _ => format!(
            "SELECT COUNT(*) FROM (SELECT 1 AS x FROM {from} WHERE {cond} LIMIT {cap}) AS q"
        ),
    }
}

fn wanted(t: &TableInfo, opts: &FindOptions) -> bool {
    opts.include_views || t.kind == TableKind::Table
}

/// Plan the probes for `needle` over `schema`: (probes, columns skipped by type, truncated by cap).
pub fn plan_probes(
    dialect: Dialect,
    schema: &SchemaInfo,
    needle: &str,
    opts: &FindOptions,
) -> DbResult<(Vec<Probe>, usize, bool)> {
    if needle.is_empty() {
        return Err(DbError::Config("the value to find is empty".into()));
    }
    if needle.chars().count() > MAX_NEEDLE_CHARS {
        return Err(DbError::Config(format!(
            "the value to find is longer than {MAX_NEEDLE_CHARS} characters"
        )));
    }
    if matches!(dialect, Dialect::Generic) {
        return Err(DbError::Unsupported(
            "find is not supported for this kind of connection".into(),
        ));
    }
    let param = match opts.mode {
        MatchMode::Exact => needle.to_owned(),
        MatchMode::Contains => like_pattern(needle),
    };
    let mut probes = Vec::new();
    let mut skipped = 0;
    let mut truncated = false;
    'outer: for s in &schema.schemas {
        if opts.schema.as_deref().is_some_and(|only| only != s.name) {
            continue;
        }
        for t in s.tables.iter().filter(|t| wanted(t, opts)) {
            for c in &t.columns {
                if !column_can_hold(&c.data_type, needle) {
                    skipped += 1;
                    continue;
                }
                if probes.len() >= opts.max_columns {
                    truncated = true;
                    break 'outer;
                }
                probes.push(probe_for(dialect, &s.name, t, c, &param, opts));
            }
        }
    }
    Ok((probes, skipped, truncated))
}

fn probe_for(
    dialect: Dialect,
    schema: &str,
    t: &TableInfo,
    c: &ColumnInfo,
    param: &str,
    opts: &FindOptions,
) -> Probe {
    // SQLite and MySQL name the database, not a schema, as the qualifier; SQLite's `main` is fine.
    Probe {
        schema: schema.to_owned(),
        table: t.name.clone(),
        column: c.name.clone(),
        sql: probe_sql(
            dialect,
            schema,
            &t.name,
            c,
            opts.mode,
            opts.max_matches_per_column.max(1),
        ),
        param: param.to_owned(),
    }
}

/// Search every plausible column of every table of `db` for `needle`.
///
/// Read-only (only `SELECT COUNT(*)` probes) but potentially slow: see the module docs.
pub async fn find_value(db: &Database, needle: &str, opts: &FindOptions) -> DbResult<FindReport> {
    let started = Instant::now();
    let schema = db.schema().await?;
    let (probes, skipped, cap_hit) = plan_probes(db.dialect(), &schema, needle, opts)?;
    let mut report = FindReport {
        columns_skipped: skipped,
        truncated: cap_hit,
        ..FindReport::default()
    };
    let cap = u64::from(opts.max_matches_per_column.max(1));
    let mut q = opts.query.unwrap_or_else(|| db.defaults());
    q.max_rows = 1;
    for p in probes {
        let left = opts.total_timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            report.truncated = true;
            break;
        }
        // The last probe may not run past the total budget.
        let limits = QueryOptions {
            timeout: q.timeout.min(left),
            ..q
        };
        report.columns_searched += 1;
        match db
            .query(&p.sql, &[DbValue::Text(p.param)], Some(limits))
            .await
        {
            Ok(r) => {
                let n = r
                    .rows
                    .first()
                    .and_then(|row| row.first())
                    .and_then(DbValue::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
                    .unwrap_or(0);
                if n > 0 {
                    report.hits.push(FindHit {
                        schema: p.schema,
                        table: p.table,
                        column: p.column,
                        matches: n.min(cap),
                        capped: n >= cap,
                    });
                }
            }
            // Cut off by the total budget, not by the column's own limit.
            Err(DbError::Timeout(_)) if left < q.timeout => {
                report.truncated = true;
                break;
            }
            Err(_) => report.columns_failed += 1,
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionSpec;
    use crate::core::{BoxFuture, DbConnection, IndexInfo, RowStream, SchemaNode};
    use crate::registry::Registry;
    use crate::session::WritePolicy;

    fn col(name: &str, ty: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: ty.into(),
            nullable: true,
            primary_key: false,
            default: None,
        }
    }

    fn schema() -> SchemaInfo {
        SchemaInfo {
            databases: vec![],
            schemas: vec![SchemaNode {
                name: "public".into(),
                tables: vec![
                    TableInfo {
                        name: "users".into(),
                        kind: TableKind::Table,
                        columns: vec![
                            col("id", "integer"),
                            col("email", "character varying"),
                            col("avatar", "bytea"),
                            col("born", "timestamp without time zone"),
                            col("shape", "point"),
                        ],
                        indexes: Vec::<IndexInfo>::new(),
                    },
                    TableInfo {
                        name: "v_users".into(),
                        kind: TableKind::View,
                        columns: vec![col("email", "text")],
                        indexes: vec![],
                    },
                ],
            }],
        }
    }

    #[test]
    fn picks_columns_by_type_and_needle() {
        let o = FindOptions::default();
        let (p, skipped, _) = plan_probes(Dialect::Postgres, &schema(), "a@x.io", &o).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].column, "email");
        assert_eq!(skipped, 4);
        let (p, _, _) = plan_probes(Dialect::Postgres, &schema(), "42", &o).unwrap();
        let cols: Vec<_> = p.iter().map(|p| p.column.as_str()).collect();
        assert_eq!(cols, ["id", "email"]);
    }

    #[test]
    fn views_schema_filter_and_column_cap() {
        let o = FindOptions {
            include_views: true,
            ..FindOptions::default()
        };
        let (p, _, _) = plan_probes(Dialect::Postgres, &schema(), "x", &o).unwrap();
        assert_eq!(p.len(), 2);
        let o = FindOptions {
            include_views: true,
            max_columns: 1,
            ..FindOptions::default()
        };
        let (p, _, truncated) = plan_probes(Dialect::Postgres, &schema(), "x", &o).unwrap();
        assert_eq!((p.len(), truncated), (1, true));
        let o = FindOptions {
            schema: Some("other".into()),
            ..FindOptions::default()
        };
        let (p, _, _) = plan_probes(Dialect::Postgres, &schema(), "x", &o).unwrap();
        assert!(p.is_empty());
    }

    #[test]
    fn sql_is_parameterised_and_quoted_per_dialect() {
        let o = FindOptions::default();
        let sql = |d| probe_sql(d, "s", "t\"x", &col("c", "int"), MatchMode::Exact, 5);
        assert_eq!(
            sql(Dialect::Postgres),
            "SELECT COUNT(*) FROM (SELECT 1 AS x FROM \"s\".\"t\"\"x\" WHERE CAST(\"c\" AS TEXT) = $1 LIMIT 5) AS q"
        );
        assert!(sql(Dialect::MySql).contains("\u{60}s\u{60}.\u{60}t\"x\u{60}"));
        assert!(sql(Dialect::MySql).contains("CAST(\u{60}c\u{60} AS CHAR) = ?"));
        assert!(sql(Dialect::MsSql).contains("SELECT TOP 5 1 AS x FROM [s].[t\"x]"));
        assert!(sql(Dialect::MsSql).contains("= @P1"));
        let like = probe_sql(
            Dialect::Sqlite,
            "main",
            "t",
            &col("c", "int"),
            MatchMode::Contains,
            3,
        );
        assert!(like.contains("LIKE ? ESCAPE '!'") && like.ends_with("LIMIT 3) AS q"));
        // The needle never reaches the SQL text.
        let (p, _, _) =
            plan_probes(Dialect::Postgres, &schema(), "'; DROP TABLE users; --", &o).unwrap();
        assert!(p.iter().all(|p| !p.sql.contains("DROP")));
        assert_eq!(quote_ident(Dialect::MsSql, "a]b"), "[a]]b]");
    }

    #[test]
    fn character_columns_are_compared_without_a_cast() {
        let sql = |d, ty: &str| probe_sql(d, "s", "t", &col("c", ty), MatchMode::Exact, 5);
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::MsSql] {
            assert!(!sql(d, "varchar(20)").contains("CAST"), "{d:?}");
            assert!(sql(d, "int").contains("CAST"), "{d:?}");
        }
        // Types that cannot be compared with a string as they are.
        assert!(sql(Dialect::Postgres, "uuid").contains("CAST"));
        assert!(sql(Dialect::Postgres, "text[]").contains("CAST"));
        // SQL Server's legacy text types have no `=`, and a shorter cast would cut the value.
        for ty in ["ntext", "text", "xml", ""] {
            assert!(sql(Dialect::MsSql, ty).contains("NVARCHAR(MAX)"), "{ty}");
        }
    }

    #[test]
    fn like_escaping_and_needle_validation() {
        assert_eq!(like_pattern("50%_off!"), "%50!%!_off!!%");
        let o = FindOptions::default();
        assert!(plan_probes(Dialect::Postgres, &schema(), "", &o).is_err());
        let long = "x".repeat(MAX_NEEDLE_CHARS + 1);
        assert!(plan_probes(Dialect::Postgres, &schema(), &long, &o).is_err());
        assert!(plan_probes(Dialect::Generic, &schema(), "x", &o).is_err());
    }

    #[test]
    fn type_filter_uses_whole_words() {
        assert!(column_can_hold("VARCHAR(255)", "a"));
        assert!(column_can_hold("int(11)", "12"));
        assert!(!column_can_hold("int(11)", "abc"));
        assert!(!column_can_hold("point", "12"));
        assert!(!column_can_hold("interval", "12"));
        assert!(column_can_hold("", "abc"));
        assert!(!column_can_hold("jsonb", "abc"));
    }

    /// One text column, and a server that never answers a probe.
    struct Hangs;

    impl DbConnection for Hangs {
        fn query<'a>(
            &'a self,
            _sql: &'a str,
            _params: &'a [DbValue],
            _opts: &'a QueryOptions,
        ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
            Box::pin(std::future::pending())
        }
        fn execute<'a>(&'a self, _: &'a str, _: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
            Box::pin(async { Ok(0) })
        }
        fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
            Box::pin(async { Ok(schema()) })
        }
        fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn the_last_probe_stops_at_the_total_budget() {
        let spec = ConnectionSpec::new("postgres");
        let db = Database::new(std::sync::Arc::new(Hangs), &spec, WritePolicy::default());
        let o = FindOptions {
            total_timeout: Duration::from_millis(100),
            ..FindOptions::default()
        };
        let started = Instant::now();
        let r = find_value(&db, "x", &o).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(r.truncated);
        assert_eq!(r.columns_failed, 0);
    }

    async fn sqlite_db(dir: &std::path::Path) -> Database {
        let mut spec = ConnectionSpec::new("sqlite");
        spec.database = Some(dir.join("t.db").to_string_lossy().into_owned());
        spec.allow_writes = true;
        let db = Database::open(&Registry::with_builtin(), &spec, WritePolicy::default())
            .await
            .unwrap();
        for sql in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, age INTEGER)",
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)",
            "INSERT INTO users VALUES (1, 'a@x.io', 30), (2, 'b@x.io', 41), (3, 'a@x.io', 7)",
            "INSERT INTO notes VALUES (1, 'mail a@x.io today'), (2, '100% sure')",
        ] {
            db.execute(sql, &[]).await.unwrap();
        }
        db
    }

    #[tokio::test]
    async fn finds_values_on_sqlite_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let db = sqlite_db(dir.path()).await;
        let r = find_value(&db, "a@x.io", &FindOptions::default())
            .await
            .unwrap();
        assert_eq!(r.hits.len(), 1);
        assert_eq!(
            (r.hits[0].table.as_str(), r.hits[0].column.as_str()),
            ("users", "email")
        );
        assert_eq!(r.hits[0].matches, 2);
        assert!(!r.hits[0].capped);
        assert_eq!(r.columns_failed, 0);

        let o = FindOptions {
            mode: MatchMode::Contains,
            max_matches_per_column: 1,
            ..FindOptions::default()
        };
        let r = find_value(&db, "a@x.io", &o).await.unwrap();
        let tables: Vec<_> = r.hits.iter().map(|h| h.table.as_str()).collect();
        assert_eq!(tables, ["notes", "users"]);
        assert!(r.hits.iter().all(|h| h.capped && h.matches == 1));

        // LIKE wildcards in the needle are literal.
        let r = find_value(&db, "100%", &o).await.unwrap();
        assert_eq!(r.hits.len(), 1);
        let r = find_value(&db, "%", &o).await.unwrap();
        assert_eq!(r.hits.len(), 1);

        let o = FindOptions {
            max_columns: 1,
            ..FindOptions::default()
        };
        assert!(find_value(&db, "zzz", &o).await.unwrap().truncated);
        let n = db
            .query("SELECT COUNT(*) FROM users", &[], None)
            .await
            .unwrap();
        assert_eq!(n.rows[0][0], DbValue::Int(3));
    }
}
