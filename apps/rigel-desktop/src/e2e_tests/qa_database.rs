//! QA suite I (docs/qa/cases/I.md): the Database window driven by clicks. Each engine runs
//! the same script: click the connection in the tree (connect + schema), Test, type a query
//! and press Run, a write refused while read-only, Mark prod + Writes allowed + the typed
//! confirmation, then the wrong-password and server-down connections.
//!
//! SQLite (I4) runs in every `cargo test`; the server engines (I2 Postgres, I3 MySQL, I5 SQL
//! Server, I6 MongoDB, I7 Redis, I8 DynamoDB) need `RIGEL_TEST_SERVICES=1` and the testenv
//! stack (`scripts/test-services.sh up`).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_live::{Ports, select_env, testenv_collection};
use super::qa_ui::{click, live, palette, type_into, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::database::DatabaseView;
use crate::panels::database::conn::{self, DbContext};

/// The Database window of the app on `c`, environment `env` selected.
fn db_window<'a>(
    cx: &'a mut TestAppContext,
    c: &Collection,
    env: Option<&str>,
) -> (
    Entity<AppView>,
    Entity<DatabaseView>,
    &'a mut VisualTestContext,
) {
    let (app, vcx) = open_app(cx, &c.dir);
    if let Some(e) = env {
        select_env(&app, vcx, e);
    }
    palette(&app, vcx, "Database: manage connections");
    let db = app.read_with(vcx, |v, _| v.tools.database.clone());
    wait_until(vcx, "the connections", |c| {
        db.read_with(c, |v, _| !v.e2e_tree().is_empty())
    });
    (app, db, vcx)
}

