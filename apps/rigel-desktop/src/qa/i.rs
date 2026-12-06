//! QA cases, suite I (connections v2, ADR 0027; see `docs/qa/cases/I.md`): the connection
//! editor's Default and environment tabs, the title-bar environment switch, an environment
//! a connection isn't set up for, production read-only. SQLite files only (no servers).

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
            "Connection editor: Default and a production tab, Save",
            i1_7
        ),
        (
            "I1.8",
            "Environment switch picks the values; production is read-only, then confirms",
            i1_8
        ),
        (
            "I1.9",
            "Not set up for the environment: message, Add values, Pick another",
            i1_9
        ),
        (
            "I1.10",
            "Storage connection in the shared editor: Default, prod and a new environment",
            i1_10
        ),
        (
            "I11.11",
            "Connections grid: Test a cell, Test all, Test every environment",
            i11_11
        ),
    ]
}

/// I1.10: a storage connection (Integrations) opens in the same editor as databases:
/// Default values, a production tab with its override, and values typed on another
/// environment's tab are saved under `[env.<name>]` only.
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
         bucket = \"uploads\"\nsecret_key_var = \"FILES_SECRET\"\n\n[env.prod]\n\
         endpoint = \"https://s3.prod.example\"\n",
    )
    .is_err()
    {
        q.fail("cannot write storage/files.toml");
        return;
    }
    q.open_collection(cx).await;
    q.click(cx, "sb-settings").await;
    let ok = q
        .wait(cx, "the settings sheet", 10, |v, _| {
            v.tools.qa_coll_settings().is_some()
        })
        .await;
    if !ok {
        return;
    }
    let titles = q
        .read(cx, |v, cx| {
            v.tools.qa_coll_settings().map(|s| s.read(cx).tab_titles())
        })
        .flatten()
        .unwrap_or_default();
    let Some(ix) = titles.iter().position(|t| *t == "Integrations") else {
        q.fail(format!("no Integrations tab in {titles:?}"));
        return;
    };
    q.click(cx, &format!("cs-tab-{ix}")).await;
    q.click(cx, "int-edit-form").await;
    let tabs = q.shown(cx, "conn-env-tab-prod").await && q.shown(cx, "conn-env-tab-add").await;
    q.check(
        "the editor has Default, environment and + environment tabs",
        tabs,
    );
    q.shot(cx, "storage-default").await;
    q.click(cx, "conn-env-tab-prod").await;
    let prod = q.shown(cx, "conn-env-note").await && q.shown(cx, "conn-reset-Addr").await;
    q.check("prod shows its override with Reset to default", prod);
    q.shot(cx, "storage-prod").await;
    q.click(cx, "conn-env-tab-staging").await;
    q.fill_nth(cx, "conn-form", 0, "http://minio.staging:9000")
        .await;
    q.shot(cx, "storage-staging").await;
    q.click(cx, "conn-form-save").await;
    let f2 = file.clone();
    q.wait(cx, "the staging section saved", 10, move |_, _| {
        std::fs::read_to_string(&f2).is_ok_and(|t| t.contains("[env.staging]"))
    })
    .await;
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let t: toml::Table = text.parse().unwrap_or_default();
    let section = |env: &str| {
        rigel_model::connection::env_section(&t, env)
            .and_then(|s| s.get("endpoint"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    q.eq(
        "staging has its own endpoint",
        section("staging"),
        Some("http://minio.staging:9000".to_owned()),
    );
    q.eq(
        "prod keeps its endpoint",
        section("prod"),
        Some("https://s3.prod.example".to_owned()),
    );
    q.check(
        "Default and the keys the form does not show are kept",
        text.contains("endpoint = \"http://localhost:9000\"")
            && text.contains("bucket = \"uploads\"")
            && text.contains("secret_key_var = \"FILES_SECRET\""),
    );
}

/// I11.11: the Connections grid of the open collection: Test in a cell, Test all (the
/// active environment's column), Test every environment; a cell the connection isn't set
/// up for shows "— not set up".
async fn i11_11(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, prod)) = setup(q) else {
        return;
    };
    write_orders(q, &local, &prod);
    let dir = q.collection().join("connections/databases");
    if std::fs::write(
        dir.join("staging-only.toml"),
        "kind = \"postgres\"\n\n[env.staging]\nhost = \"stage-db\"\n",
    )
    .is_err()
    {
        q.fail("cannot write databases/staging-only.toml");
        return;
    }
    q.open_collection(cx).await;
    q.act(cx, |v, w, cx| v.toggle_tool(Tool::Connections, w, cx));
    let ok = q
        .wait(cx, "the grid", 10, |v, cx| {
            v.tools.open == Some(Tool::Connections) && !v.tools.conns.read(cx).loading()
        })
        .await;
    if !ok {
        return;
    }
    let find = |q: &mut Qa, cx: &mut AsyncWindowContext, name: &str, env: &str| {
        let (n, e) = (name.to_owned(), env.to_owned());
        q.read(cx, move |v, cx| {
            let w = v.tools.conns.read(cx);
            w.find(&n).zip(w.env_col(&e))
        })
        .flatten()
    };
    let cols = q
        .read(cx, |v, cx| {
            v.tools
                .conns
                .read(cx)
                .grid()
                .envs
                .iter()
                .map(|e| e.name.clone().unwrap_or_default())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    q.eq(
        "columns, the active environment first",
        cols,
        vec!["local".to_owned(), "prod".to_owned(), "staging".to_owned()],
    );
    q.shot(cx, "grid").await;
    let Some((ri, ci)) = find(q, cx, "orders", "prod") else {
        q.fail("orders/prod is not in the grid");
        return;
    };
    q.click(cx, &format!("conn-test-{ri}-{ci}")).await;
    q.wait(cx, "the cell's result", 15, move |v, cx| {
        v.tools
            .conns
            .read(cx)
            .outcome(ri, ci)
            .is_some_and(|o| !matches!(o, crate::panels::conn_window::probe::Outcome::Running))
    })
    .await;
    let text = q
        .read(cx, move |v, cx| {
            v.tools.conns.read(cx).outcome(ri, ci).map(|o| o.text())
        })
        .flatten()
        .unwrap_or_default();
    q.contains("orders connects in prod", &text, "✓ Connected in");
    q.shot(cx, "cell-tested").await;
    if let Some((r2, c2)) = find(q, cx, "staging-only", "local") {
        let drawn = q.shown(cx, &format!("conn-cell-{r2}-{c2}")).await;
        q.check("the not-set-up cell is drawn", drawn);
        let test = q.shown(cx, &format!("conn-test-{r2}-{c2}")).await;
        q.check("a not-set-up cell has no Test", !test);
    }
    q.click(cx, "conn-test-all").await;
    q.wait(cx, "Test all", 30, |v, cx| !v.tools.conns.read(cx).busy())
        .await;
    q.shot(cx, "test-all").await;
    q.click(cx, "conn-test-every").await;
    q.wait(cx, "Test every environment", 30, |v, cx| {
        !v.tools.conns.read(cx).busy()
    })
    .await;
    let summary = q
        .read(cx, |v, cx| v.tools.conns.read(cx).summary_text())
        .unwrap_or_default();
    q.note(summary);
    q.shot(cx, "test-every").await;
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

/// `databases/orders.toml`: Default file `local`, `[env.prod]` file `prod`.
fn write_orders(q: &mut Qa, local: &Path, prod: &Path) {
    let text = format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n\n[env.prod]\ndatabase = '{}'\n",
        local.display(),
        prod.display()
    );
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

/// I1.7: New connection, Default values, a production tab with its own file, Save.
async fn i1_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, prod)) = setup(q) else {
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
    q.shot(cx, "default-tab").await;
    for key in ["db-env-tab-default", "db-env-tab-local", "db-env-tab-prod"] {
        let shown = q.shown(cx, key).await;
        q.check(format!("tab {key} is shown"), shown);
    }
    q.click(cx, "db-env-tab-prod").await;
    let tab = read_db(q, cx, |d| d.qa_form_tab()).flatten().flatten();
    q.eq("the prod tab is shown", tab, Some("prod".to_owned()));
    let note = q.shown(cx, "db-env-note").await;
    q.check("the production note is shown", note);
    fill(q, cx, "File", &prod.to_string_lossy()).await;
    let reset = q.shown(cx, "db-reset-File").await;
    q.check("File is overridden (Reset to default shown)", reset);
    q.shot(cx, "prod-tab").await;
    q.click(cx, "db-form-save").await;
    let file = q.collection().join("connections/databases/orders.toml");
    let f2 = file.clone();
    q.wait(cx, "connections/databases/orders.toml", 5, move |_, _| {
        f2.exists()
    })
    .await;
    match rigel_db::load_connection(&crate::project_ui::conns(&q.collection()), "orders") {
        Ok(cfg) => {
            let want = prod.to_string_lossy().into_owned();
            q.eq(
                "[env.prod] database",
                cfg.env
                    .get("prod")
                    .and_then(|t| t.get("database"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                Some(want),
            );
            q.eq(
                "Default database",
                cfg.database,
                Some(local.to_string_lossy().into_owned()),
            );
            q.check("local inherits Default", !cfg.env.contains_key("local"));
        }
        Err(e) => q.fail(format!("the saved file: {e}")),
    }
    q.shot(cx, "saved").await;
}

/// I1.8: the same connection gives the Default file in `local` and prod's in `prod`; in
/// production a write is refused until writes are allowed, then asks for the typed name.
async fn i1_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, prod)) = setup(q) else {
        return;
    };
    write_orders(q, &local, &prod);
    q.open_collection(cx).await;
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
    q.contains("local uses the Default file", &r, "local-row");
    q.shot(cx, "local").await;

    // Close the window (it covers the title bar), switch, open it again.
    q.key(cx, "cmd-alt-d");
    q.wait(cx, "the Database window closed", 5, |v, _| {
        v.tools.open.is_none()
    })
    .await;
    q.pick_env(cx, "prod").await;
    if !open_db(q, cx).await {
        return;
    }
    run(q, cx, "orders", "SELECT name FROM who").await;
    let r = rows(q, cx).join("\n");
    q.contains("prod uses its own file", &r, "prod-row");
    q.shot(cx, "prod").await;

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
        .is_some_and(|(m, _)| m.starts_with("Writes allowed"));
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
    q.eq("rows left in prod", n, 0);
    q.shot(cx, "prod-written").await;
}

