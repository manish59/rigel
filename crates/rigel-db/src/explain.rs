//! Query plans (`EXPLAIN`) for Postgres, MySQL, SQLite and SQL Server.
//!
//! Only a single read-only `SELECT` (or `WITH ... SELECT`, or `VALUES`) is accepted: the
//! statement goes through the conservative classifier first and is refused otherwise, whatever
//! the connection's write policy says. Plans are *estimated*: `ANALYZE` is never used, because
//! it executes the statement.
//!
//! SQL Server has no `EXPLAIN`; the plan comes from `SET SHOWPLAN_XML ON`, which the server
//! applies per session, so the driver does the whole exchange itself
//! ([`crate::core::DbConnection::estimated_plan`]): plain SQL batches on one locked connection, a probe that
//! the mode is really on before the statement is sent, and a connection that is closed if the
//! mode cannot be switched off again.

use serde::Serialize;

use crate::classify::{Dialect, SqlClass, classify, first_word};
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

/// The statement that produces a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainSteps {
    /// The statement whose rows are the plan. For SQL Server it is the query itself, which the
    /// driver must send in showplan mode ([`crate::core::DbConnection::estimated_plan`]), never as is.
    pub statement: String,
    /// Format of the rows.
    pub format: PlanFormat,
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
    if !matches!(
        first_word(body, dialect).as_str(),
        "SELECT" | "WITH" | "VALUES"
    ) {
        return Err(DbError::Unsupported(
            "EXPLAIN only accepts a SELECT, WITH or VALUES statement".into(),
        ));
    }
    let (statement, format) = match dialect {
        Dialect::Postgres => (format!("EXPLAIN (FORMAT JSON) {body}"), PlanFormat::Json),
        Dialect::MySql => (format!("EXPLAIN FORMAT=JSON {body}"), PlanFormat::Json),
        Dialect::Sqlite => (format!("EXPLAIN QUERY PLAN {body}"), PlanFormat::Text),
        Dialect::MsSql => (body.to_owned(), PlanFormat::Xml),
        Dialect::Generic => {
            return Err(DbError::Unsupported(
                "EXPLAIN is not supported for this kind of connection".into(),
            ));
        }
    };
    Ok(ExplainSteps { statement, format })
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
        PlanFormat::Xml => {
            // A clustered index scan reads every row of the table too.
            text.contains("PhysicalOp=\"Table Scan\"")
                || text.contains("PhysicalOp=\"Clustered Index Scan\"")
        }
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
    let rows = if dialect == Dialect::MsSql {
        db.raw()
            .estimated_plan(&steps.statement, &db.defaults())
            .await?
    } else {
        db.query(&steps.statement, &[], None).await?.rows
    };
    let text = plan_text(steps.format, dialect, &rows);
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
        assert_eq!(s.statement, "WITH x AS (SELECT 1 a) SELECT a FROM x");
        assert_eq!(s.format, PlanFormat::Xml);
    }

    #[test]
    fn reads_past_comments_the_way_the_classifier_does() {
        for (d, sql) in [
            (Dialect::MySql, "# why\nSELECT 1"),
            (Dialect::Postgres, "/* a /* nested */ b */ SELECT 1"),
            (Dialect::MsSql, "/* a /* nested */ b */ SELECT 1"),
        ] {
            assert!(explain_steps(d, sql).is_ok(), "{d:?}: {sql}");
        }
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
        assert!(plan_has_full_scan(
            PlanFormat::Xml,
            "<RelOp PhysicalOp=\"Clustered Index Scan\" />"
        ));
        assert!(!plan_has_full_scan(
            PlanFormat::Xml,
            "<RelOp PhysicalOp=\"Clustered Index Seek\" />"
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
