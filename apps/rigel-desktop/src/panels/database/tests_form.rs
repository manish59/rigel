//! The "New connection" form in a real window: no silent no-ops, validation shown where
//! the user looks, secrets kept out of the collection, and Save → select → Run.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_db::ConnectionConfig;

use super::conn::{self, DbContext};
use super::model::Field;
use super::{DatabaseView, Level, Mode};
use crate::e2e_tests::{open_view, wait_until};

pub(super) fn context(dir: &Path) -> DbContext {
    DbContext {
        root: dir.to_path_buf(),
        env_name: Some("local".into()),
        trusted: true,
        ..DbContext::default()
    }
}

/// A SQLite file with a `users` table.
pub(super) fn seeded_file(dir: &Path) -> std::path::PathBuf {
    let file = dir.join("orders.sqlite");
    let cfg = ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        file.display()
    ))
    .unwrap();
    crate::exec::runtime().block_on(async {
        let db = conn::open(
            &context(dir),
            &cfg,
            true,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        db.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)",
            &[],
        )
        .await
        .unwrap();
        db.execute("INSERT INTO users VALUES (1, 'ada@x.io')", &[])
            .await
            .unwrap();
        db.close().await.unwrap();
    });
    file
}

pub(super) fn open_form(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| view.update(cx, |v, cx| v.open_form(w, cx)));
}

pub(super) fn set_kind(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, kind: &str) {
    vcx.update(|w, cx| view.update(cx, |v, cx| v.set_form_kind(kind, w, cx)));
}

pub(super) fn set_field(
    view: &Entity<DatabaseView>,
    vcx: &mut VisualTestContext,
    f: Field,
    text: &str,
) {
    let text = text.to_owned();
    vcx.update(|w, cx| {
        let input = view.read(cx).form.as_ref().unwrap().inputs[&f].clone();
        input.update(cx, |i, cx| i.set_value(text, w, cx));
    });
}

fn field(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, f: Field) -> String {
    vcx.update(|_, cx| {
        let v = view.read(cx);
        v.form.as_ref().unwrap().inputs[&f]
            .read(cx)
            .value()
            .to_string()
    })
}

pub(super) fn status(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> (String, bool) {
    view.read_with(vcx, |v, _| v.e2e_status().unwrap_or_default())
}

#[gpui::test]
async fn form_without_a_collection_says_so(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, DatabaseView::new);
    open_form(&view, vcx);
    set_field(&view, vcx, Field::Name, "x");
    view.update(vcx, |v, cx| v.form_save(cx));
    let (m, err) = status(&view, vcx);
    assert!(err && m.contains("Open a collection first"), "{m}");
    view.update(vcx, |v, cx| {
        v.status = None;
        v.form_test(cx);
    });
    let (m, err) = status(&view, vcx);
    assert!(err && m.contains("Open a collection first"), "{m}");
    // The form stays open so nothing typed is lost.
    assert!(view.read_with(vcx, |v, _| matches!(v.mode, Mode::NewConn)));
}

#[gpui::test]
async fn run_and_test_without_a_connection_say_so(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    view.update(vcx, |v, cx| v.e2e_run("SELECT 1", cx));
    assert_eq!(status(&view, vcx).0, "Select a connection first");
    view.update(vcx, |v, cx| {
        v.status = None;
        v.test_active(cx);
    });
    assert_eq!(status(&view, vcx).0, "Select a connection first");
}

#[gpui::test]
async fn form_prefills_defaults_and_follows_the_kind(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    assert_eq!(field(&view, vcx, Field::Host), "localhost");
    assert_eq!(field(&view, vcx, Field::Port), "5432");
    assert_eq!(field(&view, vcx, Field::Name), "", "hints are not values");
    set_kind(&view, vcx, "mysql");
    assert_eq!(field(&view, vcx, Field::Port), "3306");
    // A port the user typed is kept.
    set_field(&view, vcx, Field::Port, "13306");
    set_kind(&view, vcx, "postgres");
    assert_eq!(field(&view, vcx, Field::Port), "13306");
}

#[gpui::test]
async fn validation_errors_show_at_the_field_and_in_the_status(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    view.update(vcx, |v, cx| v.form_save(cx));
    let (m, err) = status(&view, vcx);
    assert!(err && m.starts_with("Name:"), "{m}");
    let marked = view.read_with(vcx, |v, _| v.form.as_ref().unwrap().error.clone());
    assert_eq!(marked.unwrap().field, Some(Field::Name));
    // Typing in the marked field clears its message.
    set_field(&view, vcx, Field::Name, "pg");
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.form.as_ref().unwrap().error.is_none()));

    // SQLite: a missing file without "Create the file" is refused at the file field.
    set_kind(&view, vcx, "sqlite");
    let missing = dir.path().join("nope.sqlite");
    set_field(&view, vcx, Field::File, &missing.to_string_lossy());
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "file error", |c| {
        view.read_with(c, |v, _| {
            v.form
                .as_ref()
                .and_then(|f| f.error.as_ref())
                .is_some_and(|e| e.field == Some(Field::File))
        })
    });
    assert!(!dir.path().join("connections/databases/pg.toml").exists());
    assert!(!missing.exists());
}

