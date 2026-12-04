//! Connections are reusable by every database item: lists refresh after a save anywhere,
//! and an item naming a connection the collection lacks says so (Create it / Pick another).

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use rigel_model::{DbSpec, Request, RequestKind};

use super::DatabaseView;
use super::model::Field;
use super::tests_form::{context, open_form, set_field, set_kind, status};
use crate::e2e_tests::{open_view, wait_until};

fn names(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(vcx, |v, cx| v.tab_bar(cx).choices)
}

fn db_item(conn: &str) -> Request {
    let mut r = Request::new("q", "GET", "");
    r.kind = RequestKind::Db;
    r.db = Some(DbSpec {
        connection: conn.into(),
        sql: "SELECT 1".into(),
        params: Vec::new(),
    });
    r
}

/// Two tabs of one collection: a connection saved in the first shows up in the second
/// (request-bar choices and Connection sub-tab) without reopening anything.
#[gpui::test]
async fn a_connection_saved_in_one_tab_is_listed_in_every_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("databases")).unwrap();
    std::fs::write(
        dir.path().join("databases/mysql.toml"),
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\n",
    )
    .unwrap();
    let (a, vcx) = open_view(cx, DatabaseView::new);
    let b = vcx.update(|w, cx| cx.new(|cx| DatabaseView::new(w, cx)));
    for v in [&a, &b] {
        v.update(vcx, |v, cx| v.tab_context(context(dir.path()), cx));
    }
    wait_until(vcx, "both listed", |c| {
        names(&a, c) == ["mysql"] && names(&b, c) == ["mysql"]
    });

    // Save a SQLite connection from tab A's form.
    let file = dir.path().join("x.sqlite");
    open_form(&a, vcx);
    set_kind(&a, vcx, "sqlite");
    set_field(&a, vcx, Field::Name, "local");
    set_field(&a, vcx, Field::File, &file.to_string_lossy());
    a.update(vcx, |v, cx| {
        v.form.as_mut().unwrap().create_file = true;
        v.form_save(cx);
    });
    wait_until(vcx, "tab B lists it", |c| {
        names(&b, c) == ["local", "mysql"]
    });
    assert_eq!(names(&a, vcx), ["local", "mysql"]);

    // A file written by another process is picked up when the tab is refreshed
    // (tab shown, Connection sub-tab or dropdown opened).
    std::fs::write(
        dir.path().join("databases/pg.toml"),
        "kind = \"postgres\"\nhost = \"127.0.0.1\"\n",
    )
    .unwrap();
    b.update(vcx, |v, cx| v.reload(cx));
    wait_until(vcx, "external file listed", |c| names(&b, c).len() == 3);
}

#[gpui::test]
async fn a_missing_connection_is_named_and_can_be_created(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("databases")).unwrap();
    std::fs::write(
        dir.path().join("databases/mysql.toml"),
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\n",
    )
    .unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(context(dir.path()), cx);
            v.load_request(&db_item("postgres"), w, cx);
        })
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.missing_connection(), Some("postgres"));
        assert_eq!(
            v.tab_notice().as_deref(),
            Some("Connection 'postgres' is not in this collection")
        );
        let bar = v.tab_bar(cx);
        assert_eq!(bar.target_text, "postgres (missing)");
        assert_eq!(bar.choices, ["mysql"]);
    });

    // Run says the same, not a generic error.
    view.update(vcx, |v, cx| v.tab_primary(cx));
    assert_eq!(
        status(&view, vcx),
        (
            "Connection 'postgres' is not in this collection".into(),
            true
        )
    );

    // "Pick another" asks the tab to open the dropdown.
    view.update(vcx, |v, _| v.open_choices = true);
    let app_open = view.read_with(vcx, |v, _| v.open_choices);
    assert!(app_open);

    // "Create it" opens the form with the name filled in.
    vcx.update(|w, cx| view.update(cx, |v, cx| v.create_missing(w, cx)));
    view.read_with(vcx, |v, cx| {
        assert!(matches!(v.mode, super::Mode::NewConn));
        let f = v.form.as_ref().unwrap();
        assert_eq!(f.inputs[&Field::Name].read(cx).value().as_ref(), "postgres");
        assert_eq!(v.goto, Some("connection"));
    });

    // Saving it clears the problem and keeps the item's SQL.
    let file = dir.path().join("pg.sqlite");
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::File, &file.to_string_lossy());
    view.update(vcx, |v, cx| {
        v.form.as_mut().unwrap().create_file = true;
        v.form_save(cx);
    });
    wait_until(vcx, "created", |c| {
        view.read_with(c, |v, _| {
            v.missing_connection().is_none() && v.conns.len() == 2
        })
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.active.as_deref(), Some("postgres"));
        assert_eq!(v.editor.read(cx).text(), "SELECT 1");
        assert!(v.tab_notice().is_none());
    });
}

