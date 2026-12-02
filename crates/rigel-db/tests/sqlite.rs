//! Full-contract tests against in-process SQLite (no network, no Docker).

use std::sync::Arc;
use std::time::{Duration, Instant};

use rigel_db::{
    ConnectionSpec, Database, DbError, DbValue, QueryOptions, Registry, WritePolicy, WriteRequest,
    schema::queries,
};

fn spec(path: &str, allow_writes: bool) -> ConnectionSpec {
    let mut s = ConnectionSpec::new("sqlite");
    s.database = Some(path.to_owned());
    s.allow_writes = allow_writes;
    s
}

async fn open(spec: &ConnectionSpec, policy: WritePolicy) -> Database {
    Database::open(&Registry::with_builtin(), spec, policy)
        .await
        .unwrap()
}

/// A temp database file seeded through a writable connection.
async fn seeded() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db").to_string_lossy().into_owned();
    let w = open(&spec(&path, true), WritePolicy::default()).await;
    for sql in [
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, avatar BLOB, active BOOLEAN, born DATE, seen DATETIME, note TEXT DEFAULT 'n/a')",
        "CREATE UNIQUE INDEX users_name ON users(name)",
        "CREATE VIEW active_users AS SELECT id, name FROM users WHERE active",
        "INSERT INTO users VALUES (1, 'ada', 9.5, x'0102ff', 1, '1815-12-10', '2020-01-02 03:04:05', 'a')",
        "INSERT INTO users VALUES (2, 'bob', NULL, NULL, 0, NULL, NULL, 'b')",
    ] {
        w.execute(sql, &[]).await.unwrap();
    }
    w.close().await.unwrap();
    (dir, path)
}

#[tokio::test]
async fn query_decodes_types() {
    let (_d, path) = seeded().await;
    let db = open(&spec(&path, false), WritePolicy::default()).await;
    let r = db
        .query("SELECT * FROM users ORDER BY id", &[], None)
        .await
        .unwrap();
    let names: Vec<_> = r.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "id", "name", "score", "avatar", "active", "born", "seen", "note"
        ]
    );
    assert_eq!(r.columns[0].type_name, "INTEGER");
    assert_eq!(r.rows.len(), 2);
    let ada = &r.rows[0];
    assert_eq!(ada[0], DbValue::Int(1));
    assert_eq!(ada[1], DbValue::Text("ada".into()));
    assert_eq!(ada[2], DbValue::Float(9.5));
    assert_eq!(ada[3], DbValue::Bytes(vec![1, 2, 255]));
    assert_eq!(ada[4], DbValue::Bool(true));
    assert_eq!(ada[5], DbValue::Date("1815-12-10".into()));
    assert_eq!(ada[6], DbValue::Timestamp("2020-01-02 03:04:05".into()));
    let bob = &r.rows[1];
    assert_eq!(bob[2], DbValue::Null);
    assert_eq!(bob[3], DbValue::Null);
    assert!(!r.truncated);
    // expression columns decode dynamically
    let r = db
        .query("SELECT 1 + 1, 2.5, 'x', NULL", &[], None)
        .await
        .unwrap();
    assert_eq!(
        r.rows[0],
        [
            DbValue::Int(2),
            DbValue::Float(2.5),
            DbValue::Text("x".into()),
            DbValue::Null
        ]
    );
}

