//! View-model tests against a real SQLite file, plus a gpui test that opens the window.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::TestAppContext;
use rigel_db::{ConnectionConfig, Database, DbValue};

use super::DatabaseView;
use super::conn::{self, DbContext, Msg};
use super::model::{self, Grid, SchemaState};

/// A collection with `databases/seed.toml` pointing at a seeded SQLite file.
pub(super) fn collection(dir: &Path) -> DbContext {
    let db_file = dir.join("seed.sqlite");
    std::fs::create_dir_all(dir.join("connections/databases")).unwrap();
    std::fs::write(
        dir.join("connections/databases/seed.toml"),
        "kind = \"sqlite\"\ndatabase = \"{{db_file}}\"\n",
    )
    .unwrap();
    let mut scopes = rigel_script::VariableScopes::default();
    scopes
        .environment
        .insert("db_file".into(), db_file.to_string_lossy().into_owned());
    DbContext {
        root: dir.to_path_buf(),
        scopes,
        env_name: Some("local".into()),
        production: false,
        trusted: true,
    }
}

fn config() -> ConnectionConfig {
    ConnectionConfig::from_toml("kind = \"sqlite\"\ndatabase = \"{{db_file}}\"\n").unwrap()
}

pub(super) async fn seed(ctx: &DbContext) {
    let db = conn::open(
        ctx,
        &config(),
        true,
        false,
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();
    db.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, nickname TEXT)",
        &[],
    )
    .await
    .unwrap();
    db.execute("CREATE INDEX users_email ON users(email)", &[])
        .await
        .unwrap();
    db.execute(
        "INSERT INTO users (id, email, nickname) VALUES (1,'ada@x.io','ada'),(2,'grace@x.io',NULL)",
        &[],
    )
    .await
    .unwrap();
    db.close().await.unwrap();
}

async fn collect(db: Arc<Database>, stmts: &[&str], max_rows: Option<usize>) -> Vec<Msg> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let stmts = stmts
        .iter()
        .map(|s| ((*s).to_owned(), Vec::new()))
        .collect();
    conn::run_statements(db, "sqlite".into(), stmts, max_rows, tx).await;
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        out.push(m);
    }
    out
}