fn status(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> (String, bool) {
    db.read_with(vcx, |v, _| v.e2e_status()).unwrap_or_default()
}

fn idle(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, what: &str) {
    wait_until(vcx, what, |c| {
        db.read_with(c, |v, _| {
            !v.e2e_running()
                && v.e2e_status()
                    .is_some_and(|(m, _)| !m.ends_with('…') && !m.starts_with("Running"))
        })
    });
}

/// Click connection `name` in the tree and wait until it is connected (or failed).
fn connect(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) -> (String, bool) {
    click(vcx, &format!("db-tree-{name}"));
    wait_until(vcx, &format!("{name} to connect"), |c| {
        db.read_with(c, |v, _| {
            v.e2e_status().is_some_and(|(m, err)| {
                err || m.starts_with("Connected to") || m.starts_with("Sign in")
            })
        })
    });
    status(db, vcx)
}

/// Type `sql` into the editor and press Run; wait for the result.
fn run(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, sql: &str) -> (String, bool) {
    type_into(vcx, "db-editor", sql);
    let typed = db.read_with(vcx, |v, cx| v.e2e_editor_text(cx));
    assert_eq!(typed, sql, "the editor shows what was typed");
    click(vcx, "db-run");
    if db.read_with(vcx, |v, _| v.e2e_confirming()) {
        return ("confirm".into(), false);
    }
    idle(db, vcx, "the query");
    status(db, vcx)
}

fn rows(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> Vec<Vec<String>> {
    db.read_with(vcx, |v, _| v.e2e_rows())
}

/// The script every engine runs. `select` returns the three seeded rows ordered by id,
/// `write` deletes the row with id 3 (refused read-only, confirmed on prod), `count`
/// returns one row whose text contains the number of rows left.
struct Engine<'a> {
    conn: &'a str,
    table: &'a str,
    select: &'a str,
    write: &'a str,
    after_write: &'a str,
}

fn engine_script(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, e: &Engine) {
    // Connect by clicking the tree row: the schema shows the seeded table.
    let (m, err) = connect(db, vcx, e.conn);
    assert!(!err, "{}: {m}", e.conn);
    wait_until(vcx, "the table in the tree", |c| {
        db.read_with(c, |v, _| v.e2e_tree().iter().any(|l| l == e.table))
    });
    // Toolbar: Test, Mark prod, Read-only are on screen; Test pings.
    for b in ["db-test", "db-prod", "db-writes", "db-run", "db-run-all"] {
        visible(vcx, b);
    }
    click(vcx, "db-test");
    wait_until(vcx, "the test", |c| {
        db.read_with(c, |v, _| {
            v.e2e_status()
                .is_some_and(|(m, _)| m.starts_with("Connection works"))
        })
    });

    // Query.
    let (m, err) = run(db, vcx, e.select);
    assert!(!err, "{}: {m}", e.conn);
    let r = rows(db, vcx);
    assert_eq!(r.len(), 3, "{}: {r:?}", e.conn);
    assert!(r[0].iter().any(|c| c.contains("Apple")), "{r:?}");

    // Read-only refuses the write; nothing changed.
    let (m, _) = run(db, vcx, e.write);
    assert!(m.starts_with("Refused"), "{}: {m}", e.conn);
    run(db, vcx, e.select);
    assert_eq!(rows(db, vcx).len(), 3, "the refused write changed nothing");

    // Mark prod, allow writes: the write asks for the typed name, then runs.
    click(vcx, "db-prod");
    click(vcx, "db-writes");
    wait_until(vcx, "the reconnect", |c| {
        db.read_with(c, |v, _| {
            v.e2e_status()
                .is_some_and(|(m, _)| m.starts_with("Connected to"))
        })
    });
    let (m, _) = run(db, vcx, e.write);
    assert_eq!(m, "confirm", "{}: a production write asks first", e.conn);
    visible(vcx, "db-confirm-input");
    // A wrong name does not run it.
    type_into(vcx, "db-confirm-input", "not-the-name");
    click(vcx, "db-confirm-run");
    assert!(db.read_with(vcx, |v, _| v.e2e_confirming()));
    type_into(vcx, "db-confirm-input", e.conn);
    click(vcx, "db-confirm-run");
    assert!(!db.read_with(vcx, |v, _| v.e2e_confirming()));
    idle(db, vcx, "the confirmed write");
    let (m, err) = status(db, vcx);
    assert!(!err, "{}: {m}", e.conn);
    run(db, vcx, e.after_write);
    assert_eq!(rows(db, vcx).len(), 2, "{}: the write ran once", e.conn);
    // Back to safe defaults.
    click(vcx, "db-writes");
    click(vcx, "db-prod");
}

// ---- I4 SQLite (local, always on) ---------------------------------------------------------

fn sqlite_collection() -> Collection {
    let c = Collection::new();
    c.file("rigel.toml", "name = \"QA SQLite\"\nformat = 1\n");
    let file = c.dir.join("shop.sqlite");
    c.file(
        "connections/databases/shop.toml",
        format!(
            "kind = \"sqlite\"\ndatabase = '{}'\n",
            file.to_string_lossy()
        ),
    );
    c.file(
        "connections/databases/missing.toml",
        format!(
            "kind = \"sqlite\"\ndatabase = '{}'\n",
            c.dir.join("no-such.sqlite").to_string_lossy()
        ),
    );
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    seed(
        &c,
        None,
        "kind = \"sqlite\"\ndatabase = '{{f}}'\n",
        &[("f", file.to_string_lossy().as_ref())],
        &[
            "CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL)",
            "INSERT INTO products VALUES (1,'Apple',1.5),(2,'Banana',7.25),(3,'Cherry',12)",
        ],
    );
    c
}

/// Write fixtures through Rigel's own write path (setup, not under test).
fn seed(c: &Collection, _env: Option<&str>, toml: &str, vars: &[(&str, &str)], sql: &[&str]) {
    let mut scopes = rigel_script::VariableScopes::default();
    for (k, v) in vars {
        scopes.environment.insert((*k).into(), (*v).into());
    }
    let ctx = DbContext {
        root: c.dir.clone(),
        scopes,
        env_name: None,
        production: false,
        trusted: true,
    };
    let cfg = rigel_db::ConnectionConfig::from_toml(toml).unwrap();
    crate::exec::runtime().block_on(async {
        let db = conn::open(&ctx, &cfg, true, false, Arc::new(AtomicBool::new(false)))
            .await
            .unwrap();
        for s in sql {
            db.execute(s, &[])
                .await
                .unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        db.close().await.unwrap();
    });
}

/// I4.1–I4.5: SQLite connect, browse, Test, query, read-only, prod confirmation.
#[gpui::test]
async fn qa_i4_sqlite_engine_script(cx: &mut TestAppContext) {
    let c = sqlite_collection();
    let (_app, db, vcx) = db_window(cx, &c, None);
    engine_script(
        &db,
        vcx,
        &Engine {
            conn: "shop",
            table: "products",
            select: "SELECT id, name FROM products ORDER BY id",
            write: "DELETE FROM products WHERE id = 3",
            after_write: "SELECT id FROM products",
        },
    );
}

/// I4.8 (regression): Mark prod then Writes allowed in quick succession. The reconnect
/// for the first toggle was still opening, so the second was skipped and the read-only
/// connection stayed live under a "Writes allowed" button: the confirmed write was
/// refused with "this connection is read-only". Now the stale connection is reopened.
#[gpui::test]
async fn qa_i4_quick_prod_and_writes_toggles_reconnect(cx: &mut TestAppContext) {
    let c = sqlite_collection();
    let (_app, db, vcx) = db_window(cx, &c, None);
    connect(&db, vcx, "shop");
    db.update(vcx, |v, cx| v.e2e_toggle_prod_then_writes(cx));
    wait_until(vcx, "the reconnect", |c| {
        db.read_with(c, |v, _| {
            v.e2e_status()
                .is_some_and(|(m, _)| m.starts_with("Connected to"))
        })
    });
    let (m, _) = run(&db, vcx, "DELETE FROM products WHERE id = 3");
    assert_eq!(m, "confirm");
    type_into(vcx, "db-confirm-input", "shop");
    click(vcx, "db-confirm-run");
    idle(&db, vcx, "the confirmed write");
    let (m, err) = status(&db, vcx);
    assert!(!err, "{m}");
    run(&db, vcx, "SELECT id FROM products");
    assert_eq!(rows(&db, vcx).len(), 2);
}

/// I4.6: a file that does not exist is an error naming the file, never created.
#[gpui::test]
async fn qa_i4_sqlite_missing_file_fails_correctly(cx: &mut TestAppContext) {
    let c = sqlite_collection();
    let (_app, db, vcx) = db_window(cx, &c, None);
    let (m, err) = connect(&db, vcx, "missing");
    assert!(err, "{m}");
    assert!(m.starts_with("Cannot connect to missing"), "{m}");
    assert!(
        !c.dir.join("no-such.sqlite").exists(),
        "Connect must not create the file"
    );
}

/// I4.7: an SQL error shows the database's message and an empty grid.
#[gpui::test]
async fn qa_i4_sqlite_sql_error_fails_correctly(cx: &mut TestAppContext) {
    let c = sqlite_collection();
    let (_app, db, vcx) = db_window(cx, &c, None);
    connect(&db, vcx, "shop");
    let (m, err) = run(&db, vcx, "SELECT * FROM no_such_table");
    assert!(err && m.contains("no such table"), "{m}");
    assert!(rows(&db, vcx).is_empty());
}

// ---- live engines -----------------------------------------------------------------------

fn live_env(p: &Ports) -> Vec<(&'static str, String)> {
    vec![
        ("pg_port", p.pg.to_string()),
        ("mysql_port", p.mysql.to_string()),
        ("mssql_port", p.mssql.to_string()),
        ("mssql_db", "tempdb".into()),
        ("mongo_port", p.mongo.to_string()),
        ("redis_port", p.redis.to_string()),
        ("dynamo_port", p.dynamo.to_string()),
        ("PG_PASSWORD", "rigel".into()),
        ("MYSQL_PASSWORD", "rigel".into()),
        ("MSSQL_PASSWORD", "Rigel_pass1".into()),
    ]
}

fn seed_live(c: &Collection, conn_name: &str, sql: &[&str]) {
    let p = Ports::from_env();
    let vars = live_env(&p);
    let refs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let toml = std::fs::read_to_string(
        c.dir
            .join(format!("connections/databases/{conn_name}.toml")),
    )
    .unwrap();
    seed(c, Some("qa"), &toml, &refs, sql);
}

fn sql_fixture(create: &str) -> Vec<String> {
    vec![
        "DROP TABLE IF EXISTS qa_products".into(),
        create.into(),
        "INSERT INTO qa_products (id, name, price) VALUES (1,'Apple',1.5),(2,'Banana',7.25),(3,'Cherry',12)".into(),
    ]
}

fn live_sql(cx: &mut TestAppContext, conn: &str, create: &str) {
    let c = testenv_collection();
    let sql = sql_fixture(create);
    let refs: Vec<&str> = sql.iter().map(String::as_str).collect();
    seed_live(&c, conn, &refs);
    let (_app, db, vcx) = db_window(cx, &c, Some("qa"));
    engine_script(
        &db,
        vcx,
        &Engine {
            conn,
            table: "qa_products",
            select: "SELECT id, name FROM qa_products ORDER BY id",
            write: "DELETE FROM qa_products WHERE id = 3",
            after_write: "SELECT id FROM qa_products",
        },
    );
}

/// I2.1–I2.6 PostgreSQL.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i2_live_postgres_engine_script(cx: &mut TestAppContext) {
    if !live("qa_i2_live_postgres_engine_script") {
        return;
    }
    live_sql(
        cx,
        "pg",
        "CREATE TABLE qa_products (id int PRIMARY KEY, name varchar(40), price numeric(8,2))",
    );
}

/// I3.1–I3.6 MySQL.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i3_live_mysql_engine_script(cx: &mut TestAppContext) {
    if !live("qa_i3_live_mysql_engine_script") {
        return;
    }
    live_sql(
        cx,
        "mysql",
        "CREATE TABLE qa_products (id int PRIMARY KEY, name varchar(40), price decimal(8,2))",
    );
}