#[tokio::test]
async fn parameters_bind() {
    let (_d, path) = seeded().await;
    let db = open(&spec(&path, false), WritePolicy::default()).await;
    let r = db
        .query(
            "SELECT name FROM users WHERE id = ? AND name = ?",
            &[DbValue::Int(1), DbValue::Text("ada".into())],
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows, [[DbValue::Text("ada".into())]]);
    let r = db
        .query(
            "SELECT ? IS NULL, ?",
            &[DbValue::Null, DbValue::Bool(true)],
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows[0], [DbValue::Int(1), DbValue::Int(1)]);
    assert!(
        db.query("SELECT ?", &[DbValue::Array(vec![])], None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn row_cap_streams_and_truncates() {
    let db = open(&spec(":memory:", false), WritePolicy::default()).await;
    let sql = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 100000) SELECT x FROM n";
    let opts = QueryOptions {
        timeout: Duration::from_secs(30),
        max_rows: 10,
    };
    let t = Instant::now();
    let r = db.query(sql, &[], Some(opts)).await.unwrap();
    assert_eq!(r.rows.len(), 10);
    assert!(r.truncated);
    assert!(t.elapsed() < Duration::from_secs(10));
    // exactly at the cap is not truncated
    let r = db
        .query(
            "SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3",
            &[],
            Some(QueryOptions {
                max_rows: 3,
                ..opts
            }),
        )
        .await
        .unwrap();
    assert_eq!((r.rows.len(), r.truncated), (3, false));
    // the connection is usable afterwards
    let r = db.query("SELECT 7", &[], None).await.unwrap();
    assert_eq!(r.rows[0][0], DbValue::Int(7));
}

#[tokio::test]
async fn stream_yields_rows_incrementally() {
    let db = open(&spec(":memory:", false), WritePolicy::default()).await;
    let mut s = db
        .stream(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5) SELECT x FROM n",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(s.columns()[0].name, "x");
    let mut got = Vec::new();
    while let Some(r) = s.next().await.unwrap() {
        got.push(r[0].as_i64().unwrap());
    }
    assert_eq!(got, [1, 2, 3, 4, 5]);
    assert!(!s.truncated());
}

const FOREVER: &str =
    "WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM r) SELECT count(*) FROM r";

#[tokio::test]
async fn timeout_cancels_the_statement() {
    let db = open(&spec(":memory:", false), WritePolicy::default()).await;
    let opts = QueryOptions {
        timeout: Duration::from_millis(300),
        max_rows: 10,
    };
    let t = Instant::now();
    let err = db.query(FOREVER, &[], Some(opts)).await.unwrap_err();
    assert!(matches!(err, DbError::Timeout(300)), "{err:?}");
    assert!(t.elapsed() < Duration::from_secs(5));
    // interrupted statement released the connection
    let r = db.query("SELECT 1", &[], None).await.unwrap();
    assert_eq!(r.rows[0][0], DbValue::Int(1));
}

#[tokio::test]
async fn explicit_cancel_interrupts() {
    let db = Arc::new(open(&spec(":memory:", false), WritePolicy::default()).await);
    let d2 = db.clone();
    let task = tokio::spawn(async move { d2.query(FOREVER, &[], None).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    db.cancel().await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("cancel should end the query")
        .unwrap();
    assert!(res.is_err());
    let r = db.query("SELECT 2", &[], None).await.unwrap();
    assert_eq!(r.rows[0][0], DbValue::Int(2));
}

#[tokio::test]
async fn read_only_refuses_writes() {
    let (_d, path) = seeded().await;
    let db = open(&spec(&path, false), WritePolicy::default()).await;
    for sql in [
        "INSERT INTO users (id, name) VALUES (9, 'z')",
        "DELETE FROM users",
        "DROP TABLE users",
        "SELECT 1; DELETE FROM users",
        "WITH d AS (SELECT 1) DELETE FROM users",
    ] {
        let e = db.query(sql, &[], None).await.unwrap_err();
        assert!(matches!(e, DbError::WriteRefused(_)), "{sql}: {e:?}");
        let e = db.execute(sql, &[]).await.unwrap_err();
        assert!(matches!(e, DbError::WriteRefused(_)), "{sql}: {e:?}");
    }
    // Defence in depth: even bypassing the classifier, the file is opened read-only.
    let raw = db
        .raw()
        .execute("INSERT INTO users (id, name) VALUES (9, 'z')", &[])
        .await;
    assert!(raw.is_err());
    let r = db
        .query("SELECT count(*) FROM users", &[], None)
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], DbValue::Int(2));
}

#[tokio::test]
async fn writes_allowed_when_enabled_and_report_rows_affected() {
    let (_d, path) = seeded().await;
    let db = open(&spec(&path, true), WritePolicy::default()).await;
    let n = db
        .execute(
            "UPDATE users SET score = ? WHERE id IN (1, 2)",
            &[DbValue::Float(1.0)],
        )
        .await
        .unwrap();
    assert_eq!(n, 2);
    let r = db
        .query("SELECT sum(score) FROM users", &[], None)
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], DbValue::Float(2.0));
}

