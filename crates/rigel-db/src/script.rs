//! Running a `.sql` file: its statements one by one on a guarded [`Database`], all or a
//! selection, stopping at the first error or continuing, with a result per statement.
//!
//! Every statement goes through the database's own write guard (read-only by default,
//! production confirmation), so a file is never more powerful than typing it by hand.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::core::{QueryOptions, QueryResult};
use crate::session::Database;
use crate::split::ScriptStatement;

/// What to do after a statement fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnError {
    /// Skip the remaining statements (the default).
    #[default]
    Stop,
    /// Run the remaining statements anyway.
    Continue,
}

/// How to run a script.
#[derive(Debug, Clone, Default)]
pub struct ScriptOptions {
    /// Stop or continue after a failure.
    pub on_error: OnError,
    /// 0-based indexes of the statements to run; `None` runs them all.
    pub only: Option<Vec<usize>>,
    /// Per-statement limits; `None` uses the connection's defaults.
    pub query: Option<QueryOptions>,
    /// The connection speaks SQL (writes without `RETURNING` report affected rows).
    /// False for NoSQL drivers, whose statements always take the row path.
    pub sql_driver: bool,
}

/// What one statement did.
#[derive(Debug, Clone)]
pub enum StatementStatus {
    /// It returned rows.
    Rows(QueryResult),
    /// It wrote; this many rows were affected.
    Affected(u64),
    /// It failed with this message.
    Failed(String),
    /// Not run: not selected, an earlier statement failed, or the run was cancelled.
    Skipped(&'static str),
}

/// Result of one statement of a script.
#[derive(Debug, Clone)]
pub struct StatementOutcome {
    /// 0-based index in the script.
    pub index: usize,
    /// 1-based line in the file.
    pub line: usize,
    /// What happened.
    pub status: StatementStatus,
    /// Wall time in milliseconds (0 when skipped).
    pub elapsed_ms: u64,
}

impl StatementOutcome {
    /// True when the statement failed.
    pub fn failed(&self) -> bool {
        matches!(self.status, StatementStatus::Failed(_))
    }

    /// One-line summary ("12 rows", "3 rows affected", "error: …", "skipped").
    pub fn summary(&self) -> String {
        match &self.status {
            StatementStatus::Rows(r) => format!(
                "{} row{}{}",
                r.rows.len(),
                if r.rows.len() == 1 { "" } else { "s" },
                if r.truncated { " (truncated)" } else { "" }
            ),
            StatementStatus::Affected(n) => {
                format!("{n} row{} affected", if *n == 1 { "" } else { "s" })
            }
            StatementStatus::Failed(e) => format!("error: {e}"),
            StatementStatus::Skipped(why) => format!("skipped ({why})"),
        }
    }
}

/// DML/DDL that returns no rows: run it with `execute` so the affected count is reported.
/// Statements with `RETURNING`/`OUTPUT` (or anything else) keep the row path.
pub fn reports_affected(stmt: &str) -> bool {
    let upper = strip_leading_comments(stmt).to_ascii_uppercase();
    let mut words = upper
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty());
    let first = words.next().unwrap_or("");
    const DML: [&str; 9] = [
        "INSERT", "UPDATE", "DELETE", "MERGE", "CREATE", "DROP", "ALTER", "TRUNCATE", "REPLACE",
    ];
    DML.contains(&first) && !words.any(|w| w == "RETURNING" || w == "OUTPUT")
}

/// `stmt` without the `--` and `/* */` comments in front of it.
pub fn strip_leading_comments(stmt: &str) -> &str {
    let mut s = stmt.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.find('\n').map_or("", |n| &rest[n + 1..]).trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.find("*/").map_or("", |n| &rest[n + 2..]).trim_start();
        } else {
            return s;
        }
    }
}

