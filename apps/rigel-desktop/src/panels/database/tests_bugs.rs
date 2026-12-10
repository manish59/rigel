//! Regression tests for the database query tab bugs reported on 2026-12-06
//! (`docs/qa/bugs-open.md` BUG-001, BUG-002, BUG-003, BUG-005).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use rigel_db::ConnectionConfig;
use rigel_model::{DbSpec, Request, RequestKind};

use super::DatabaseView;
use super::conn::{self, DbContext};
use super::model::Field;
use super::tests_form::{open_form, set_field, set_kind, status};
use crate::e2e_tests::{open_view, wait_until};

/// A project (`rigel-project.toml`, one environment) at `dir`.
fn project(dir: &Path) -> DbContext {
    std::fs::write(dir.join("rigel-project.toml"), "name = \"shop\"\n").unwrap();
    std::fs::create_dir_all(dir.join("environments")).unwrap();
    std::fs::write(dir.join("environments/local.toml"), "name = \"local\"\n").unwrap();
    std::fs::write(dir.join("rigel.toml"), "name = \"shop\"\nformat = 1\n").unwrap();
    DbContext {
        root: dir.to_path_buf(),
        env_name: Some("local".into()),
        trusted: true,
        ..DbContext::default()
    }
}

/// A SQLite file whose `who` table holds one row: `name`.
fn marked_file(dir: &Path, name: &str) -> PathBuf {
    let file = dir.join(format!("{name}.sqlite"));
    let cfg = ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        file.display()
    ))
    .unwrap();
    let ctx = DbContext {
        root: dir.to_path_buf(),
        trusted: true,
        ..DbContext::default()
    };
    crate::exec::runtime().block_on(async {
        let db = conn::open(&ctx, &cfg, true, false, Arc::new(AtomicBool::new(false)))
            .await
            .unwrap();
        db.execute("CREATE TABLE who (name TEXT)", &[])
            .await
            .unwrap();
        db.execute(&format!("INSERT INTO who VALUES ('{name}')"), &[])
            .await
            .unwrap();
        db.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)",
            &[],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO users VALUES (1, 'ada@x.io'), (2, 'grace@x.io')",
            &[],
        )
        .await
        .unwrap();
        db.close().await.unwrap();
    });
    file
}

/// An unsaved "New → Database query" item: no connection, no SQL.
fn new_query() -> Request {
    let mut r = Request::new("query", "GET", "");
    r.kind = RequestKind::Db;
    r.db = Some(DbSpec::default());
    r
}

/// A hosted query tab on the project at `dir`.
fn query_tab<'a>(
    cx: &'a mut TestAppContext,
    ctx: DbContext,
    req: &Request,
) -> (Entity<DatabaseView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, DatabaseView::new);
    let req = req.clone();
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(ctx, cx);
            v.load_request(&req, w, cx);
        })
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    (view, vcx)
}

/// Create a SQLite connection `name` from the tab's Connection sub-tab.
fn create_conn(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str, file: &Path) {
    open_form(view, vcx);
    set_kind(view, vcx, "sqlite");
    set_field(view, vcx, Field::Name, name);
    set_field(view, vcx, Field::File, &file.to_string_lossy());
    view.update(vcx, |v, cx| v.form_save(cx));
    let n = name.to_owned();
    wait_until(vcx, "saved and listed", |c| {
        view.read_with(c, |v, _| {
            v.conns.iter().any(|(c, _)| *c == n) && v.form.is_none() && !v.e2e_running()
        })
    });
}

fn choose(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) {
    let ix = view
        .read_with(vcx, |v, cx| v.tab_bar(cx).choices)
        .iter()
        .position(|c| c == name)
        .unwrap();
    vcx.update(|w, cx| view.update(cx, |v, cx| v.tab_choose(ix, w, cx)));
}

/// Run the tab (its Run button) and wait for the result or an error.
fn run_tab(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) {
    let before = view.read_with(vcx, |v, _| v.run_gen);
    view.update(vcx, |v, cx| v.tab_primary(cx));
    wait_until(vcx, "run finished", |c| {
        view.read_with(c, |v, _| {
            !v.e2e_running()
                && !v.sessions.values().any(|s| s.connecting)
                && (v.run_gen > before || v.e2e_status().is_some_and(|(_, e)| e))
        })
    });
}

