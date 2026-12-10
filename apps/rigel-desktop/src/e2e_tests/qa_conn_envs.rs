//! Connections v2 (ADR 0027) driven by clicks: one connection with Default values and
//! per-environment tabs; the title-bar environment picks the values; an environment without
//! values says so with "Add <env> values" / "Pick another connection"; production is
//! read-only until writes are allowed, then every write asks for the typed name; an
//! old-format connection saves back unchanged. Local only (SQLite files).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_model::{DbSpec, Request, RequestKind};

use super::qa_live::select_env;
use super::qa_ui::{click, palette, right_click, shown, type_into, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::database::DatabaseView;
use crate::panels::database::conn::{self, DbContext};
use crate::panels::database::model::KINDS;
use crate::panels::protocols::tab::ProtoView;

fn kind_chip(kind: &str) -> String {
    let ix = KINDS.iter().position(|(k, _, _)| *k == kind).unwrap();
    format!("db-kind-{ix}")
}

/// A SQLite file with table `who` holding one row: `label`.
fn sqlite_with(dir: &Path, file: &str, label: &str) -> PathBuf {
    let path = dir.join(file);
    let ctx = DbContext {
        root: dir.to_path_buf(),
        trusted: true,
        ..DbContext::default()
    };
    let cfg = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        path.display()
    ))
    .unwrap();
    crate::exec::runtime().block_on(async {
        let db = conn::open(&ctx, &cfg, true, false, Arc::new(AtomicBool::new(false)))
            .await
            .unwrap();
        db.execute("CREATE TABLE who (name TEXT)", &[])
            .await
            .unwrap();
        db.execute(&format!("INSERT INTO who VALUES ('{label}')"), &[])
            .await
            .unwrap();
        db.close().await.unwrap();
    });
    path
}

fn db_window(app: &Entity<AppView>, vcx: &mut VisualTestContext) -> Entity<DatabaseView> {
    palette(app, vcx, "Database: manage connections");
    let db = app.read_with(vcx, |v, _| v.tools.database.clone());
    vcx.run_until_parked();
    db
}

