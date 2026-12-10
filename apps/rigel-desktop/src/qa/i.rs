//! QA cases, suite I (connections, ADR 0038; see `docs/qa/cases/I.md`): the connection
//! editor (one set of values, `{{variables}}` for what differs per environment), the
//! Connections section of the sidebar with its tests, and production read-only. SQLite files
//! only (no servers).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::panels::database::DatabaseView;
use crate::panels::host::Tool;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "I1.7",
            "Connection editor: one set of values, no environment tabs, Save",
            i1_7
        ),
        (
            "I1.8",
            "Production is read-only, then confirms by typing the name",
            i1_8
        ),
        (
            "I1.10",
            "Storage connection in the shared editor: edit and Save keeps the other keys",
            i1_10
        ),
        (
            "I11.11",
            "Connections sidebar: Test a row, Test all, groups fold, the environment switch tests again",
            i11_11
        ),
    ]
}

/// I1.10: a storage connection (Connections sidebar, Edit) opens in the same editor as
/// databases: one set of values; a save keeps the keys the form does not show.
async fn i1_10(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if setup(q).is_none() {
        return;
    }
    let dir = q.collection().join("connections/storage");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("files.toml");
    if std::fs::write(
        &file,
        "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\nregion = \"us-east-1\"\n\
         bucket = \"uploads\"\nsecret_key_var = \"FILES_SECRET\"\n",
    )
    .is_err()
    {
        q.fail("cannot write storage/files.toml");
        return;
    }
    q.open_collection(cx).await;
    q.act(cx, |v, _, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    let ok = q
        .wait(cx, "the Connections section", 10, |v, cx| {
            !v.tools.conns.read(cx).loading() && v.tools.conns.read(cx).find("files").is_some()
        })
        .await;
    if !ok {
        return;
    }
    let Some(ri) = q
        .read(cx, |v, cx| v.tools.conns.read(cx).find("files"))
        .flatten()
    else {
        q.fail("files is not in the Connections section");
        return;
    };
    q.click(cx, &format!("conn-edit-{ri}")).await;
    let tabs = q.shown(cx, "conn-env-tab-prod").await || q.shown(cx, "conn-env-tab-add").await;
    q.check("the editor has no environment tabs", !tabs);
    q.shot(cx, "storage-form").await;
    q.fill_nth(cx, "conn-form", 0, "http://minio.{{region}}:9000")
        .await;
    q.click(cx, "conn-form-save").await;
    let f2 = file.clone();
    q.wait(cx, "the file saved", 10, move |_, _| {
        std::fs::read_to_string(&f2).is_ok_and(|t| t.contains("{{region}}"))
    })
    .await;
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    q.check("no environment section is written", !text.contains("[env"));
    q.check(
        "the keys the form does not show are kept",
        text.contains("bucket = \"uploads\"") && text.contains("secret_key_var = \"FILES_SECRET\""),
    );
}

/// A SQLite file in `dir` with table `who` holding one row, `label`.
fn sqlite_with(dir: &Path, file: &str, label: &str) -> Result<PathBuf, String> {
    let path = dir.join(file);
    let _ = std::fs::remove_file(&path);
    let ctx = crate::panels::database::conn::DbContext {
        root: dir.to_path_buf(),
        trusted: true,
        ..Default::default()
    };
    let cfg = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        path.display()
    ))
    .map_err(|e| e.to_string())?;
    crate::exec::runtime().block_on(async {
        let db = crate::panels::database::conn::open(
            &ctx,
            &cfg,
            true,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .map_err(|e| e.to_string())?;
        db.execute("CREATE TABLE who (name TEXT)", &[])
            .await
            .map_err(|e| e.to_string())?;
        db.execute(&format!("INSERT INTO who VALUES ('{label}')"), &[])
            .await
            .map_err(|e| e.to_string())?;
        db.close().await.map_err(|e| e.to_string())
    })?;
    Ok(path)
}