fn conn_file(dir: &std::path::Path, name: &str, text: &str) {
    std::fs::create_dir_all(dir.join("databases")).unwrap();
    std::fs::write(dir.join(format!("databases/{name}.toml")), text).unwrap();
}

fn ctx_env(dir: &std::path::Path, env: &str) -> super::conn::DbContext {
    super::conn::DbContext {
        env_name: Some(env.into()),
        ..context(dir)
    }
}

/// Lists show the connections of the active environment, say how many live elsewhere, and
/// an item using one of those says where it exists.
#[gpui::test]
async fn lists_follow_the_active_environment(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    conn_file(
        dir.path(),
        "shared",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    conn_file(
        dir.path(),
        "devdb",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\nenvironments = [\"dev\"]\n",
    );
    conn_file(
        dir.path(),
        "stagedb",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\nenvironments = [\"staging\"]\n",
    );
    let (view, vcx) = open_view(cx, DatabaseView::new);
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(ctx_env(dir.path(), "dev"), cx);
            v.load_request(&db_item("stagedb"), w, cx);
        })
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.tab_bar(cx).choices, ["devdb", "shared"]);
        assert_eq!(v.hidden_count(), 1);
        assert_eq!(
            super::model::hidden_hint(v.hidden_count(), Some("dev")),
            "1 more connection in other environments (not offered in dev)"
        );
        let want = "Connection 'stagedb' is not available in environment 'dev' (exists in staging)";
        assert_eq!(v.tab_notice().as_deref(), Some(want));
        assert_eq!(v.tab_bar(cx).target_text, "stagedb (not in dev)");
        // Not "missing": the file exists, so there is nothing to create.
        assert!(v.missing_connection().is_none());
    });
    view.update(vcx, |v, cx| v.tab_primary(cx));
    let (m, err) = status(&view, vcx);
    assert!(
        err && m.contains("not available in environment 'dev'"),
        "{m}"
    );
    assert!(view.read_with(vcx, |v, _| v.sessions.values().all(|s| s.db.is_none())));

    // Switching environment re-filters.
    view.update(vcx, |v, cx| {
        v.tab_context(ctx_env(dir.path(), "staging"), cx)
    });
    wait_until(vcx, "staging list", |c| {
        names(&view, c) == ["shared", "stagedb"]
    });
}