#[tokio::test]
async fn production_writes_need_confirmation() {
    let (_d, path) = seeded().await;
    let sql = "UPDATE users SET score = 0";
    // production, no hook (non-interactive): denied
    let prod = WritePolicy {
        env_is_production: true,
        ..WritePolicy::default()
    };
    let db = open(&spec(&path, true), prod).await;
    assert!(matches!(
        db.execute(sql, &[]).await.unwrap_err(),
        DbError::ConfirmationRequired(_)
    ));
    // reads are never gated
    db.query("SELECT 1", &[], None).await.unwrap();
    // production with a hook that declines / approves
    let decline: rigel_db::ConfirmHook = Arc::new(|_: &WriteRequest| false);
    let db = open(
        &spec(&path, true),
        WritePolicy {
            env_is_production: true,
            confirm: Some(decline),
            ..WritePolicy::default()
        },
    )
    .await;
    assert!(db.execute(sql, &[]).await.is_err());
    let approve: rigel_db::ConfirmHook = Arc::new(|r: &WriteRequest| r.sql.starts_with("UPDATE"));
    let db = open(
        &spec(&path, true),
        WritePolicy {
            env_is_production: true,
            confirm: Some(approve),
            ..WritePolicy::default()
        },
    )
    .await;
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 2);
    // non-production: no confirmation involved
    let db = open(&spec(&path, true), WritePolicy::default()).await;
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 2);
}

#[tokio::test]
async fn schema_introspection() {
    let (_d, path) = seeded().await;
    let db = open(&spec(&path, false), WritePolicy::default()).await;
    let s = db.schema().await.unwrap();
    assert_eq!(s.databases, ["main"]);
    let main = &s.schemas[0];
    assert_eq!(main.name, "main");
    let users = main.tables.iter().find(|t| t.name == "users").unwrap();
    assert_eq!(users.columns.len(), 8);
    let id = &users.columns[0];
    assert!(id.primary_key);
    let name = &users.columns[1];
    assert_eq!((name.data_type.as_str(), name.nullable), ("TEXT", false));
    assert!(users.columns[2].nullable);
    assert_eq!(users.columns[7].default.as_deref(), Some("'n/a'"));
    let idx = users
        .indexes
        .iter()
        .find(|i| i.name == "users_name")
        .unwrap();
    assert!(idx.unique && !idx.primary);
    assert_eq!(idx.columns, ["name"]);
    let view = main
        .tables
        .iter()
        .find(|t| t.name == "active_users")
        .unwrap();
    assert_eq!(view.kind, rigel_db::core::TableKind::View);
    assert!(queries(rigel_db::Dialect::Sqlite).is_some());
}

#[tokio::test]
async fn ping_close_and_errors() {
    let db = open(&spec(":memory:", false), WritePolicy::default()).await;
    db.ping().await.unwrap();
    let e = db.query("SELECT * FROM nope", &[], None).await.unwrap_err();
    assert!(matches!(e, DbError::Query(_)), "{e:?}");
    db.close().await.unwrap();
    assert!(db.query("SELECT 1", &[], None).await.is_err());
    db.cancel().await.unwrap(); // after close: harmless
    // unknown kind and missing file
    let bad = ConnectionSpec::new("oracle");
    assert!(matches!(
        Registry::with_builtin().connect(&bad).await.err().unwrap(),
        DbError::UnknownKind(_)
    ));
    let missing = spec("/nonexistent/dir/x.db", false);
    assert!(Registry::with_builtin().connect(&missing).await.is_err());
}