/// The collection copy gets environments `prod` (red) and `staging`, and two SQLite files.
fn setup(q: &mut Qa) -> Option<(PathBuf, PathBuf)> {
    let root = q.collection();
    let env = root.join("environments");
    let _ = std::fs::create_dir_all(&env);
    let w1 = std::fs::write(env.join("prod.toml"), "name = \"prod\"\ncolor = \"red\"\n");
    let w2 = std::fs::write(env.join("staging.toml"), "name = \"staging\"\n");
    if w1.is_err() || w2.is_err() {
        q.fail("cannot write the environments");
        return None;
    }
    let dir = q.scratch();
    match (
        sqlite_with(&dir, "local.sqlite", "local-row"),
        sqlite_with(&dir, "prod.sqlite", "prod-row"),
    ) {
        (Ok(a), Ok(b)) => Some((a, b)),
        (Err(e), _) | (_, Err(e)) => {
            q.fail(format!("seeding SQLite: {e}"));
            None
        }
    }
}

/// `databases/orders.toml`: the `local` SQLite file.
fn write_orders(q: &mut Qa, local: &Path) {
    let text = format!("kind = \"sqlite\"\ndatabase = '{}'\n", local.display());
    let dir = q.collection().join("connections/databases");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::write(dir.join("orders.toml"), text).is_err() {
        q.fail("cannot write databases/orders.toml");
    }
}

fn db(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<gpui::Entity<DatabaseView>> {
    q.read(cx, |v, _| v.tools.database.clone())
}

/// Read the Database view.
fn read_db<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&DatabaseView) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| f(v.tools.database.read(cx)))
}

/// Open the Database window with its shortcut.
async fn open_db(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.key(cx, "cmd-alt-d");
    let ok = q
        .wait(cx, "the Database window", 5, |v, _| {
            v.tools.open == Some(Tool::Database)
        })
        .await;
    sleep(cx, 300).await;
    ok
}

/// Type `text` into the form's field `field`.
async fn fill(q: &mut Qa, cx: &mut AsyncWindowContext, field: &str, text: &str) -> bool {
    let input = read_db(q, cx, |d| d.qa_input(field)).flatten();
    q.fill(cx, input, text).await
}

/// Query `sql` on `conn` by clicking Run; waits until it finished or asks to confirm.
async fn run(q: &mut Qa, cx: &mut AsyncWindowContext, conn: &str, sql: &str) {
    let (c, s) = (conn.to_owned(), sql.to_owned());
    if let Some(d) = db(q, cx) {
        let _ = cx.update(|_, app| d.update(app, |v, cx| v.qa_prepare(&c, &s, cx)));
    }
    sleep(cx, 150).await;
    q.click(cx, "db-run").await;
    q.wait(cx, "the query", 15, |v, cx| {
        let d = v.tools.database.read(cx);
        d.qa_confirming()
            || (!d.qa_running()
                && d.qa_status().is_some_and(|(m, _)| {
                    !m.ends_with('…') && !m.starts_with("Running") && !m.starts_with("Connecting")
                }))
    })
    .await;
}

fn status(q: &mut Qa, cx: &mut AsyncWindowContext) -> (String, bool) {
    read_db(q, cx, |d| d.qa_status())
        .flatten()
        .unwrap_or_default()
}

fn rows(q: &mut Qa, cx: &mut AsyncWindowContext) -> Vec<String> {
    read_db(q, cx, |d| d.qa_rows()).unwrap_or_default()
}

/// I1.7: New connection: one set of values and no environment tabs; Save writes one file.
async fn i1_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    q.open_collection(cx).await;
    if !open_db(q, cx).await || !q.click(cx, "db-new").await {
        return;
    }
    let ix = crate::panels::database::model::KINDS
        .iter()
        .position(|(k, _, _)| *k == "sqlite")
        .unwrap_or_default();
    q.click(cx, &format!("db-kind-{ix}")).await;
    fill(q, cx, "Name", "orders").await;
    fill(q, cx, "File", &local.to_string_lossy()).await;
    q.shot(cx, "form").await;
    let tabs = q.shown(cx, "db-env-tab-default").await || q.shown(cx, "db-env-tab-prod").await;
    q.check("the form has no environment tabs", !tabs);
    q.click(cx, "db-form-save").await;
    let file = q.collection().join("connections/databases/orders.toml");
    let f2 = file.clone();
    q.wait(cx, "connections/databases/orders.toml", 5, move |_, _| {
        f2.exists()
    })
    .await;
    match rigel_db::load_connection(&crate::project_ui::conns(&q.collection()), "orders") {
        Ok(cfg) => {
            q.eq(
                "database",
                cfg.database,
                Some(local.to_string_lossy().into_owned()),
            );
        }
        Err(e) => {
            q.fail(format!("the saved file: {e}"));
        }
    }
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    q.check("no environment section is written", !text.contains("[env"));
    q.shot(cx, "saved").await;
}