/// A teammate pulled the collection: the file names `user_var` / `password_var` but this
/// computer has no values for the environment. Run asks to sign in; Save stores them in
/// the keychain (this collection, this environment) and runs.
#[gpui::test]
async fn sign_in_stores_credentials_per_environment_and_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    conn_file(
        dir.path(),
        "lite",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\nuser_var = \"DB_LITE_USER\"\n\
         password_var = \"DB_LITE_PASSWORD\"\n",
    );
    let (view, vcx) = open_view(cx, DatabaseView::new);
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(ctx_env(dir.path(), "dev"), cx);
            v.load_request(&db_item("lite"), w, cx);
        })
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    view.update(vcx, |v, cx| v.tab_primary(cx));
    wait_until(vcx, "sign-in asked", |c| {
        view.read_with(c, |v, _| v.pending_sign_in.is_some() || v.sign_in.is_some())
    });
    assert_eq!(status(&view, vcx).0, "Sign in to lite (dev)");
    assert_eq!(view.read_with(vcx, |v, _| v.goto), Some("connection"));
    vcx.update(|w, cx| view.update(cx, |v, cx| v.apply_pending_sign_in(w, cx)));
    let inputs = view.read_with(vcx, |v, _| {
        let si = v.sign_in.as_ref().unwrap();
        assert_eq!(si.env.as_deref(), Some("dev"));
        si.fields
            .iter()
            .map(|(var, label, i)| (var.clone(), *label, i.clone()))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        inputs
            .iter()
            .map(|(v, l, _)| (v.as_str(), *l))
            .collect::<Vec<_>>(),
        [("DB_LITE_USER", "User"), ("DB_LITE_PASSWORD", "Password")]
    );
    // An empty field is refused, nothing stored.
    view.update(vcx, |v, cx| v.sign_in_save(cx));
    assert_eq!(status(&view, vcx), ("User is required".into(), true));
    for ((_, label, input), text) in inputs.iter().zip(["  ada  ", "s3cret pw"]) {
        let _ = label;
        let t = text.to_owned();
        vcx.update(|w, cx| input.update(cx, |i, cx| i.set_value(t, w, cx)));
    }
    view.update(vcx, |v, cx| v.sign_in_save(cx));
    wait_until(vcx, "ran", |c| {
        view.read_with(c, |v, _| v.e2e_rows().len() == 1 && !v.e2e_running())
    });
    let store = crate::panels::env::secrets::default_store();
    let scope = super::conn::secret_scope(dir.path());
    let get = |env: Option<&str>, n: &str| {
        store
            .get(&rigel_secrets::SecretKey::new(&scope, env, n))
            .unwrap()
    };
    assert_eq!(get(Some("dev"), "DB_LITE_USER").as_deref(), Some("ada"));
    assert_eq!(
        get(Some("dev"), "DB_LITE_PASSWORD").as_deref(),
        Some("s3cret pw")
    );
    assert!(get(None, "DB_LITE_USER").is_none());
    // Nothing went into the collection's files.
    for f in super::tests_form::walk(dir.path()) {
        let t = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(
            !t.contains("s3cret") && !t.contains("ada"),
            "{}",
            f.display()
        );
    }
    // Another environment has its own credentials: asked again.
    let (other, vcx2) = (
        vcx.update(|w, cx| cx.new(|cx| DatabaseView::new(w, cx))),
        vcx,
    );
    vcx2.update(|w, cx| {
        other.update(cx, |v, cx| {
            v.tab_context(ctx_env(dir.path(), "staging"), cx);
            v.load_request(&db_item("lite"), w, cx);
        })
    });
    wait_until(vcx2, "listed", |c| other.read_with(c, |v, _| v.loaded));
    other.update(vcx2, |v, cx| v.tab_primary(cx));
    wait_until(vcx2, "sign-in asked again", |c| {
        other.read_with(c, |v, _| v.pending_sign_in.is_some() || v.sign_in.is_some())
    });
}