/// I5.1–I5.6 SQL Server.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i5_live_mssql_engine_script(cx: &mut TestAppContext) {
    if !live("qa_i5_live_mssql_engine_script") {
        return;
    }
    live_sql(
        cx,
        "mssql",
        "CREATE TABLE qa_products (id int PRIMARY KEY, name nvarchar(40), price decimal(8,2))",
    );
}

/// I2.7 / I3.7: a wrong password fails with the server's message, never the password.
/// I2.8: a stopped server says it cannot reach it.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i2_i3_live_wrong_password_and_down_fail_correctly(cx: &mut TestAppContext) {
    if !live("qa_i2_i3_live_wrong_password_and_down_fail_correctly") {
        return;
    }
    let c = testenv_collection();
    let (_app, db, vcx) = db_window(cx, &c, Some("qa"));
    for name in ["pg-wrong-password", "mysql-wrong-password", "pg-down"] {
        let (m, err) = connect(&db, vcx, name);
        assert!(err, "{name}: {m}");
        assert!(m.starts_with(&format!("Cannot connect to {name}")), "{m}");
        assert!(
            !m.contains("not-the-password"),
            "{name} leaks the password: {m}"
        );
        if name == "pg-down" {
            assert!(
                m.to_lowercase().contains("reach") || m.contains("refused"),
                "{m}"
            );
        } else {
            assert!(
                m.to_lowercase().contains("password") || m.contains("denied"),
                "{name}: {m}"
            );
        }
    }
}