fn answered_by(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> String {
    let rows = view.read_with(vcx, |v, _| v.e2e_rows());
    assert_eq!(rows.len(), 1, "{rows:?} {:?}", status(view, vcx));
    rows[0][0].clone()
}

/// BUG-001: three connections created from one query tab; the selected one answers,
/// switching the picker switches the target, and the selection is saved with the query.
#[gpui::test]
async fn the_selected_connection_answers_not_the_last_created(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = project(dir.path());
    let files: Vec<_> = ["orders", "payments", "pricing"]
        .iter()
        .map(|n| (*n, marked_file(dir.path(), n)))
        .collect();
    let (view, vcx) = query_tab(cx, ctx, &new_query());
    for (name, file) in &files {
        create_conn(&view, vcx, name, file);
        // Creating a connection from the tab never re-binds the query to the newest one.
        assert_eq!(
            view.read_with(vcx, |v, _| v.active.clone()).as_deref(),
            Some("orders")
        );
    }
    choose(&view, vcx, "pricing");
    view.update(vcx, |v, cx| v.tab_set_sql("SELECT name FROM who", cx));
    run_tab(&view, vcx);
    assert!(answered_by(&view, vcx).contains("pricing"));
    choose(&view, vcx, "orders");
    view.update(vcx, |v, cx| v.tab_set_sql("SELECT name FROM who", cx));
    run_tab(&view, vcx);
    assert!(answered_by(&view, vcx).contains("orders"));

    choose(&view, vcx, "payments");
    run_tab(&view, vcx);
    assert!(answered_by(&view, vcx).contains("payments"));

    let saved = view.read_with(vcx, |v, cx| v.to_request(&new_query(), cx));
    assert_eq!(saved.db.unwrap().connection, "payments");
}

/// BUG-002: a refused DELETE offers "Allow writes for this session" in the error itself;
/// clicking it turns writes on for the connection that refused and runs the DELETE. The
/// toolbar switch and the message use the same words.
#[gpui::test]
async fn allow_writes_in_the_error_runs_the_write(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = project(dir.path());
    let a = marked_file(dir.path(), "orders");
    let b = marked_file(dir.path(), "payments");
    let (view, vcx) = query_tab(cx, ctx, &new_query());
    create_conn(&view, vcx, "orders", &a);
    create_conn(&view, vcx, "payments", &b);
    choose(&view, vcx, "payments");
    view.update(vcx, |v, cx| {
        v.tab_set_sql("DELETE FROM users WHERE id = 1", cx)
    });
    run_tab(&view, vcx);
    let (m, err) = status(&view, vcx);
    assert!(err && m.starts_with("Refused"), "{m}");
    assert!(
        m.contains(super::WRITES_OFF) && m.contains(super::ALLOW_WRITES),
        "{m}"
    );
    assert!(view.read_with(vcx, |v, _| v.refused.is_some()));
    // The toolbar reads "Writes: off" while writes are off: the words of the message.
    assert!(!view.read_with(vcx, |v, _| v.allow_writes()));

    view.update(vcx, |v, cx| v.allow_writes_and_rerun(cx));
    wait_until(vcx, "the DELETE ran", |c| {
        view.read_with(c, |v, _| {
            !v.e2e_running() && v.e2e_status().is_some_and(|(m, _)| m.contains("affected"))
        })
    });
    let (m, err) = status(&view, vcx);
    assert!(!err && m.starts_with("1 row affected"), "{m}");
    assert!(view.read_with(vcx, |v, _| v.allow_writes()));
    // It ran on payments (the refused connection), not on orders.
    view.update(vcx, |v, cx| v.tab_set_sql("SELECT count(*) FROM users", cx));
    run_tab(&view, vcx);
    assert!(answered_by(&view, vcx).contains('1'));
    choose(&view, vcx, "orders");
    run_tab(&view, vcx);
    assert!(answered_by(&view, vcx).contains('2'));
}

/// BUG-003: `WHERE email = ?` with a Params row `{{email}}` runs from the tab after the
/// pre-request scripts (the host hands back their variables), saves and reloads with the
/// param intact, and `{{email}}` in the SQL offers "Turn into a parameter".
#[gpui::test]
async fn params_bind_variables_and_survive_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = project(dir.path());
    let file = marked_file(dir.path(), "orders");
    let mut req = new_query();
    req.db = Some(DbSpec {
        connection: "orders".into(),
        sql: "SELECT id FROM users WHERE email = ?".into(),
        params: vec!["{{email}}".into()],
    });
    std::fs::create_dir_all(dir.path().join("connections/databases")).unwrap();
    std::fs::write(
        dir.path().join("connections/databases/orders.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", file.display()),
    )
    .unwrap();
    let (view, vcx) = query_tab(cx, ctx, &req);
    assert_eq!(
        view.read_with(vcx, |v, cx| v.param_values(cx)),
        ["{{email}}"]
    );
    // The app host runs the pre-request scripts first.
    view.update(vcx, |v, cx| {
        v.host_scripts = true;
        v.tab_primary(cx);
    });
    assert!(view.read_with(vcx, |v, _| v.awaiting_pre.is_some()));
    let mut vars = rigel_script::VariableScopes::default();
    vars.local.insert("email".into(), "grace@x.io".into());
    let before = view.read_with(vcx, |v, _| v.run_gen);
    view.update(vcx, |v, cx| v.item_pre_done(Some(vars), None, cx));
    wait_until(vcx, "ran", |c| {
        view.read_with(c, |v, _| {
            v.run_gen > before && !v.e2e_running() && !v.sessions.values().any(|s| s.connecting)
        })
    });
    assert!(answered_by(&view, vcx).contains('2'));

    // A failing pre-request script stops the run.
    view.update(vcx, |v, cx| v.tab_primary(cx));
    view.update(vcx, |v, cx| v.item_pre_done(None, Some("boom".into()), cx));
    assert!(
        status(&view, vcx)
            .0
            .contains("Pre-request script failed: boom")
    );

    // Saved and reopened, the param is intact.
    let saved = view.read_with(vcx, |v, cx| v.to_request(&req, cx));
    let path = dir.path().join("q.req.toml");
    rigel_model::fs::save_request(&path, &saved).unwrap();
    let back: Request = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.db.as_ref().unwrap().params, ["{{email}}"]);
    let other = vcx.update(|w, cx| {
        let o = cx.new(|cx| DatabaseView::new(w, cx));
        o.update(cx, |v, cx| v.load_request(&back, w, cx));
        o
    });
    assert_eq!(
        other.read_with(vcx, |v, cx| v.param_values(cx)),
        ["{{email}}"]
    );

    // `{{email}}` written in the SQL: refused with the way out, then converted.
    let mut typed = req.clone();
    if let Some(d) = typed.db.as_mut() {
        d.sql = "SELECT id FROM users WHERE id = ? AND email = '{{email}}'".into();
        d.params = vec!["2".into()];
    }
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.host_scripts = false;
            v.load_request(&typed, w, cx);
        })
    });
    view.update(vcx, |v, cx| v.tab_primary(cx));
    let (m, err) = status(&view, vcx);
    assert!(err && m.contains("Turn {{email}} into a parameter"), "{m}");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.convertible_vars(cx)),
        ["email"]
    );
    vcx.update(|w, cx| view.update(cx, |v, cx| v.turn_into_param("email", w, cx)));
    view.read_with(vcx, |v, cx| {
        assert_eq!(
            v.e2e_editor_text(cx),
            "SELECT id FROM users WHERE id = ? AND email = ?"
        );
        assert_eq!(v.param_values(cx), ["2", "{{email}}"]);
        assert!(v.convertible_vars(cx).is_empty());
    });
}