/// I1.9: an item whose connection has no values for `staging`: Send says so (never
/// another environment's values) with Add staging values and Pick another connection.
async fn i1_9(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    let dir = q.collection().join("connections/databases");
    let _ = std::fs::create_dir_all(&dir);
    let text = format!(
        "kind = \"sqlite\"\n\n[env.local]\ndatabase = '{}'\n",
        local.display()
    );
    if std::fs::write(dir.join("orders.toml"), text).is_err() {
        q.fail("cannot write databases/orders.toml");
        return;
    }
    let mut r = rigel_model::Request::new("orders query", "GET", "");
    r.kind = rigel_model::RequestKind::Db;
    r.db = Some(rigel_model::DbSpec {
        connection: "orders".into(),
        sql: "SELECT name FROM who".into(),
        params: Vec::new(),
    });
    let rel = "zz-orders-query.req.toml";
    if rigel_model::fs::save_request(&q.collection().join(rel), &r).is_err() {
        q.fail("cannot write the item");
        return;
    }
    q.open_collection(cx).await;
    q.pick_env(cx, "staging").await;
    if !q.open(cx, rel).await {
        return;
    }
    sleep(cx, 300).await;
    q.click(cx, "send").await;
    sleep(cx, 300).await;
    let notice = q
        .read(cx, |v, cx| {
            let p = v.active_proto()?;
            match &p.view {
                crate::panels::protocols::tab::ProtoView::Db(d) => d.read(cx).qa_notice(),
                _ => None,
            }
        })
        .flatten()
        .unwrap_or_default();
    q.eq(
        "the message",
        notice.as_str(),
        "`orders` isn't set up for staging",
    );
    for key in ["dbtab-missing", "dbtab-add-env-values", "dbtab-pick-other"] {
        let shown = q.shown(cx, key).await;
        q.check(format!("{key} is shown"), shown);
    }
    q.shot(cx, "not-set-up").await;
    q.click(cx, "dbtab-add-env-values").await;
    let ok = q
        .wait(cx, "the editor on the staging tab", 5, |v, cx| {
            v.active_proto().is_some_and(|p| match &p.view {
                crate::panels::protocols::tab::ProtoView::Db(d) => {
                    d.read(cx).qa_form_tab() == Some(Some("staging".into()))
                }
                _ => false,
            })
        })
        .await;
    q.check("Add staging values opens the editor on staging", ok);
    q.shot(cx, "add-values").await;
}