#[gpui::test]
async fn typed_password_goes_to_the_keychain_never_the_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    set_field(&view, vcx, Field::Name, "pg-local");
    // Port 1 on loopback: refused at once, no network.
    set_field(&view, vcx, Field::Host, "127.0.0.1");
    set_field(&view, vcx, Field::Port, "1");
    set_field(&view, vcx, Field::Password, "hunter2-not-in-files");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved and connect attempted", |c| {
        view.read_with(c, |v, _| {
            v.active.as_deref() == Some("pg-local")
                && v.e2e_status()
                    .is_some_and(|(m, err)| err && m.contains("Cannot"))
        })
    });
    let toml =
        std::fs::read_to_string(dir.path().join("connections/databases/pg-local.toml")).unwrap();
    assert!(
        toml.contains("password_var = \"DB_PG_LOCAL_PASSWORD\""),
        "{toml}"
    );
    for entry in walk(dir.path()) {
        let text = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&text).contains("hunter2-not-in-files"),
            "{}",
            entry.display()
        );
    }
    // The value is in the secret store, under the collection's scope.
    let ctx = context(dir.path());
    let cfg = ConnectionConfig::from_toml(&toml).unwrap();
    let spec = conn::resolve(&ctx, &cfg, false).unwrap();
    assert_eq!(spec.password.as_deref(), Some("hunter2-not-in-files"));
    // The failure is explained in plain words.
    let (m, _) = status(&view, vcx);
    assert!(m.contains("Cannot reach the server"), "{m}");
}

pub(super) fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[gpui::test]
async fn save_selects_connects_and_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = seeded_file(dir.path());
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    // Run is disabled-looking and explains itself before a connection exists.
    assert!(view.read_with(vcx, |v, _| v.active.is_none()));
    open_form(&view, vcx);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "orders");
    set_field(&view, vcx, Field::File, &file.to_string_lossy());
    view.update(vcx, |v, cx| v.form_test(cx));
    wait_until(vcx, "test result", |c| {
        view.read_with(c, |v, _| !v.testing && v.status.is_some())
    });
    let (m, err) = status(&view, vcx);
    assert!(!err && m.starts_with("Connection works"), "{m}");

    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "connected", |c| {
        view.read_with(c, |v, _| {
            v.active.as_deref() == Some("orders")
                && v.sessions.get("orders").is_some_and(|s| s.db.is_some())
        })
    });
    view.read_with(vcx, |v, cx| {
        assert!(matches!(v.mode, Mode::Main));
        assert!(
            v.e2e_tree().iter().any(|l| l == "users"),
            "{:?}",
            v.e2e_tree()
        );
        assert!(v.editor.read(cx).text().contains("sqlite_master"));
        assert!(
            matches!(v.status, Some((_, Level::Ok))),
            "{:?}",
            v.e2e_status()
        );
    });
    // The starter query runs as is.
    view.update(vcx, |v, cx| v.run(true, cx));
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| !v.e2e_running() && !v.e2e_rows().is_empty())
    });
    let rows = view.read_with(vcx, |v, _| v.e2e_rows());
    assert!(
        rows.iter().any(|r| r.iter().any(|c| c.contains("users"))),
        "{rows:?}"
    );
}

#[gpui::test]
async fn run_on_a_saved_but_unopened_connection_connects_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = seeded_file(dir.path());
    std::fs::create_dir_all(dir.path().join("connections/databases")).unwrap();
    std::fs::write(
        dir.path().join("connections/databases/orders.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", file.display()),
    )
    .unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    wait_until(vcx, "listed", |c| {
        view.read_with(c, |v, _| !v.conns.is_empty())
    });
    view.update(vcx, |v, cx| {
        v.select("orders", cx);
        v.e2e_run("SELECT email FROM users", cx);
    });
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| !v.e2e_running() && v.e2e_rows().len() == 1)
    });
}

#[gpui::test]
async fn sqlite_new_file_is_created_on_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "scratch");
    // Relative: taken from the collection folder.
    set_field(&view, vcx, Field::File, "scratch.sqlite");
    view.update(vcx, |v, cx| {
        if let Some(f) = &mut v.form {
            f.create_file = true;
        }
        v.form_save(cx);
    });
    wait_until(vcx, "connected", |c| {
        view.read_with(c, |v, _| {
            v.sessions.get("scratch").is_some_and(|s| s.db.is_some())
        })
    });
    assert!(dir.path().join("scratch.sqlite").exists());
    let toml =
        std::fs::read_to_string(dir.path().join("connections/databases/scratch.toml")).unwrap();
    let cfg = ConnectionConfig::from_toml(&toml).unwrap();
    assert!(
        Path::new(cfg.database.as_deref().unwrap()).is_absolute(),
        "{toml}"
    );
}