/// BUG-005: three connections created from a query tab write three files, a reopened
/// project lists all three, Save says where the file and the credentials went, and the
/// edit form marks stored credentials.
#[gpui::test]
async fn each_created_connection_gets_its_file_and_says_so(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = project(dir.path());
    let (view, vcx) = query_tab(cx, ctx.clone(), &new_query());
    for n in ["orders", "payments"] {
        let f = marked_file(dir.path(), n);
        create_conn(&view, vcx, n, &f);
    }
    // A server connection with credentials (not connected: the query runs on orders).
    open_form(&view, vcx);
    set_field(&view, vcx, Field::Name, "pricing");
    set_field(&view, vcx, Field::Database, "pricing");
    set_field(&view, vcx, Field::User, "app");
    set_field(&view, vcx, Field::Password, "pw-not-in-files");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        view.read_with(c, |v, _| v.conns.iter().any(|(n, _)| n == "pricing"))
    });
    let (m, err) = status(&view, vcx);
    assert!(
        !err && m.starts_with("Saved connections/databases/pricing.toml; password stored securely"),
        "{m}"
    );
    let note = view.read_with(vcx, |v, _| v.saved_note.clone()).unwrap();
    assert!(note.1.ends_with("connections/databases/pricing.toml"));
    for n in ["orders", "payments", "pricing"] {
        let f = dir.path().join(format!("connections/databases/{n}.toml"));
        assert!(f.is_file(), "{}", f.display());
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("pw-not-in-files"));
    }
    // Reopened: all three are listed.
    let other = query_tab_in(vcx, ctx, &new_query());
    assert_eq!(
        other.read_with(vcx, |v, cx| v.tab_bar(cx).choices),
        ["orders", "payments", "pricing"]
    );
    // The edit form marks the stored credentials ("stored in keychain ✓").
    vcx.update(|w, cx| view.update(cx, |v, cx| v.open_edit("pricing", w, cx)));
    wait_until(vcx, "edit form", |c| {
        view.read_with(c, |v, _| v.form.as_ref().is_some_and(|f| f.edit.is_some()))
    });
    view.read_with(vcx, |v, _| {
        let f = v.form.as_ref().unwrap();
        assert!(
            !super::edit::keeps_saved(f, Field::User, false),
            "plain user"
        );
        assert!(super::edit::keeps_saved(f, Field::Password, false));
    });
}

/// A second query tab in the same window.
fn query_tab_in(
    vcx: &mut VisualTestContext,
    ctx: DbContext,
    req: &Request,
) -> Entity<DatabaseView> {
    let req = req.clone();
    let view = vcx.update(|w, cx| {
        let v = cx.new(|cx| DatabaseView::new(w, cx));
        v.update(cx, |v, cx| {
            v.tab_context(ctx, cx);
            v.load_request(&req, w, cx);
        });
        v
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    view
}