/// I6.1–I6.4 MongoDB: find and aggregate through `SELECT {json}`, a write refused.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i6_live_mongo_find_aggregate(cx: &mut TestAppContext) {
    if !live("qa_i6_live_mongo_find_aggregate") {
        return;
    }
    let c = testenv_collection();
    seed_live(
        &c,
        "mongo",
        &[
            r#"UPDATE {"op":"delete","target":"qa_products","args":{"filter":{},"many":true,"all":true}}"#,
            r#"UPDATE {"op":"insert","target":"qa_products","args":{"documents":[{"sku":"A-1","name":"Apple","price":1.5},{"sku":"B-2","name":"Banana","price":7.25},{"sku":"C-3","name":"Cherry","price":12}]}}"#,
        ],
    );
    let (_app, db, vcx) = db_window(cx, &c, Some("qa"));
    let (m, err) = connect(&db, vcx, "mongo");
    assert!(!err, "{m}");
    let (m, err) = run(
        &db,
        vcx,
        r#"SELECT {"op":"find","target":"qa_products","args":{"filter":{"price":{"$gt":5}},"sort":{"price":1}}}"#,
    );
    assert!(!err, "{m}");
    let r = rows(&db, vcx);
    assert_eq!(r.len(), 2, "{r:?}");
    let (m, err) = run(
        &db,
        vcx,
        r#"SELECT {"op":"aggregate","target":"qa_products","args":{"pipeline":[{"$group":{"_id":null,"n":{"$sum":1}}}]}}"#,
    );
    assert!(!err, "{m}");
    let r = rows(&db, vcx);
    assert!(r.iter().flatten().any(|c| c.contains('3')), "{r:?}");
    let (m, _) = run(
        &db,
        vcx,
        r#"UPDATE {"op":"delete","target":"qa_products","args":{"filter":{}}}"#,
    );
    assert!(m.starts_with("Refused"), "{m}");
}