fn apply(grid: &mut Grid, msgs: Vec<Msg>) {
    for m in msgs {
        match m {
            Msg::Columns(c) => {
                if grid.columns.is_empty() {
                    *grid = Grid::begin(c);
                }
            }
            Msg::Rows(r) => grid.push_batch(r),
            Msg::Done { truncated, ms } => {
                grid.truncated = truncated;
                grid.elapsed_ms = ms;
            }
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn loads_connections_schema_and_runs_queries() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = collection(dir.path());
    seed(&ctx).await;

    // Tree loading: the connection comes from databases/, the schema from the driver.
    let conns = rigel_db::list_connections(&crate::project_ui::conns(dir.path())).unwrap();
    assert_eq!(conns[0].0, "seed");
    let db = Arc::new(
        conn::open(
            &ctx,
            &conns[0].1,
            false,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap(),
    );
    let info = db.schema().await.unwrap();
    let mut states = std::collections::HashMap::new();
    states.insert("seed".to_owned(), SchemaState::Ready(info.clone()));
    let mut open = std::collections::HashSet::new();
    open.insert(model::conn_key("seed"));
    open.insert(model::schema_key("seed", "main"));
    open.insert(model::table_key("seed", "main", "users"));
    let rows = model::flatten(&[("seed".into(), "sqlite".into())], &open, &states);
    assert!(rows.iter().any(|r| r.label == "users"));
    assert!(
        rows.iter()
            .any(|r| r.label == "email" && r.detail.contains("TEXT"))
    );
    assert!(rows.iter().any(|r| r.label == "users_email"));

    // Completion from the loaded schema.
    let t = "SELECT ni FROM users";
    let c = model::candidates(t, 9, Some(&info), 5);
    assert_eq!(c[0].label, "nickname");

    // Run and grid.
    let mut grid = Grid::default();
    apply(
        &mut grid,
        collect(db.clone(), &["SELECT * FROM users ORDER BY id"], None).await,
    );
    assert_eq!(grid.rows.len(), 2);
    assert_eq!(grid.rows[1][2], DbValue::Null);
    assert_eq!(grid.cell_label(1, 2).as_deref(), Some("NULL"));
    assert!(grid.to_csv().contains("2,grace@x.io,"));
}

#[tokio::test(flavor = "multi_thread")]
async fn grid_pages_100k_rows_and_load_more() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = collection(dir.path());
    seed(&ctx).await;
    let db = Arc::new(
        conn::open(
            &ctx,
            &config(),
            false,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap(),
    );
    let sql = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 100000) \
               SELECT i, 'row ' || i AS label FROM n";
    // Cap of 25k: the result is cut and marked, rows arrive in batches.
    let msgs = collect(db.clone(), &[sql], Some(25_000)).await;
    let batches = msgs.iter().filter(|m| matches!(m, Msg::Rows(_))).count();
    assert!(batches >= 20, "streamed in batches, got {batches}");
    let mut grid = Grid::default();
    apply(&mut grid, msgs);
    assert_eq!(grid.rows.len(), 25_000);
    assert!(grid.truncated);

    // Load more: re-run with a larger cap, rows already held are dropped.
    grid.begin_extend();
    let msgs = collect(db.clone(), &[sql], Some(100_001)).await;
    for m in msgs {
        match m {
            Msg::Rows(r) => grid.push_batch(r),
            Msg::Done { truncated, .. } => grid.truncated = truncated,
            _ => {}
        }
    }
    assert_eq!(grid.rows.len(), 100_000);
    assert!(!grid.truncated);
    assert_eq!(grid.rows[99_999][0], DbValue::Int(100_000));
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_statement_and_write_guard_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = collection(dir.path());
    seed(&ctx).await;
    // Read-only session: the UI guard refuses before anything is sent...
    let script = "SELECT 1; UPDATE users SET nickname='x'";
    let stmts: Vec<String> = model::split_statements(script)
        .into_iter()
        .map(|s| s.text)
        .collect();
    assert_eq!(stmts.len(), 2);
    assert!(matches!(
        model::guard(&stmts, "sqlite", false, false, false),
        model::Guard::Refused(_)
    ));
    // ...and the library guard is a second line if it were skipped.
    let ro = Arc::new(
        conn::open(
            &ctx,
            &config(),
            false,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap(),
    );
    let msgs = collect(ro, &["UPDATE users SET nickname='x'"], None).await;
    assert!(matches!(msgs.last(), Some(Msg::Error(e)) if e.contains("read-only")));

    // With writes allowed the statement runs and reports rows affected.
    let rw = Arc::new(
        conn::open(
            &ctx,
            &config(),
            true,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap(),
    );
    let msgs = collect(
        rw.clone(),
        &[
            "UPDATE users SET nickname='x'",
            "SELECT nickname FROM users",
        ],
        None,
    )
    .await;
    assert!(
        msgs.iter()
            .any(|m| matches!(m, Msg::Affected { rows: 2, .. }))
    );
    let mut grid = Grid::default();
    apply(&mut grid, msgs);
    assert_eq!(grid.rows.len(), 2);

    // Production: the library hook denies until the UI sets the confirmation.
    let flag = Arc::new(AtomicBool::new(false));
    let prod = Arc::new(
        conn::open(&ctx, &config(), true, true, flag.clone())
            .await
            .unwrap(),
    );
    let msgs = collect(prod.clone(), &["DELETE FROM users"], None).await;
    assert!(matches!(msgs.last(), Some(Msg::Error(e)) if e.contains("production")));
    flag.store(true, std::sync::atomic::Ordering::SeqCst);
    let msgs = collect(prod, &["DELETE FROM users"], None).await;
    assert!(
        msgs.iter()
            .any(|m| matches!(m, Msg::Affected { rows: 2, .. }))
    );
}

#[test]
fn production_rule() {
    assert!(rigel_model::env::is_production("Production", false));
    assert!(rigel_model::env::is_production("eu-prod", false));
    assert!(rigel_model::env::is_production("anything", true));
    assert!(!rigel_model::env::is_production("staging", false));
    assert!(!rigel_model::env::is_production("preprod", false));
    assert!(!rigel_model::env::is_production("non-prod", false));
}

#[gpui::test]
async fn window_opens_and_lists_connections(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = collection(dir.path());
    crate::exec::runtime().block_on(seed(&ctx));

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(ctx, cx));
    // The listing runs on the tokio runtime; wait for it.
    for _ in 0..200 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| !v.conns.is_empty()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    view.read_with(vcx, |v, _| {
        assert_eq!(v.conns.len(), 1);
        assert_eq!(v.tree.len(), 1);
        assert_eq!(v.tree[0].label, "seed");
    });

    // Click the connection: it connects, loads the schema and expands the tree.
    view.update(vcx, |v, cx| v.click_connection("seed", cx));
    for _ in 0..200 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| v.tree.iter().any(|r| r.label == "users")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    view.read_with(vcx, |v, _| {
        assert!(v.tree.iter().any(|r| r.label == "users"), "{:?}", v.tree);
    });

    // Run a query through the real flow.
    view.update(vcx, |v, cx| {
        v.editor.update(cx, |e, cx| {
            e.set_text("SELECT id, email FROM users ORDER BY id", cx)
        });
        v.run(true, cx);
    });
    for _ in 0..200 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| v.grid.rows.len() == 2 && v.running.is_none()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    view.read_with(vcx, |v, _| {
        assert_eq!(v.grid.rows.len(), 2);
        assert_eq!(v.sessions["seed"].history.len(), 1);
    });

    // A write is refused in the read-only session.
    view.update(vcx, |v, cx| {
        v.editor
            .update(cx, |e, cx| e.set_text("DELETE FROM users", cx));
        v.run(true, cx);
    });
    view.read_with(vcx, |v, _| {
        let (m, _) = v.status.clone().unwrap();
        assert!(m.starts_with("Refused"), "{m}");
    });
}

#[gpui::test]
async fn run_uses_the_selection_when_there_is_one(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(DatabaseView::new);
    let sql = "SELECT 1;\nSELECT 2;\nSELECT 3;";
    view.update(vcx, |v, cx| {
        v.editor.update(cx, |e, cx| {
            e.set_text(sql, cx);
            // Caret in the first statement: only that one runs.
            e.select_bytes(2..2, cx);
        });
        assert_eq!(v.statements(false, cx), ["SELECT 1"]);
        // Select the last two statements: both run, in order.
        v.editor
            .update(cx, |e, cx| e.select_bytes(10..sql.len(), cx));
        assert_eq!(v.statements(false, cx).len(), 2);
        assert!(v.statements(false, cx)[1].contains("SELECT 3"));
        // Run all ignores the selection.
        assert_eq!(v.statements(true, cx).len(), 3);
    });
}