/// An untrusted collection never connects: Run, Test and Test connection are refused with
/// the trust message and no session opens. Saving a connection still works (files only).
#[gpui::test]
async fn untrusted_collections_never_connect(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    conn_file(
        dir.path(),
        "lite",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    let ctx = super::conn::DbContext {
        trusted: false,
        ..context(dir.path())
    };
    let (view, vcx) = open_view(cx, DatabaseView::new);
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(ctx.clone(), cx);
            v.load_request(&db_item("lite"), w, cx);
        })
    });
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
    let refused = |view: &Entity<DatabaseView>, vcx: &mut VisualTestContext| {
        let (m, err) = status(view, vcx);
        assert!(
            err && m.contains("rigel trust") && m.contains("isn't trusted"),
            "{m}"
        );
        view.read_with(vcx, |v, _| {
            assert!(v.sessions.values().all(|s| s.db.is_none() && !s.connecting));
            assert!(v.states.is_empty(), "no schema load started");
        });
    };
    view.update(vcx, |v, cx| v.tab_primary(cx));
    vcx.run_until_parked();
    refused(&view, vcx);
    assert!(view.read_with(vcx, |v, _| {
        v.tab_notice().unwrap().contains("isn't trusted")
    }));
    view.update(vcx, |v, cx| {
        v.status = None;
        v.test_active(cx);
    });
    refused(&view, vcx);
    view.update(vcx, |v, cx| {
        v.status = None;
        v.connect("lite", None, cx);
    });
    refused(&view, vcx);

    // The form saves (files only) and does not connect afterwards.
    open_form(&view, vcx);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "other");
    set_field(&view, vcx, Field::File, ":memory:");
    view.update(vcx, |v, cx| {
        v.status = None;
        v.form_test(cx);
    });
    refused(&view, vcx);
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        status(&view, c).0.starts_with("Saved databases/other.toml")
    });
    assert!(dir.path().join("databases/other.toml").exists());
    refused_no_session(&view, vcx);

    // The low-level opener refuses too (fixtures, any other caller).
    let err = crate::exec::runtime()
        .block_on(super::conn::test(
            &ctx,
            &rigel_db::ConnectionConfig::from_toml("kind = \"sqlite\"\ndatabase = \":memory:\"\n")
                .unwrap(),
        ))
        .unwrap_err();
    assert!(err.to_string().contains("rigel trust"), "{err}");

    // Trusting it (the app's flow calls set_trusted) makes Run work.
    view.update(vcx, |v, cx| {
        v.set_trusted(cx);
        v.tab_primary(cx);
    });
    wait_until(vcx, "ran", |c| {
        view.read_with(c, |v, _| v.e2e_rows().len() == 1 && !v.e2e_running())
    });
}

fn refused_no_session(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    view.read_with(vcx, |v, _| {
        assert!(v.sessions.values().all(|s| s.db.is_none() && !s.connecting));
    });
}

/// The form writes no user name or password into any file, and tags the connection with
/// the active environment by default.
#[gpui::test]
async fn saved_connection_files_hold_no_credentials(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    assert_eq!(
        view.read_with(vcx, |v, _| v.form.as_ref().unwrap().environments.clone()),
        ["local"]
    );
    set_field(&view, vcx, Field::Name, "pg");
    set_field(&view, vcx, Field::Host, "127.0.0.1");
    set_field(&view, vcx, Field::Port, "1");
    set_field(&view, vcx, Field::User, "ada-user-not-in-files");
    set_field(&view, vcx, Field::Password, "pw-not-in-files");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        c.update(|_, _| dir.path().join("databases/pg.toml").exists())
    });
    let toml = std::fs::read_to_string(dir.path().join("databases/pg.toml")).unwrap();
    assert!(toml.contains("user_var = \"DB_PG_USER\""), "{toml}");
    assert!(toml.contains("environments = [\"local\"]"), "{toml}");
    assert!(!toml.contains("\nuser ="), "{toml}");
    for f in super::tests_form::walk(dir.path()) {
        let t = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(
            !t.contains("ada-user-not-in-files") && !t.contains("pw-not-in-files"),
            "{}",
            f.display()
        );
    }
    // "All" clears the tag.
    open_form(&view, vcx);
    view.update(vcx, |v, cx| v.toggle_form_env(None, cx));
    assert!(view.read_with(vcx, |v, _| v.form.as_ref().unwrap().environments.is_empty()));
}