/// I7.1–I7.4 Redis: keys browser, GET / TTL commands, a write refused.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i7_live_redis_keys_and_commands(cx: &mut TestAppContext) {
    if !live("qa_i7_live_redis_keys_and_commands") {
        return;
    }
    let c = testenv_collection();
    seed_live(
        &c,
        "redis",
        &[
            r#"UPDATE {"op":"set","target":"qa:greeting","args":["hello from qa"]}"#,
            r#"UPDATE {"op":"expire","target":"qa:greeting","args":[600]}"#,
        ],
    );
    let (_app, db, vcx) = db_window(cx, &c, Some("qa"));
    let (m, err) = connect(&db, vcx, "redis");
    assert!(!err, "{m}");
    let (m, err) = run(&db, vcx, r#"SELECT {"op":"get","target":"qa:greeting"}"#);
    assert!(!err, "{m}");
    assert!(
        rows(&db, vcx)
            .iter()
            .flatten()
            .any(|c| c.contains("hello from qa")),
        "{:?}",
        rows(&db, vcx)
    );
    let (m, err) = run(&db, vcx, r#"SELECT {"op":"ttl","target":"qa:greeting"}"#);
    assert!(!err, "{m}");
    let ttl: Vec<String> = rows(&db, vcx).into_iter().flatten().collect();
    assert!(
        ttl.iter()
            .any(|c| c.chars().filter(char::is_ascii_digit).count() >= 2),
        "TTL shows seconds left: {ttl:?}"
    );
    let (m, _) = run(&db, vcx, r#"UPDATE {"op":"del","target":"qa:greeting"}"#);
    assert!(m.starts_with("Refused"), "{m}");
}

/// Create a DynamoDB Local table (Rigel has no CreateTable: tables are infrastructure).
/// DynamoDB Local accepts any signature; 400 means it exists already.
fn dynamo_create_table(port: u16, table: &str) {
    use std::io::{Read, Write};
    let body = format!(
        r#"{{"TableName":"{table}","BillingMode":"PAY_PER_REQUEST","AttributeDefinitions":[{{"AttributeName":"sku","AttributeType":"S"}}],"KeySchema":[{{"AttributeName":"sku","KeyType":"HASH"}}]}}"#
    );
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-amz-json-1.0\r\n\
         X-Amz-Target: DynamoDB_20120810.CreateTable\r\n\
         Authorization: AWS4-HMAC-SHA256 Credential=testenv/20240101/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=0\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    assert!(
        out.starts_with("HTTP/1.1 200") || out.starts_with("HTTP/1.1 400"),
        "{out}"
    );
}

/// I8.1–I8.3 DynamoDB Local: scan with a filter, get_item, a missing table, a write refused.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i8_live_dynamo_scan(cx: &mut TestAppContext) {
    if !live("qa_i8_live_dynamo_scan") {
        return;
    }
    let c = testenv_collection();
    dynamo_create_table(Ports::from_env().dynamo, "qa_products");
    seed_live(
        &c,
        "dynamo",
        &[
            r#"UPDATE {"op":"put_item","target":"qa_products","args":{"item":{"sku":"A-1","name":"Apple","price":1.5}}}"#,
            r#"UPDATE {"op":"put_item","target":"qa_products","args":{"item":{"sku":"B-2","name":"Banana","price":7.25}}}"#,
            r#"UPDATE {"op":"put_item","target":"qa_products","args":{"item":{"sku":"C-3","name":"Cherry","price":12}}}"#,
        ],
    );
    let (_app, db, vcx) = db_window(cx, &c, Some("qa"));
    let (m, err) = connect(&db, vcx, "dynamo");
    assert!(!err, "{m}");
    let (m, err) = run(
        &db,
        vcx,
        r#"SELECT {"op":"scan","target":"qa_products","args":{"filter":"price > :p","values":{":p":5}}}"#,
    );
    assert!(!err, "{m}");
    assert_eq!(rows(&db, vcx).len(), 2, "{:?}", rows(&db, vcx));
    let (m, err) = run(
        &db,
        vcx,
        r#"SELECT {"op":"get_item","target":"qa_products","args":{"key":{"sku":"A-1"}}}"#,
    );
    assert!(!err, "{m}");
    assert!(rows(&db, vcx).iter().flatten().any(|c| c.contains("Apple")));
    let (m, err) = run(&db, vcx, r#"SELECT {"op":"scan","target":"no_such_table"}"#);
    assert!(err, "a missing table is an error: {m}");
    let (m, _) = run(
        &db,
        vcx,
        r#"UPDATE {"op":"put_item","target":"qa_products","args":{"item":{"sku":"Z-9"}}}"#,
    );
    assert!(m.starts_with("Refused"), "{m}");
}

// ---- I10 pm.db in a request's scripts -------------------------------------------------------

fn pm_db_app(cx: &mut TestAppContext, tests: &str) -> super::Shown {
    let f = rigel_testkit::fixture::Fixture::start();
    let mut c = sqlite_collection();
    c.env("local", &[("base", &f.url())]);
    let rel = c.request("check", "GET", "/status/200", "", tests);
    let (app, vcx) = open_app(cx, &c.dir);
    select_env(&app, vcx, "local");
    let shown = super::send(&app, vcx, &rel);
    drop(f);
    shown
}

/// Desktop Send and Runs use the same `pm.db` backend as `rigel run` (`rigel-hubs`).
///
/// I10.1 pm.db.query with a bound parameter, pm.db.one, and pm.db.exec refused on a
/// read-only connection, from a request's tests.
#[gpui::test]
async fn qa_i10_pm_db_in_tests_passes(cx: &mut TestAppContext) {
    let shown = pm_db_app(
        cx,
        r#"
pm.test("pm.db.query binds parameters", async () => {
  const rows = await pm.db.query("shop", "SELECT name FROM products WHERE price > ? ORDER BY id", [5]);
  pm.expect(rows.map((r) => r.name)).to.eql(["Banana", "Cherry"]);
});
pm.test("pm.db.one", async () => {
  const r = await pm.db.one("shop", "SELECT COUNT(*) AS n FROM products");
  pm.expect(Number(r.n)).to.equal(3);
});
pm.test("read-only refuses writes", async () => {
  let refused = false;
  try { await pm.db.exec("shop", "DELETE FROM products"); } catch (e) { refused = true; }
  pm.expect(refused).to.equal(true);
});
"#,
    );
    let r = shown.response();
    assert_eq!(super::test_counts(r), (3, 0), "{:?}", r.tests);
}

/// I10.2 a wrong expectation and an unknown connection fail with their messages.
#[gpui::test]
async fn qa_i10_pm_db_in_tests_fails_correctly(cx: &mut TestAppContext) {
    let shown = pm_db_app(
        cx,
        r#"
pm.test("wrong count", async () => {
  const r = await pm.db.one("shop", "SELECT COUNT(*) AS n FROM products");
  pm.expect(Number(r.n)).to.equal(4);
});
pm.test("unknown connection", async () => {
  await pm.db.query("no-such-conn", "SELECT 1");
});
"#,
    );
    let r = shown.response();
    assert_eq!(super::test_counts(r), (0, 2), "{:?}", r.tests);
    let errs: Vec<String> = r.tests.iter().filter_map(|t| t.error.clone()).collect();
    assert!(
        errs.iter().any(|e| e.contains('4') || e.contains("equal")),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("no-such-conn")), "{errs:?}");
}

// ---- J7 pm.messages in a desktop send ------------------------------------------------------

const NATS_JS: &str = r#"
pm.test("publish and wait", async () => {
  await pm.messages.listen("nats:orders.>");
  await pm.messages.publish({ source: "nats:orders.new", value: { id: 7 } });
  const m = await pm.messages.waitFor(
    { source: "nats:orders.>", match: { json: { path: "$.id", value: 7 } } },
    { timeout: 3000 }
  );
  pm.expect(m.json.id).to.equal(7);
});
"#;

fn pm_messages_app(cx: &mut TestAppContext, env: &str, tests: &str) -> super::Shown {
    let f = rigel_testkit::fixture::Fixture::start();
    let nats = rigel_testkit::nats::FakeNats::start();
    let mut c = Collection::new();
    c.file("rigel.toml", "name = \"QA messages\"\nformat = 1\n");
    c.file(
        "connections/messaging/nats.toml",
        format!("kind = \"nats\"\nurl = \"nats://{}\"\n", nats.addr()),
    );
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    c.env(env, &[("base", &f.url())]);
    let rel = c.request("check", "GET", "/status/200", "", tests);
    let (app, vcx) = open_app(cx, &c.dir);
    select_env(&app, vcx, env);
    let shown = super::send(&app, vcx, &rel);
    drop((f, nats));
    shown
}

/// J7.1 `pm.messages` in a request's tests, sent from the desktop: the same backend as
/// `rigel run` (listen, publish, waitFor on NATS).
#[gpui::test]
async fn qa_j7_pm_messages_in_desktop_send_passes(cx: &mut TestAppContext) {
    let shown = pm_messages_app(cx, "local", NATS_JS);
    let r = shown.response();
    assert_eq!(super::test_counts(r), (1, 0), "{:?}", r.tests);
}
