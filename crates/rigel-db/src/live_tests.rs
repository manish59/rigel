//! Opt-in tests against real servers: `cargo test -p rigel-db --features live-db`.
//!
//! Each test reads a connection string from the environment and silently passes when it
//! is unset: `RIGEL_TEST_PG_URL`, `RIGEL_TEST_MYSQL_URL`, `RIGEL_TEST_MSSQL_URL` (ADO form).

use crate::{ConnectionSpec, Database, DbValue, Registry, WritePolicy};

async fn smoke(kind: &str, var: &str, series_sql: &str) {
    let Ok(url) = std::env::var(var) else {
        eprintln!("skipped: {var} not set");
        return;
    };
    let mut spec = ConnectionSpec::new(kind);
    spec.url = Some(url);
    spec.max_rows = 5;
    spec.timeout_ms = 10_000;
    let db = Database::open(&Registry::with_builtin(), &spec, WritePolicy::default())
        .await
        .unwrap();
    db.ping().await.unwrap();
    let r = db.query("SELECT 1 AS one", &[], None).await.unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    let r = db.query(series_sql, &[], None).await.unwrap();
    assert_eq!(r.rows.len(), 5);
    assert!(r.truncated);
    assert!(db.query("DELETE FROM nothing", &[], None).await.is_err());
    let s = db.schema().await.unwrap();
    assert!(!s.databases.is_empty());
    let _ = DbValue::Null;
}

#[tokio::test]
async fn postgres_live() {
    smoke(
        "postgres",
        "RIGEL_TEST_PG_URL",
        "SELECT g FROM generate_series(1, 100) g",
    )
    .await;
}

#[tokio::test]
async fn mysql_live() {
    smoke(
        "mysql",
        "RIGEL_TEST_MYSQL_URL",
        "WITH RECURSIVE n(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM n WHERE g < 100) SELECT g FROM n",
    )
    .await;
}

#[tokio::test]
async fn mssql_live() {
    smoke(
        "mssql",
        "RIGEL_TEST_MSSQL_URL",
        "WITH n(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM n WHERE g < 100) SELECT g FROM n",
    )
    .await;
}

/// Bound parameters whose placeholder type the server infers (`g = $1` is `int4`, `x > $1` is
/// `numeric`), sent as numbers, text and floats through the same cached statement.
async fn params(kind: &str, var: &str, eq_sql: &str, gt_sql: &str) {
    let Ok(url) = std::env::var(var) else {
        eprintln!("skipped: {var} not set");
        return;
    };
    let mut spec = ConnectionSpec::new(kind);
    spec.url = Some(url);
    spec.timeout_ms = 10_000;
    let db = Database::open(&Registry::with_builtin(), &spec, WritePolicy::default())
        .await
        .unwrap();
    for p in [
        DbValue::Int(7),
        DbValue::Text("7".into()),
        DbValue::Float(7.0),
        DbValue::Int(7),
    ] {
        let r = db.query(eq_sql, &[p.clone()], None).await.unwrap();
        assert_eq!(r.rows.len(), 1, "{kind} {p:?}");
        assert_eq!(r.rows[0][0].as_i64(), Some(7), "{kind} {p:?}");
    }
    for p in [
        DbValue::Int(5),
        DbValue::Text("5".into()),
        DbValue::Float(5.0),
        DbValue::Decimal("5.00".into()),
    ] {
        let r = db.query(gt_sql, &[p.clone()], None).await.unwrap();
        assert_eq!(r.rows.len(), 2, "{kind} {p:?}: {:?}", r.rows);
    }
}

#[tokio::test]
async fn postgres_live_params() {
    params(
        "postgres",
        "RIGEL_TEST_PG_URL",
        "SELECT g FROM generate_series(1, 10) g WHERE g = $1",
        "SELECT x FROM (VALUES (1.50::numeric), (7.25), (12.00)) v(x) WHERE x > $1",
    )
    .await;
}

#[tokio::test]
async fn mysql_live_params() {
    params(
        "mysql",
        "RIGEL_TEST_MYSQL_URL",
        "WITH RECURSIVE n(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM n WHERE g < 10) SELECT g FROM n WHERE g = ?",
        "SELECT x FROM (SELECT CAST(1.50 AS DECIMAL(10,2)) AS x UNION ALL SELECT 7.25 UNION ALL SELECT 12.00) v WHERE x > ?",
    )
    .await;
}

#[tokio::test]
async fn mssql_live_params() {
    params(
        "mssql",
        "RIGEL_TEST_MSSQL_URL",
        "WITH n(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM n WHERE g < 10) SELECT g FROM n WHERE g = @P1",
        "SELECT x FROM (VALUES (CAST(1.50 AS DECIMAL(10,2))), (7.25), (12.00)) v(x) WHERE x > @P1",
    )
    .await;
}