fn status(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> (String, bool) {
    db.read_with(vcx, |v, _| v.e2e_status()).unwrap_or_default()
}

fn listed(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) -> bool {
    db.read_with(vcx, |v, _| v.e2e_tree().iter().any(|l| l == name))
}

/// Click `name` in the tree and wait for "Connected to".
fn connect(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) {
    wait_until(vcx, "the tree row", |c| listed(db, c, name));
    click(vcx, &format!("db-tree-{name}"));
    wait_until(vcx, "connected", |c| {
        db.read_with(c, |v, _| {
            v.e2e_connected() || v.e2e_status().is_some_and(|(_, err)| err)
        })
    });
    let (m, err) = status(db, vcx);
    assert!(!err, "{m}");
}

/// Type `sql`, press Run; "confirm" when a production write asks first.
fn run(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, sql: &str) -> (String, bool) {
    type_into(vcx, "db-editor", sql);
    click(vcx, "db-run");
    if db.read_with(vcx, |v, _| v.e2e_confirming()) {
        return ("confirm".into(), false);
    }
    wait_until(vcx, "the query", |c| {
        db.read_with(c, |v, _| {
            !v.e2e_running()
                && v.e2e_status()
                    .is_some_and(|(m, _)| !m.ends_with('…') && !m.starts_with("Running"))
        })
    });
    status(db, vcx)
}

/// The grid as text, one line per row.
fn rows(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> Vec<String> {
    db.read_with(vcx, |v, _| v.e2e_rows())
        .into_iter()
        .map(|r| r.join(" "))
        .collect()
}

fn one_row(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, want: &str) {
    let r = rows(db, vcx);
    assert!(r.len() == 1 && r[0].contains(want), "{r:?}");
}

/// Connection v2: New → Default values + a production tab → Save; the title-bar
/// environment switch picks each environment's values; production refuses the write until
/// writes are allowed, then asks for the typed name.
#[gpui::test]
async fn qa_conn_v2_tabs_env_switch_and_production(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.env("dev", &[]);
    c.file(
        "environments/prod.toml",
        "name = \"prod\"\ncolor = \"red\"\n",
    );
    let dev = sqlite_with(&c.dir, "dev.sqlite", "dev-row");
    let prod = sqlite_with(&c.dir, "prod.sqlite", "prod-row");
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (app, vcx) = open_app(cx, &c.dir);
    select_env(&app, vcx, "dev");
    let db = db_window(&app, vcx);

    // New connection: Default file, then the prod tab overrides it.
    click(vcx, "db-new");
    visible(vcx, "db-form-save");
    click(vcx, &kind_chip("sqlite"));
    type_into(vcx, "db-field-Name", "orders");
    type_into(vcx, "db-field-File", &dev.to_string_lossy());
    for sel in [
        "db-env-tab-default",
        "db-env-tab-dev",
        "db-env-tab-prod",
        "db-env-tab-add",
    ] {
        visible(vcx, sel);
    }
    click(vcx, "db-env-tab-prod");
    assert_eq!(
        db.read_with(vcx, |v, _| v.e2e_form_tab()),
        Some(Some("prod".into()))
    );
    visible(vcx, "db-env-note");
    type_into(vcx, "db-field-File", &prod.to_string_lossy());
    visible(vcx, "db-reset-File");
    click(vcx, "db-form-save");
    let file = c.dir.join("connections/databases/orders.toml");
    wait_until(vcx, "the saved file", |_| file.exists());
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(&c.dir), "orders").unwrap();
    assert_eq!(
        cfg.database.as_deref(),
        Some(dev.to_string_lossy().as_ref())
    );
    assert_eq!(
        cfg.env["prod"]["database"].as_str(),
        Some(prod.to_string_lossy().as_ref())
    );
    assert!(!cfg.env.contains_key("dev"), "dev inherits Default");

    // dev: the Default file.
    connect(&db, vcx, "orders");
    let (m, err) = run(&db, vcx, "SELECT name FROM who");
    assert!(!err, "{m}");
    one_row(&db, vcx, "dev-row");

    // Switch to prod in the title bar: same connection name, prod's file.
    select_env(&app, vcx, "prod");
    wait_until(vcx, "the dev session closed", |c| {
        !db.read_with(c, |v, _| v.e2e_connected())
    });
    connect(&db, vcx, "orders");
    let (m, err) = run(&db, vcx, "SELECT name FROM who");
    assert!(!err, "{m}");
    one_row(&db, vcx, "prod-row");

    // Production: read-only by default.
    let (m, _) = run(&db, vcx, "DELETE FROM who");
    assert!(m.starts_with("Refused"), "{m}");
    // Allow writes: the write asks for the typed name, then runs.
    click(vcx, "db-writes");
    wait_until(vcx, "the reconnect", |c| {
        db.read_with(c, |v, _| {
            v.e2e_status()
                .is_some_and(|(m, _)| m.starts_with("Connected to"))
        })
    });
    let (m, _) = run(&db, vcx, "DELETE FROM who");
    assert_eq!(m, "confirm");
    type_into(vcx, "db-confirm-input", "orders");
    click(vcx, "db-confirm-run");
    wait_until(vcx, "the confirmed write", |c| {
        db.read_with(c, |v, _| !v.e2e_running() && !v.e2e_confirming())
    });
    run(&db, vcx, "SELECT name FROM who");
    assert!(rows(&db, vcx).is_empty(), "the write ran in prod");
    // dev's file is untouched.
    select_env(&app, vcx, "dev");
    wait_until(vcx, "the prod session closed", |c| {
        !db.read_with(c, |v, _| v.e2e_connected())
    });
    connect(&db, vcx, "orders");
    run(&db, vcx, "SELECT name FROM who");
    one_row(&db, vcx, "dev-row");
}

/// An item whose connection has no values for the active environment says so, never uses
/// another environment's values, and offers "Add <env> values" (the editor on that tab)
/// and "Pick another connection".
#[gpui::test]
async fn qa_conn_v2_not_set_up_message_and_buttons(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.env("dev", &[]);
    c.env("staging", &[]);
    let dev = sqlite_with(&c.dir, "dev.sqlite", "dev-row");
    c.file(
        "connections/databases/orders.toml",
        format!(
            "kind = \"sqlite\"\n\n[env.dev]\ndatabase = '{}'\n",
            dev.display()
        ),
    );
    c.file(
        "connections/databases/other.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    let mut r = Request::new("q", "GET", "");
    r.kind = RequestKind::Db;
    r.db = Some(DbSpec {
        connection: "orders".into(),
        sql: "SELECT name FROM who".into(),
        params: Vec::new(),
    });
    rigel_model::fs::save_request(&c.dir.join("q.req.toml"), &r).unwrap();
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (app, vcx) = open_app(cx, &c.dir);
    select_env(&app, vcx, "staging");
    vcx.update(|w, a| app.update(a, |v, cx| v.open_request("q.req.toml", w, cx)));
    vcx.run_until_parked();
    let db = match app.read_with(vcx, |a, _| a.active_proto().map(|p| p.view.clone())) {
        Some(ProtoView::Db(db)) => db,
        _ => panic!("a database tab"),
    };
    wait_until(vcx, "the message", |c| {
        db.read_with(c, |v, _| v.tab_notice().is_some())
    });
    db.read_with(vcx, |v, cx| {
        assert_eq!(
            v.tab_notice().as_deref(),
            Some("`orders` isn't set up for staging")
        );
        assert_eq!(v.tab_bar(cx).target_text, "orders (not set up for staging)");
        assert_eq!(v.tab_bar(cx).choices, ["other"], "not offered in staging");
    });
    // Send refuses; nothing connects (never dev's values); the Connection sub-tab shows
    // the message with both buttons.
    vcx.update(|w, a| app.update(a, |v, cx| v.send(w, cx)));
    vcx.run_until_parked();
    let (m, err) = status(&db, vcx);
    assert!(err && m.contains("isn't set up for staging"), "{m}");
    assert!(!db.read_with(vcx, |v, _| v.e2e_connected()));
    visible(vcx, "dbtab-missing");
    visible(vcx, "dbtab-add-env-values");
    visible(vcx, "dbtab-pick-other");
    // Pick another connection opens the choices.
    click(vcx, "dbtab-pick-other");
    assert!(
        app.read_with(vcx, |a, _| a
            .active_proto()
            .is_some_and(|p| p.menu == Some(crate::proto_tab::ProtoMenu::Choice))),
        "the connection choices are open"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(app.read_with(vcx, |a, _| {
        a.active_proto().is_some_and(|p| p.menu.is_none())
    }));
    // Add staging values: the editor on the staging tab.
    click(vcx, "dbtab-add-env-values");
    wait_until(vcx, "the editor on staging", |c| {
        db.read_with(c, |v, _| v.e2e_form_tab() == Some(Some("staging".into())))
    });
    let file = c.dir.join("staging.sqlite");
    sqlite_with(&c.dir, "staging.sqlite", "staging-row");
    type_into(vcx, "db-field-File", &file.to_string_lossy());
    click(vcx, "db-form-save");
    wait_until(vcx, "staging saved", |_| {
        rigel_db::load_connection(&crate::project_ui::conns(&c.dir), "orders")
            .is_ok_and(|cfg| cfg.env.contains_key("staging"))
    });
    wait_until(vcx, "set up now", |c| {
        db.read_with(c, |v, _| v.tab_notice().is_none())
    });
}

/// An old-format connection (environments tag, `{{variable}}` value): Edit → Save keeps
/// the file's meaning exactly; the form shows no environment sections for it.
#[gpui::test]
async fn qa_conn_v2_old_format_saves_back_unchanged(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.env("dev", &[("orders_db_host", "dev.db")]);
    let text = "kind = \"postgres\"\nhost = \"{{orders_db_host}}\"\nport = 5432\n\
                database = \"shop\"\npassword_var = \"DB_ORDERS_PASSWORD\"\n\
                environments = [\"dev\"]\n";
    c.file("connections/databases/orders.toml", text);
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let before = rigel_db::ConnectionConfig::from_toml(text).unwrap();
    let (app, vcx) = open_app(cx, &c.dir);
    select_env(&app, vcx, "dev");
    let db = db_window(&app, vcx);
    wait_until(vcx, "the tree", |c| listed(&db, c, "orders"));
    right_click(vcx, "db-tree-orders");
    click(vcx, "db-conn-menu-0");
    wait_until(vcx, "the edit form", |c| shown(c, "db-form-save"));
    db.read_with(vcx, |v, _| {
        assert!(v.e2e_form_sections().is_empty());
    });
    click(vcx, "db-form-save");
    wait_until(vcx, "saved", |c| {
        status(&db, c)
            .0
            .starts_with("Saved connections/databases/orders.toml")
    });
    let after = rigel_db::load_connection(&crate::project_ui::conns(&c.dir), "orders").unwrap();
    assert_eq!(after, before);
}
