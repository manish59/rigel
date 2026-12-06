//! The Database window against SQLite: browse, query, read-only guard.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::TestAppContext;
use rigel_db::ConnectionConfig;

use super::{open_view, wait_until};
use crate::panels::database::DatabaseView;
use crate::panels::database::conn::{self, DbContext};

fn context(dir: &Path) -> DbContext {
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

async fn seed(ctx: &DbContext) {
    let cfg =
        ConnectionConfig::from_toml("kind = \"sqlite\"\ndatabase = \"{{db_file}}\"\n").unwrap();
    let db = conn::open(ctx, &cfg, true, false, Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();
    db.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL)",
        &[],
    )
    .await
    .unwrap();
    db.execute(
        "INSERT INTO users (id, email) VALUES (1,'ada@x.io'),(2,'grace@x.io')",
        &[],
    )
    .await
    .unwrap();
    db.close().await.unwrap();
}

fn opened(cx: &mut TestAppContext) -> (gpui::Entity<DatabaseView>, &mut gpui::VisualTestContext) {
    let dir = tempfile::tempdir().unwrap().keep();
    let ctx = context(&dir);
    crate::exec::runtime().block_on(seed(&ctx));
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(ctx, cx));
    wait_until(vcx, "connections", |c| {
        view.read_with(c, |v, _| !v.e2e_tree().is_empty())
    });
    view.update(vcx, |v, cx| v.e2e_connect("seed", cx));
    wait_until(vcx, "schema", |c| {
        view.read_with(c, |v, _| v.e2e_tree().iter().any(|l| l == "users"))
    });
    (view, vcx)
}

#[gpui::test]
async fn db_query_passes(cx: &mut TestAppContext) {
    let (view, vcx) = opened(cx);
    view.update(vcx, |v, cx| {
        v.e2e_run("SELECT id, email FROM users ORDER BY id", cx)
    });
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| v.e2e_rows().len() == 2 && !v.e2e_running())
    });
    let rows = view.read_with(vcx, |v, _| v.e2e_rows());
    assert!(rows[0].iter().any(|c| c.contains("ada@x.io")), "{rows:?}");
    assert!(rows[1].iter().any(|c| c.contains("grace@x.io")), "{rows:?}");
}

#[gpui::test]
async fn db_row_mismatch_fails_correctly(cx: &mut TestAppContext) {
    // A filter that matches nothing shows an empty grid, never the neighbouring rows.
    let (view, vcx) = opened(cx);
    view.update(vcx, |v, cx| {
        v.e2e_run(
            "SELECT id, email FROM users WHERE email = 'nobody@x.io'",
            cx,
        )
    });
    wait_until(vcx, "idle", |c| {
        view.read_with(c, |v, _| !v.e2e_running() && v.e2e_status().is_some())
    });
    assert!(view.read_with(vcx, |v, _| v.e2e_rows().is_empty()));
}

#[gpui::test]
async fn db_sql_error_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = opened(cx);
    view.update(vcx, |v, cx| v.e2e_run("SELECT * FROM no_such_table", cx));
    wait_until(vcx, "error", |c| {
        view.read_with(c, |v, _| v.e2e_status().is_some_and(|(_, err)| err))
    });
    let (m, _) = view.read_with(vcx, |v, _| v.e2e_status().unwrap());
    assert!(m.to_lowercase().contains("no such table"), "{m}");
}

#[gpui::test]
async fn db_read_only_guard_passes(cx: &mut TestAppContext) {
    let (view, vcx) = opened(cx);
    view.update(vcx, |v, cx| v.e2e_run("SELECT count(*) FROM users", cx));
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| v.e2e_rows().len() == 1 && !v.e2e_running())
    });
}

#[gpui::test]
async fn db_read_only_guard_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = opened(cx);
    view.update(vcx, |v, cx| v.e2e_run("DELETE FROM users", cx));
    let (m, _) = view.read_with(vcx, |v, _| v.e2e_status().unwrap());
    assert!(m.starts_with("Refused"), "{m}");
    view.update(vcx, |v, cx| v.e2e_run("SELECT id FROM users", cx));
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| v.e2e_rows().len() == 2 && !v.e2e_running())
    });
}

/// A production confirmation covers one run only: a second write started while the
/// confirmed one is still in flight asks again instead of riding on the first confirmation.
#[gpui::test]
async fn db_production_confirmation_is_one_shot(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap().keep();
    let mut ctx = context(&dir);
    std::fs::write(
        dir.join("connections/databases/seed.toml"),
        "kind = \"sqlite\"\ndatabase = \"{{db_file}}\"\nallow_writes = true\n",
    )
    .unwrap();
    crate::exec::runtime().block_on(seed(&ctx));
    ctx.production = true;
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(ctx, cx));
    wait_until(vcx, "connections", |c| {
        view.read_with(c, |v, _| !v.e2e_tree().is_empty())
    });
    view.update(vcx, |v, cx| v.e2e_connect("seed", cx));
    wait_until(vcx, "schema", |c| {
        view.read_with(c, |v, _| v.e2e_tree().iter().any(|l| l == "users"))
    });

    view.update(vcx, |v, cx| v.e2e_run("DELETE FROM users WHERE id = 1", cx));
    assert!(
        view.read_with(vcx, |v, _| v.e2e_confirming()),
        "production write asks first"
    );
    view.update(vcx, |v, cx| {
        v.e2e_confirm("seed", cx);
        assert!(!v.e2e_confirming());
        // Before the confirmed run reports back, start another write.
        v.e2e_run("DELETE FROM users WHERE id = 2", cx);
        assert!(v.e2e_confirming(), "the second write must ask again");
    });
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.e2e_run("SELECT id FROM users", cx));
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| !v.e2e_running() && v.e2e_status().is_some())
    });
    let rows = view.read_with(vcx, |v, _| v.e2e_rows());
    assert!(
        rows.iter().any(|r| r.iter().any(|c| c.contains('2'))),
        "row 2 was not deleted without confirmation: {rows:?}"
    );
}