/// I1.8: in production a write is refused until writes are allowed, then asks for the typed
/// name.
async fn i1_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    write_orders(q, &local);
    q.open_collection(cx).await;
    q.pick_env(cx, "prod").await;
    if !open_db(q, cx).await {
        return;
    }
    q.wait(cx, "orders listed", 5, |v, cx| {
        v.tools
            .database
            .read(cx)
            .qa_connections()
            .contains(&"orders".to_owned())
    })
    .await;
    run(q, cx, "orders", "SELECT name FROM who").await;
    let r = rows(q, cx).join("\n");
    q.contains("a read works in prod", &r, "local-row");
    run(q, cx, "orders", "DELETE FROM who").await;
    let (m, _) = status(q, cx);
    q.check(
        format!("production starts read-only ({m})"),
        m.starts_with("Refused"),
    );
    q.shot(cx, "prod-read-only").await;
    q.click(cx, "db-writes").await;
    let on = read_db(q, cx, |d| d.qa_status())
        .flatten()
        .is_some_and(|(m, _)| m.starts_with("Writes: on"));
    q.check("Writes allowed for the session", on);
    run(q, cx, "orders", "DELETE FROM who").await;
    let asks = read_db(q, cx, |d| d.qa_confirming()).unwrap_or(false);
    q.check("a production write asks for the name", asks);
    q.shot(cx, "confirm").await;
    q.type_into(cx, "db-confirm-input", "orders").await;
    q.click(cx, "db-confirm-run").await;
    q.wait(cx, "the confirmed write", 10, |v, cx| {
        let d = v.tools.database.read(cx);
        !d.qa_confirming() && !d.qa_running()
    })
    .await;
    run(q, cx, "orders", "SELECT name FROM who").await;
    let n = rows(q, cx).len();
    q.eq("rows left", n, 0);
    q.shot(cx, "prod-written").await;
}

/// I11.11: the Connections section of the sidebar: Test a row (the dot and its tooltip text),
/// Test all, a group folds, and switching the environment tests every connection again.
async fn i11_11(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    write_orders(q, &local);
    q.open_collection(cx).await;
    q.act(cx, |v, _, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    let ok = q
        .wait(cx, "the list", 10, |v, cx| {
            !v.tools.conns.read(cx).loading() && v.tools.conns.read(cx).find("orders").is_some()
        })
        .await;
    if !ok {
        return;
    }
    q.shot(cx, "list").await;
    let Some(ri) = q
        .read(cx, |v, cx| v.tools.conns.read(cx).find("orders"))
        .flatten()
    else {
        q.fail("orders is not listed");
        return;
    };
    q.click(cx, &format!("conn-test-{ri}")).await;
    q.wait(cx, "the result", 15, move |v, cx| {
        v.tools
            .conns
            .read(cx)
            .outcome(ri)
            .is_some_and(|o| !matches!(o, crate::panels::conn_window::probe::Outcome::Running))
    })
    .await;
    let text = q
        .read(cx, move |v, cx| {
            v.tools.conns.read(cx).outcome(ri).map(|o| o.text())
        })
        .flatten()
        .unwrap_or_default();
    q.contains("orders connects", &text, "✓ Connected in");
    q.shot(cx, "tested").await;
    q.click(cx, "conn-test-all").await;
    q.wait(cx, "Test all", 30, |v, cx| !v.tools.conns.read(cx).busy())
        .await;
    q.click(cx, "conn-group-db").await;
    let folded = q
        .read(cx, |v, cx| {
            v.tools
                .conns
                .read(cx)
                .is_collapsed(crate::panels::conn_window::groups::Group::Databases)
        })
        .unwrap_or(false);
    q.check("the Databases group folds", folded);
    q.shot(cx, "folded").await;
    q.click(cx, "conn-group-db").await;
    q.pick_env(cx, "prod").await;
    let again = q
        .wait(
            cx,
            "the environment switch tests again",
            30,
            move |v, cx| {
                let w = v.tools.conns.read(cx);
                !w.busy() && w.outcome(ri).is_some()
            },
        )
        .await;
    q.check("every connection is tested again", again);
    q.shot(cx, "env-switched").await;
}