/// Run `stmts` in order on `db`. Returns one outcome per statement of the script (skipped
/// ones included). `cancel`, when set, skips everything not yet started.
pub async fn run_script(
    db: &Database,
    stmts: &[ScriptStatement],
    opts: &ScriptOptions,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<StatementOutcome> {
    let mut out = Vec::with_capacity(stmts.len());
    let mut stopped = false;
    for (index, st) in stmts.iter().enumerate() {
        let skip = |why| StatementOutcome {
            index,
            line: st.line,
            status: StatementStatus::Skipped(why),
            elapsed_ms: 0,
        };
        if opts.only.as_ref().is_some_and(|o| !o.contains(&index)) {
            out.push(skip("not selected"));
            continue;
        }
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            out.push(skip("cancelled"));
            continue;
        }
        if stopped {
            out.push(skip("an earlier statement failed"));
            continue;
        }
        let started = Instant::now();
        let status = if opts.sql_driver && reports_affected(&st.sql) {
            match db.execute(&st.sql, &[]).await {
                Ok(n) => StatementStatus::Affected(n),
                Err(e) => StatementStatus::Failed(e.to_string()),
            }
        } else {
            match db.query(&st.sql, &[], opts.query).await {
                Ok(r) => StatementStatus::Rows(r),
                Err(e) => StatementStatus::Failed(e.to_string()),
            }
        };
        let o = StatementOutcome {
            index,
            line: st.line,
            status,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        if o.failed() && opts.on_error == OnError::Stop {
            stopped = true;
        }
        out.push(o);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Dialect;
    use crate::config::ConnectionSpec;
    use crate::registry::Registry;
    use crate::session::WritePolicy;
    use crate::split::split_script;

    const FILE: &str = "-- seed data\n\
        CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT);\n\
        INSERT INTO t VALUES (1, 'a;b');\n\
        INSERT INTO missing VALUES (2);\n\
        INSERT INTO t VALUES (3, 'c');\n\
        SELECT * FROM t ORDER BY id;\n";

    async fn open(dir: &std::path::Path, allow_writes: bool) -> Database {
        let mut spec = ConnectionSpec::new("sqlite");
        spec.database = Some(dir.join("t.db").to_string_lossy().into_owned());
        spec.allow_writes = allow_writes;
        Database::open(&Registry::with_builtin(), &spec, WritePolicy::default())
            .await
            .unwrap()
    }

    fn opts(on_error: OnError) -> ScriptOptions {
        ScriptOptions {
            on_error,
            sql_driver: true,
            ..ScriptOptions::default()
        }
    }

    #[tokio::test]
    async fn stop_on_first_error_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path(), true).await;
        let stmts = split_script(FILE, Dialect::Sqlite);
        assert_eq!(stmts.len(), 5);
        let out = run_script(&db, &stmts, &opts(OnError::Stop), None).await;
        assert!(matches!(out[0].status, StatementStatus::Affected(_)));
        assert!(matches!(out[1].status, StatementStatus::Affected(1)));
        assert!(out[2].failed(), "{:?}", out[2]);
        assert_eq!(out[2].line, 4);
        assert!(matches!(out[3].status, StatementStatus::Skipped(_)));
        assert!(matches!(out[4].status, StatementStatus::Skipped(_)));
    }

    #[tokio::test]
    async fn continue_runs_everything_after_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path(), true).await;
        let stmts = split_script(FILE, Dialect::Sqlite);
        let out = run_script(&db, &stmts, &opts(OnError::Continue), None).await;
        assert!(out[2].failed());
        assert!(matches!(out[3].status, StatementStatus::Affected(1)));
        let StatementStatus::Rows(r) = &out[4].status else {
            panic!("{:?}", out[4]);
        };
        assert_eq!(r.rows.len(), 2);
        assert_eq!(out[4].summary(), "2 rows");
    }

    #[tokio::test]
    async fn selected_statements_and_read_only_guard() {
        let dir = tempfile::tempdir().unwrap();
        // A read-only connection does not create the file.
        std::fs::write(dir.path().join("t.db"), b"").unwrap();
        let db = open(dir.path(), false).await;
        let stmts = split_script("SELECT 1; CREATE TABLE x(a); SELECT 2;", Dialect::Sqlite);
        let mut o = opts(OnError::Continue);
        o.only = Some(vec![1, 2]);
        let out = run_script(&db, &stmts, &o, None).await;
        assert!(matches!(
            out[0].status,
            StatementStatus::Skipped("not selected")
        ));
        // Read-only connection: the write is refused by the guard, the read still runs.
        let StatementStatus::Failed(e) = &out[1].status else {
            panic!("{:?}", out[1]);
        };
        assert!(e.contains("read-only"), "{e}");
        assert!(matches!(out[2].status, StatementStatus::Rows(_)));
    }

    #[test]
    fn affected_rows_detection() {
        assert!(reports_affected("insert into t values (1)"));
        assert!(!reports_affected("INSERT INTO t VALUES (1) RETURNING id"));
        assert!(!reports_affected("SELECT 1"));
        assert!(reports_affected("-- note\n/* x */ CREATE TABLE t(a)"));
    }
}
