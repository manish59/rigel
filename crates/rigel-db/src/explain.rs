//! Query plans (`EXPLAIN`) for Postgres, MySQL, SQLite and SQL Server.
//!
//! Only a single read-only `SELECT` (or `WITH ... SELECT`, or `VALUES`) is accepted: the
//! statement goes through the conservative classifier first and is refused otherwise, whatever
//! the connection's write policy says. Plans are *estimated*: `ANALYZE` is never used, because
//! it executes the statement.
//!
//! SQL Server has no `EXPLAIN`; the plan comes from `SET SHOWPLAN_XML ON`, which the server
//! applies per session. The statement is therefore sent between a setup and a teardown on the
//! same connection, and the teardown always runs.

use serde::Serialize;

use crate::classify::{Dialect, SqlClass, classify};
use crate::core::{DbError, DbResult, DbValue};
use crate::session::Database;

/// How the plan text is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanFormat {
    /// JSON document (Postgres, MySQL).
    Json,
    /// XML showplan (SQL Server).
    Xml,
    /// Indented text lines (SQLite).
    Text,
}

/// An estimated query plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryPlan {
    /// Format of [`QueryPlan::text`].
    pub format: PlanFormat,
    /// The plan.
    pub text: String,
    /// The plan reads a whole table (sequential or table scan) somewhere.
    pub full_scan: bool,
}

/// The statements that produce a plan on one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainSteps {
    /// Run (and ignore) first.
    pub setup: Vec<&'static str>,
    /// The statement whose rows are the plan.
    pub statement: String,
    /// Run last, even when the statement failed.
    pub teardown: Vec<&'static str>,
    /// Format of the rows.
    pub format: PlanFormat,
}

/// The first word of `sql`, upper-cased, after whitespace and comments.
fn first_word(sql: &str) -> String {
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            break;
        }
    }
    s.chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Validate `sql` and build the statements that explain it for `dialect`.
///
/// Refuses anything the classifier reads as a write, anything that is not a `SELECT`, `WITH`
/// or `VALUES` statement, and the generic dialect (no known `EXPLAIN` form).
pub fn explain_steps(dialect: Dialect, sql: &str) -> DbResult<ExplainSteps> {
    let body = sql.trim().trim_end_matches(';').trim();
    if body.is_empty() {
        return Err(DbError::Config("there is no statement to explain".into()));
    }
    if let SqlClass::Write(reason) = classify(body, dialect) {
        return Err(DbError::Unsupported(format!(
            "EXPLAIN only accepts a read-only SELECT ({reason})"
        )));
    }
    if !matches!(first_word(body).as_str(), "SELECT" | "WITH" | "VALUES") {
        return Err(DbError::Unsupported(
            "EXPLAIN only accepts a SELECT, WITH or VALUES statement".into(),
        ));
    }
    let (setup, statement, teardown, format) = match dialect {
        Dialect::Postgres => (
            vec![],
            format!("EXPLAIN (FORMAT JSON) {body}"),
            vec![],
            PlanFormat::Json,
        ),
        Dialect::MySql => (
            vec![],
            format!("EXPLAIN FORMAT=JSON {body}"),
            vec![],
            PlanFormat::Json,
        ),
        Dialect::Sqlite => (
            vec![],
            format!("EXPLAIN QUERY PLAN {body}"),
            vec![],
            PlanFormat::Text,
        ),
        Dialect::MsSql => (
            vec!["SET SHOWPLAN_XML ON"],
            body.to_owned(),
            vec!["SET SHOWPLAN_XML OFF"],
            PlanFormat::Xml,
        ),
        Dialect::Generic => {
            return Err(DbError::Unsupported(
                "EXPLAIN is not supported for this kind of connection".into(),
            ));
        }
    };
    Ok(ExplainSteps {
        setup,
        statement,
        teardown,
        format,
    })
}