#[gpui::test]
async fn demo_scenarios_are_ignored_outside_demo_mode(cx: &mut TestAppContext) {
    // A real collection with a connection: `RIGEL_DB_DEMO=write` must not open it, turn on
    // writes or run SQL.
    let dir = tempfile::tempdir().unwrap();
    let file = seeded_file(dir.path());
    std::fs::create_dir_all(dir.path().join("connections/databases")).unwrap();
    std::fs::write(
        dir.path().join("connections/databases/orders.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", file.display()),
    )
    .unwrap();
    assert!(!conn::is_demo_root(dir.path()));
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| {
        v.demo = Some(("write".into(), 0));
        v.set_context(context(dir.path()), cx);
    });
    wait_until(vcx, "listed", |c| {
        view.read_with(c, |v, _| !v.conns.is_empty())
    });
    for _ in 0..5 {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }
    view.read_with(vcx, |v, _| {
        assert!(v.active.is_none(), "demo selected a real connection");
        assert!(v.running.is_none() && v.grid.rows.is_empty());
        assert!(!v.sessions["orders"].allow_writes);
        assert_eq!(v.demo.as_ref().map(|d| d.1), Some(0), "demo advanced");
    });
    // The `--demo` collection of this process is the only place scenarios run.
    let demo = std::env::temp_dir().join(format!("rigel-demo-{}", std::process::id()));
    assert!(conn::is_demo_root(&demo));
}

/// The "Just start" scratch collection lives in the app data dir, which on macOS is
/// `~/Library/Application Support/…`: a path with a space. Adding a connection there must
/// work like anywhere else.
#[gpui::test]
async fn connections_can_be_added_in_the_scratch_collection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir
        .path()
        .join("Application Support/dev.rigel.Rigel/scratch");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("rigel.toml"), "name = \"Scratch\"\nformat = 1\n").unwrap();
    std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(&root), cx));
    open_form(&view, vcx);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "local");
    set_field(&view, vcx, Field::File, "local.sqlite");
    view.update(vcx, |v, cx| {
        if let Some(f) = &mut v.form {
            f.create_file = true;
        }
        v.form_save(cx);
    });
    wait_until(vcx, "connected", |c| {
        view.read_with(c, |v, _| {
            v.sessions.get("local").is_some_and(|s| s.db.is_some())
                || matches!(v.status, Some((_, Level::Error)))
        })
    });
    assert!(
        view.read_with(vcx, |v, _| v
            .sessions
            .get("local")
            .is_some_and(|s| s.db.is_some())),
        "{:?}",
        view.read_with(vcx, |v, _| v.e2e_status())
    );
    assert!(root.join("connections/databases/local.toml").exists());

    // A server kind saves too (no server is running, so only the file is checked).
    open_form(&view, vcx);
    set_kind(&view, vcx, "postgres");
    set_field(&view, vcx, Field::Name, "pg");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        view.read_with(c, |_, _| {
            root.join("connections/databases/pg.toml").exists()
        })
    });
}

/// A database tab (hosted, no Database window open) can add a connection itself: the
/// Connection sub-tab shows the form, and Save selects the new connection for the tab.
#[gpui::test]
async fn a_database_tab_adds_its_own_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = seeded_file(dir.path());
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.tab_context(context(dir.path()), cx));
    view.update_in(vcx, |v, w, cx| {
        assert!(v.hosted);
        assert!(v.tab_panel("connection", w, cx).is_some());
        v.open_form(w, cx);
        assert!(matches!(v.mode, Mode::NewConn));
        assert!(v.tab_panel("connection", w, cx).is_some());
        // A form validation message is not a failed query.
        v.form_save(cx);
        assert!(matches!(v.status, Some((_, Level::Error))));
        assert_ne!(v.tab_status(cx).text, "Failed");
    });
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "orders");
    set_field(&view, vcx, Field::File, &file.to_string_lossy());
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "connected", |c| {
        view.read_with(c, |v, _| {
            v.active.as_deref() == Some("orders")
                && v.sessions.get("orders").is_some_and(|s| s.db.is_some())
        })
    });
    view.update(vcx, |v, cx| v.e2e_run("SELECT email FROM users", cx));
    wait_until(vcx, "rows", |c| {
        view.read_with(c, |v, _| !v.e2e_running() && v.e2e_rows().len() == 1)
    });
}