/// Render SQLite `EXPLAIN QUERY PLAN` rows (`id, parent, notused, detail`) as an indented tree.
pub fn format_sqlite_plan(rows: &[Vec<DbValue>]) -> String {
    let mut depth: Vec<(i64, usize)> = Vec::new(); // (id, depth)
    let mut out = String::new();
    for row in rows {
        let (Some(id), Some(parent)) = (
            row.first().and_then(DbValue::as_i64),
            row.get(1).and_then(DbValue::as_i64),
        ) else {
            continue;
        };
        let d = depth
            .iter()
            .find(|(i, _)| *i == parent)
            .map_or(0, |(_, d)| d + 1);
        depth.push((id, d));
        let detail = row.last().map(DbValue::display).unwrap_or_default();
        out.push_str(&"  ".repeat(d));
        out.push_str(&detail);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// Text of a plan result: the cells of each row, rows on separate lines.
fn plan_text(format: PlanFormat, dialect: Dialect, rows: &[Vec<DbValue>]) -> String {
    if dialect == Dialect::Sqlite {
        return format_sqlite_plan(rows);
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(DbValue::display)
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    let joined = lines.join("\n");
    if format == PlanFormat::Json {
        // Pretty-print a single JSON document; keep the raw text if it is not one.
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&joined)
            && let Ok(p) = serde_json::to_string_pretty(&v)
        {
            return p;
        }
    }
    joined
}

/// True when the plan text shows a whole-table read.
pub fn plan_has_full_scan(format: PlanFormat, text: &str) -> bool {
    match format {
        PlanFormat::Json => {
            text.contains("\"Seq Scan\"") || text.contains("\"access_type\": \"ALL\"")
        }
        PlanFormat::Xml => text.contains("PhysicalOp=\"Table Scan\""),
        PlanFormat::Text => text
            .lines()
            .any(|l| l.trim_start().starts_with("SCAN ") && !l.contains(" USING ")),
    }
}

/// Estimate the plan of a read-only `SELECT` on `db`.
///
/// Nothing is executed beyond the plan request. Errors never repeat the statement text.
pub async fn explain(db: &Database, sql: &str) -> DbResult<QueryPlan> {
    let dialect = db.dialect();
    let steps = explain_steps(dialect, sql)?;
    let conn = db.raw();
    for s in &steps.setup {
        conn.execute(s, &[]).await?;
    }
    let result = db.query(&steps.statement, &[], None).await;
    let mut teardown_err = None;
    for s in &steps.teardown {
        if let Err(e) = conn.execute(s, &[]).await {
            teardown_err = Some(e);
        }
    }
    let result = result?;
    if let Some(e) = teardown_err {
        return Err(e);
    }
    let text = plan_text(steps.format, dialect, &result.rows);
    let full_scan = plan_has_full_scan(steps.format, &text);
    Ok(QueryPlan {
        format: steps.format,
        text,
        full_scan,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionSpec;
    use crate::registry::Registry;
    use crate::session::WritePolicy;

    #[test]
    fn builds_the_statement_per_dialect() {
        let s = explain_steps(Dialect::Postgres, "select 1;").unwrap();
        assert_eq!(s.statement, "EXPLAIN (FORMAT JSON) select 1");
        let s = explain_steps(Dialect::MySql, "SELECT 1").unwrap();
        assert_eq!(s.statement, "EXPLAIN FORMAT=JSON SELECT 1");
        let s = explain_steps(Dialect::Sqlite, "-- c\nSELECT 1").unwrap();
        assert_eq!(s.statement, "EXPLAIN QUERY PLAN -- c\nSELECT 1");
        let s = explain_steps(Dialect::MsSql, "WITH x AS (SELECT 1 a) SELECT a FROM x").unwrap();
        assert_eq!(s.setup, ["SET SHOWPLAN_XML ON"]);
        assert_eq!(s.teardown, ["SET SHOWPLAN_XML OFF"]);
        assert_eq!(s.format, PlanFormat::Xml);
    }

    #[test]
    fn refuses_writes_and_non_selects() {
        for sql in [
            "DELETE FROM t",
            "INSERT INTO t VALUES (1)",
            "SELECT 1; DROP TABLE t",
            "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
            "SELECT * INTO copy FROM t",
            "SHOW TABLES",
            "EXPLAIN SELECT 1",
            "",
            "   ;",
        ] {
            for d in [
                Dialect::Postgres,
                Dialect::MySql,
                Dialect::Sqlite,
                Dialect::MsSql,
            ] {
                assert!(explain_steps(d, sql).is_err(), "{d:?}: {sql}");
            }
        }
        assert!(explain_steps(Dialect::Generic, "SELECT 1").is_err());
    }

    #[test]
    fn sqlite_plan_is_indented_by_parent() {
        let row = |id: i64, parent: i64, d: &str| {
            vec![
                DbValue::Int(id),
                DbValue::Int(parent),
                DbValue::Int(0),
                DbValue::Text(d.into()),
            ]
        };
        let text = format_sqlite_plan(&[
            row(2, 0, "SCAN t"),
            row(5, 2, "SEARCH u USING INDEX i (a=?)"),
        ]);
        assert_eq!(text, "SCAN t\n  SEARCH u USING INDEX i (a=?)");
    }

    #[test]
    fn spots_full_scans() {
        assert!(plan_has_full_scan(
            PlanFormat::Json,
            "{\"Node Type\": \"Seq Scan\"}"
        ));
        assert!(plan_has_full_scan(
            PlanFormat::Json,
            "\"access_type\": \"ALL\""
        ));
        assert!(!plan_has_full_scan(
            PlanFormat::Json,
            "{\"Node Type\": \"Index Scan\"}"
        ));
        assert!(plan_has_full_scan(PlanFormat::Text, "SCAN t"));
        assert!(!plan_has_full_scan(
            PlanFormat::Text,
            "SEARCH t USING INDEX i (a=?)"
        ));
        assert!(plan_has_full_scan(
            PlanFormat::Xml,
            "<RelOp PhysicalOp=\"Table Scan\" />"
        ));
    }

    pub(crate) async fn sqlite_db(dir: &std::path::Path) -> Database {
        let mut spec = ConnectionSpec::new("sqlite");
        spec.database = Some(dir.join("t.db").to_string_lossy().into_owned());
        spec.allow_writes = true;
        let db = Database::open(&Registry::with_builtin(), &spec, WritePolicy::default())
            .await
            .unwrap();
        db.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, age INTEGER)",
            &[],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO users VALUES (1, 'a@x.io', 30), (2, 'b@x.io', 41)",
            &[],
        )
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn explains_on_sqlite_and_refuses_writes_even_when_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let db = sqlite_db(dir.path()).await;
        let plan = explain(&db, "SELECT * FROM users WHERE email = 'a@x.io'")
            .await
            .unwrap();
        assert_eq!(plan.format, PlanFormat::Text);
        assert!(plan.text.contains("users"), "{}", plan.text);
        assert!(plan.full_scan);
        let by_pk = explain(&db, "SELECT * FROM users WHERE id = 1")
            .await
            .unwrap();
        assert!(!by_pk.full_scan, "{}", by_pk.text);
        let err = explain(&db, "DELETE FROM users").await.unwrap_err();
        assert!(matches!(err, DbError::Unsupported(_)));
        let n = db
            .query("SELECT COUNT(*) FROM users", &[], None)
            .await
            .unwrap();
        assert_eq!(n.rows[0][0], DbValue::Int(2));
    }
}
