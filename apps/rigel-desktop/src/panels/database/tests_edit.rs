//! Edit, Duplicate and Delete of saved connections, Save in a tab landing on Query, and
//! `{{` autocomplete in the connection form.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use rigel_model::{DbSpec, Request, RequestKind};
use rigel_secrets::SecretKey;

use super::DatabaseView;
use super::edit::Dialog;
use super::model::Field;
use super::tests_form::{context, open_form, set_field, set_kind, status};
use crate::e2e_tests::{Collection, open_app, open_view, wait_until};
use crate::panels::protocols::tab::ProtoView;

/// Clearing an environment tab's user removes it from the file; a hand-written `*_var` in
/// the same section stays (BUG-021).
#[test]
fn clearing_an_environment_user_removes_it_but_keeps_other_hand_written_keys() {
    let base = rigel_db::ConnectionConfig::from_toml(
        "kind = \"postgres\"\nhost = \"h\"\nuser = \"app\"\n\n[env.prod]\nuser = \"p\"\nuser_var = \"\"\npassword_var = \"PW\"\n",
    )
    .unwrap();
    let mut form_built = rigel_db::ConnectionConfig::from_toml(
        "kind = \"postgres\"\nhost = \"h\"\nuser = \"app\"\n\n[env.prod]\nhost = \"x\"\n",
    )
    .unwrap();
    super::edit::merge_into(&base, &mut form_built);
    let prod = &form_built.env["prod"];
    assert!(!prod.contains_key("user"), "cleared user is gone: {prod:?}");
    assert!(
        !prod.contains_key("user_var"),
        "form marker dropped with it"
    );
    assert_eq!(prod["password_var"].as_str(), Some("PW"));
    assert_eq!(prod["host"].as_str(), Some("x"));
}

fn db_item(conn: &str) -> Request {
    let mut r = Request::new("q", "GET", "");
    r.kind = RequestKind::Db;
    r.db = Some(DbSpec {
        connection: conn.into(),
        sql: String::new(),
        params: Vec::new(),
    });
    r
}

/// A collection (with `rigel.toml`) holding `conns` and `items` (`file`, connection).
fn collection(conns: &[(&str, &str)], items: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
    std::fs::write(d.path().join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    std::fs::create_dir_all(d.path().join("connections/databases")).unwrap();
    for (n, t) in conns {
        std::fs::write(d.path().join(format!("connections/databases/{n}.toml")), t).unwrap();
    }
    for (f, c) in items {
        let mut r = db_item(c);
        r.name = (*f).to_owned();
        rigel_model::fs::save_request(&d.path().join(format!("{f}.req.toml")), &r).unwrap();
    }
    d
}

fn env_file(dir: &std::path::Path, name: &str, vars: &[(&str, &str)]) {
    let mut s = format!("name = \"{name}\"\n");
    for (k, v) in vars {
        s.push_str(&format!(
            "\n[[variables]]\nkey = \"{k}\"\nvalue = \"{v}\"\n"
        ));
    }
    std::fs::create_dir_all(dir.join("environments")).unwrap();
    std::fs::write(dir.join(format!("environments/{name}.toml")), s).unwrap();
}

fn key(dir: &std::path::Path, env: Option<&str>, n: &str) -> SecretKey {
    SecretKey::new(super::conn::secret_scope(dir), env, n)
}

fn secret(dir: &std::path::Path, env: Option<&str>, n: &str) -> Option<String> {
    crate::panels::env::secrets::default_store()
        .get(&key(dir, env, n))
        .unwrap()
}

fn set_secret(dir: &std::path::Path, env: Option<&str>, n: &str, v: &str) {
    crate::panels::env::secrets::default_store()
        .set(&key(dir, env, n), v)
        .unwrap();
}

fn field(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, f: Field) -> String {
    vcx.update(|_, cx| {
        view.read(cx).form.as_ref().unwrap().inputs[&f]
            .read(cx)
            .value()
            .to_string()
    })
}

fn open_edit(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) {
    let n = name.to_owned();
    vcx.update(|w, cx| view.update(cx, |v, cx| v.open_edit(&n, w, cx)));
    wait_until(vcx, "the edit form", |c| {
        view.read_with(c, |v, _| v.form.as_ref().is_some_and(|f| f.edit.is_some()))
    });
}

fn loaded(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) {
    wait_until(vcx, "listed", |c| view.read_with(c, |v, _| v.loaded));
}

const PG: &str = "kind = \"postgres\"\nhost = \"db.local\"\nport = 5432\ndatabase = \"shop\"\n\
user_var = \"DB_PG_USER\"\npassword_var = \"DB_PG_PASSWORD\"\nenvironments = [\"dev\"]\n\
max_rows = 500\n\n[options]\napplication_name = \"rigel\"\n";

/// Edit opens the form prefilled from the file (credentials empty, "keep" hint); Save
/// writes the change back and keeps what the form does not show and the saved secrets.
#[gpui::test]
async fn edit_prefills_from_the_file_and_saves_back(cx: &mut TestAppContext) {
    let d = collection(&[("pg", PG)], &[]);
    env_file(d.path(), "dev", &[]);
    env_file(d.path(), "staging", &[]);
    set_secret(d.path(), None, "DB_PG_USER", "ada");
    set_secret(d.path(), None, "DB_PG_PASSWORD", "pw");
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(d.path()), cx));
    loaded(&view, vcx);
    open_edit(&view, vcx, "pg");
    assert_eq!(field(&view, vcx, Field::Name), "pg");
    assert_eq!(field(&view, vcx, Field::Host), "db.local");
    assert_eq!(field(&view, vcx, Field::Port), "5432");
    assert_eq!(field(&view, vcx, Field::Database), "shop");
    assert_eq!(field(&view, vcx, Field::User), "");
    assert_eq!(field(&view, vcx, Field::Password), "");
    view.read_with(vcx, |v, _| {
        let f = v.form.as_ref().unwrap();
        assert_eq!(f.kind, "postgres");
        assert_eq!(f.environments, ["dev"]);
        assert!(f.tabs.tab.is_none() && !f.existing_secret);
        for x in [Field::User, Field::Password] {
            assert_eq!(super::edit::form_hint(f, x, false), super::model::KEEP_HINT);
        }
        assert_ne!(
            super::edit::form_hint(f, Field::Host, false),
            super::model::KEEP_HINT
        );
    });
    // A new host; credentials left empty. The legacy tag is kept as written.
    set_field(&view, vcx, Field::Host, "db.internal");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        status(&view, c)
            .0
            .starts_with("Saved connections/databases/pg.toml")
    });
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(d.path()), "pg").unwrap();
    assert_eq!(cfg.host.as_deref(), Some("db.internal"));
    assert_eq!(cfg.environments, ["dev"]);
    assert_eq!(cfg.user_var.as_deref(), Some("DB_PG_USER"));
    assert_eq!(cfg.password_var.as_deref(), Some("DB_PG_PASSWORD"));
    assert_eq!(cfg.max_rows, 500);
    assert_eq!(
        cfg.options.get("application_name").map(String::as_str),
        Some("rigel")
    );
    assert_eq!(secret(d.path(), None, "DB_PG_USER").as_deref(), Some("ada"));
    assert_eq!(
        secret(d.path(), None, "DB_PG_PASSWORD").as_deref(),
        Some("pw")
    );
    assert!(view.read_with(vcx, |v, _| v.form.is_none()));

    // A typed password replaces the saved one.
    open_edit(&view, vcx, "pg");
    set_field(&view, vcx, Field::Password, "new pw");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved again", |c| {
        c.update(|_, _| secret(d.path(), None, "DB_PG_PASSWORD").as_deref() == Some("new pw"))
    });
}

/// A legacy connection whose host is a `{{variable}}` set per environment file: Edit shows
/// the reference on the Default tab; Save keeps it and the environment files untouched.
#[gpui::test]
async fn edit_keeps_legacy_per_environment_variables(cx: &mut TestAppContext) {
    let cfg = "kind = \"postgres\"\nhost = \"{{orders_db_host}}\"\n\
               password_var = \"DB_ORDERS_PASSWORD\"\n";
    let d = collection(&[("orders", cfg)], &[]);
    env_file(d.path(), "dev", &[("orders_db_host", "dev.db")]);
    env_file(d.path(), "staging", &[("orders_db_host", "stage.db")]);
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(d.path()), cx));
    loaded(&view, vcx);
    open_edit(&view, vcx, "orders");
    assert_eq!(field(&view, vcx, Field::Host), "{{orders_db_host}}");
    view.read_with(vcx, |v, _| {
        let f = v.form.as_ref().unwrap();
        assert!(f.tabs.section_names().is_empty(), "no sections invented");
    });
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        status(&view, c)
            .0
            .starts_with("Saved connections/databases/orders.toml")
    });
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(d.path()), "orders").unwrap();
    assert_eq!(cfg.host.as_deref(), Some("{{orders_db_host}}"));
    assert_eq!(cfg.password_var.as_deref(), Some("DB_ORDERS_PASSWORD"));
    assert!(cfg.env.is_empty());
    let dev = rigel_model::fs::load_environment(&d.path().join("environments/dev.toml")).unwrap();
    assert!(
        dev.variables
            .iter()
            .any(|v| v.key == "orders_db_host" && v.value == "dev.db")
    );
}

/// Renaming asks first (with the number of items), then rewrites every item, moves the
/// keychain entries, removes the old file; a tab using it follows the new name.
#[gpui::test]
async fn rename_rewrites_items_and_moves_keychain_entries(cx: &mut TestAppContext) {
    let d = collection(
        &[
            ("pg", PG),
            ("other", "kind = \"sqlite\"\ndatabase = \":memory:\"\n"),
        ],
        &[("a", "pg"), ("b", "pg"), ("c", "other")],
    );
    env_file(d.path(), "dev", &[]);
    set_secret(d.path(), None, "DB_PG_USER", "ada");
    set_secret(d.path(), Some("dev"), "DB_PG_PASSWORD", "devpw");
    let (view, vcx) = open_view(cx, DatabaseView::new);
    let tab = vcx.update(|w, cx| cx.new(|cx| DatabaseView::new(w, cx)));
    view.update(vcx, |v, cx| v.set_context(context(d.path()), cx));
    vcx.update(|w, cx| {
        tab.update(cx, |v, cx| {
            v.tab_context(context(d.path()), cx);
            v.load_request(&db_item("pg"), w, cx);
        })
    });
    loaded(&view, vcx);
    loaded(&tab, vcx);
    open_edit(&view, vcx, "pg");
    set_field(&view, vcx, Field::Name, "main");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "the rename confirmation", |c| {
        view.read_with(c, |v, _| v.dialog.is_some())
    });
    view.read_with(vcx, |v, _| match &v.dialog {
        Some(Dialog::Rename { old, new, uses }) => {
            assert_eq!((old.as_str(), new.as_str(), *uses), ("pg", "main", 2));
        }
        _ => panic!("a rename dialog"),
    });
    // Nothing is written before it is confirmed.
    assert!(d.path().join("connections/databases/pg.toml").exists());
    view.update(vcx, |v, cx| v.confirm_rename(cx));
    wait_until(vcx, "renamed", |c| {
        status(&view, c).0.starts_with("Renamed pg to main")
    });
    assert_eq!(
        status(&view, vcx).0,
        "Renamed pg to main (2 requests updated)"
    );
    assert!(!d.path().join("connections/databases/pg.toml").exists());
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(d.path()), "main").unwrap();
    assert_eq!(cfg.user_var.as_deref(), Some("DB_MAIN_USER"));
    assert_eq!(cfg.password_var.as_deref(), Some("DB_MAIN_PASSWORD"));
    assert_eq!(cfg.host.as_deref(), Some("db.local"));
    for f in ["a", "b"] {
        let r = rigel_workspace::load_request(&d.path().join(format!("{f}.req.toml"))).unwrap();
        assert_eq!(r.db.unwrap().connection, "main", "{f}");
    }
    let c = rigel_workspace::load_request(&d.path().join("c.req.toml")).unwrap();
    assert_eq!(c.db.unwrap().connection, "other");
    assert_eq!(
        secret(d.path(), None, "DB_MAIN_USER").as_deref(),
        Some("ada")
    );
    assert_eq!(
        secret(d.path(), Some("dev"), "DB_MAIN_PASSWORD").as_deref(),
        Some("devpw")
    );
    assert!(secret(d.path(), None, "DB_PG_USER").is_none());
    assert!(secret(d.path(), Some("dev"), "DB_PG_PASSWORD").is_none());
    // The other tab follows (no missing-connection callout).
    wait_until(vcx, "the tab follows", |c| {
        tab.read_with(c, |v, _| {
            v.active.as_deref() == Some("main") && v.missing_connection().is_none()
        })
    });

    // Cancel keeps everything as it is.
    open_edit(&view, vcx, "main");
    set_field(&view, vcx, Field::Name, "x");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "asked", |c| {
        view.read_with(c, |v, _| v.dialog.is_some())
    });
    view.update(vcx, |v, cx| v.cancel_dialog(cx));
    vcx.run_until_parked();
    assert!(d.path().join("connections/databases/main.toml").exists());
    assert!(!d.path().join("connections/databases/x.toml").exists());
    assert!(view.read_with(vcx, |v, _| v.pending_save.is_none() && v.form.is_some()));
}

/// Delete asks in the app, then removes the file and its keychain entries in every
/// environment; an item using it shows the missing-connection callout.
#[gpui::test]
async fn delete_removes_the_file_and_keychain_entries(cx: &mut TestAppContext) {
    let lite = "kind = \"sqlite\"\ndatabase = \":memory:\"\nuser_var = \"DB_LITE_USER\"\n";
    let d = collection(&[("lite", lite)], &[("a", "lite")]);
    env_file(d.path(), "dev", &[]);
    set_secret(d.path(), None, "DB_LITE_USER", "ada");
    set_secret(d.path(), Some("dev"), "DB_LITE_USER", "dev-ada");
    set_secret(d.path(), Some("dev"), "DB_LITE_PASSWORD", "pw");
    let (view, vcx) = open_view(cx, DatabaseView::new);
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.tab_context(context(d.path()), cx);
            v.load_request(&db_item("lite"), w, cx);
        })
    });
    loaded(&view, vcx);
    // The right-click menu offers it.
    view.update(vcx, |v, cx| {
        v.open_conn_menu(gpui::point(gpui::px(10.), gpui::px(10.)), "lite", cx)
    });
    assert!(view.read_with(vcx, |v, _| v.conn_menu.is_some()));
    view.update(vcx, |v, cx| {
        v.conn_menu = None;
        v.ask_delete("lite", cx)
    });
    wait_until(vcx, "asked", |c| {
        view.read_with(c, |v, _| v.dialog.is_some())
    });
    view.read_with(vcx, |v, _| {
        assert!(matches!(&v.dialog, Some(Dialog::Delete { name, uses: 1 }) if name == "lite"));
    });
    assert!(d.path().join("connections/databases/lite.toml").exists());
    view.update(vcx, |v, cx| v.confirm_delete("lite", cx));
    wait_until(vcx, "deleted", |c| {
        status(&view, c)
            .0
            .starts_with("Deleted databases/lite.toml")
    });
    assert!(!d.path().join("connections/databases/lite.toml").exists());
    for (env, n) in [
        (None, "DB_LITE_USER"),
        (Some("dev"), "DB_LITE_USER"),
        (Some("dev"), "DB_LITE_PASSWORD"),
    ] {
        assert!(secret(d.path(), env, n).is_none(), "{env:?} {n}");
    }
    wait_until(vcx, "missing", |c| {
        view.read_with(c, |v, _| v.missing_connection() == Some("lite"))
    });
    assert_eq!(
        view.read_with(vcx, |v, _| v.tab_notice()).as_deref(),
        Some("Connection 'lite' is not in this project")
    );
}

/// Duplicate writes `<name>-copy` with its own credential names and copies of the values.
#[gpui::test]
async fn duplicate_copies_the_connection_and_its_secrets(cx: &mut TestAppContext) {
    let d = collection(&[("pg", PG)], &[]);
    env_file(d.path(), "dev", &[]);
    set_secret(d.path(), None, "DB_PG_USER", "ada");
    set_secret(d.path(), Some("dev"), "DB_PG_PASSWORD", "devpw");
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(d.path()), cx));
    loaded(&view, vcx);
    view.update(vcx, |v, cx| v.duplicate("pg", cx));
    wait_until(vcx, "listed", |c| {
        view.read_with(c, |v, _| v.conns.iter().any(|(n, _)| n == "pg-copy"))
    });
    let copy = rigel_db::load_connection(&crate::project_ui::conns(d.path()), "pg-copy").unwrap();
    assert_eq!(copy.user_var.as_deref(), Some("DB_PG_COPY_USER"));
    assert_eq!(copy.host.as_deref(), Some("db.local"));
    assert_eq!(
        secret(d.path(), None, "DB_PG_COPY_USER").as_deref(),
        Some("ada")
    );
    assert_eq!(
        secret(d.path(), Some("dev"), "DB_PG_COPY_PASSWORD").as_deref(),
        Some("devpw")
    );
    // The original is untouched.
    assert_eq!(secret(d.path(), None, "DB_PG_USER").as_deref(), Some("ada"));
    assert!(d.path().join("connections/databases/pg.toml").exists());
    // Again: a second copy gets the next name.
    view.update(vcx, |v, cx| v.duplicate("pg", cx));
    wait_until(vcx, "second copy", |c| {
        c.update(|_, _| {
            d.path()
                .join("connections/databases/pg-copy-2.toml")
                .exists()
        })
    });
}

fn open_db_item(app: &Entity<crate::app::AppView>, vcx: &mut VisualTestContext, path: &str) {
    let p = path.to_owned();
    vcx.update(|w, a| app.update(a, |v, cx| v.open_request(&p, w, cx)));
    vcx.run_until_parked();
}

fn sub_title(app: &Entity<crate::app::AppView>, vcx: &mut VisualTestContext) -> String {
    app.read_with(vcx, |a, cx| {
        let titles = a.active_subtab_titles(cx);
        let ix = a.active_proto().unwrap().sub;
        titles[ix.min(titles.len() - 1)].to_owned()
    })
}

/// Save in a database tab's New connection form switches the tab to Query and focuses
/// the editor (the starter SQL waits there).
#[gpui::test]
async fn save_in_a_tab_switches_to_query(cx: &mut TestAppContext) {
    let c = Collection::new();
    let mut r = db_item("");
    r.name = "q".into();
    rigel_model::fs::save_request(&c.dir.join("q.req.toml"), &r).unwrap();
    let (app, vcx) = open_app(cx, &c.dir);
    open_db_item(&app, vcx, "q.req.toml");
    let ProtoView::Db(db) = app.read_with(vcx, |a, _| a.active_proto().unwrap().view.clone())
    else {
        panic!("a database tab")
    };
    app.update(vcx, |a, cx| a.open_proto_sub("Connection", cx));
    vcx.run_until_parked();
    assert_eq!(sub_title(&app, vcx), "Connection");
    open_form(&db, vcx);
    set_kind(&db, vcx, "sqlite");
    set_field(&db, vcx, Field::Name, "local");
    set_field(&db, vcx, Field::File, ":memory:");
    db.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "the Query sub-tab", |c| sub_title(&app, c) == "Query");
    wait_until(vcx, "the editor focused", |c| {
        c.update(|w, cx| db.read(cx).editor.read(cx).is_focused(w))
    });
    db.read_with(vcx, |v, cx| {
        assert_eq!(v.active.as_deref(), Some("local"));
        assert!(!v.editor.read(cx).text().trim().is_empty(), "starter SQL");
    });
}

/// `{{` in the form's Host field lists the environment's variables; Enter inserts one.
/// Password fields never complete.
#[gpui::test]
async fn braces_in_the_host_field_complete_variables(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.env(
        "local",
        &[
            ("base_url", "http://localhost:3000"),
            ("db_host", "127.0.0.1"),
        ],
    );
    let (app, vcx) = open_app(cx, &c.dir);
    let ix = app.read_with(vcx, |v, _| {
        v.ws.as_ref()
            .unwrap()
            .envs
            .iter()
            .position(|e| e.name == "local")
            .unwrap()
    });
    app.update(vcx, |v, cx| v.set_env(Some(ix), cx));
    vcx.update(|w, a| {
        app.update(a, |v, cx| {
            v.toggle_tool(crate::panels::host::Tool::Database, w, cx)
        })
    });
    vcx.run_until_parked();
    let db = app.read_with(vcx, |a, _| a.tools.database.clone());
    open_form(&db, vcx);
    vcx.run_until_parked();
    let host = db.read_with(vcx, |v, _| {
        v.form.as_ref().unwrap().inputs[&Field::Host].clone()
    });
    vcx.update(|w, cx| {
        host.update(cx, |s, cx| {
            s.set_value("", w, cx);
            s.focus(w, cx);
        })
    });
    vcx.run_until_parked();
    vcx.simulate_input("{{");
    vcx.run_until_parked();
    let vc = app.read_with(vcx, |v, _| v.var_complete.clone());
    let shown = vc.read_with(vcx, |v, _| v.shown());
    assert!(
        shown.iter().any(|n| n == "base_url") && shown.iter().any(|n| n == "db_host"),
        "{shown:?}"
    );
    vcx.simulate_input("ba");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(
        host.read_with(vcx, |s, _| s.value().to_string()),
        "{{base_url}}"
    );
    assert!(vc.read_with(vcx, |v, _| v.shown()).is_empty());

    // The password field does not complete.
    let pw = db.read_with(vcx, |v, _| {
        v.form.as_ref().unwrap().inputs[&Field::Password].clone()
    });
    vcx.update(|w, cx| pw.update(cx, |s, cx| s.focus(w, cx)));
    vcx.run_until_parked();
    vcx.simulate_input("{{");
    vcx.run_until_parked();
    assert!(vc.read_with(vcx, |v, _| v.shown()).is_empty());
}

/// "Copy from another collection…": connections of recent collections (this one and
/// missing roots skipped); picking one copies the Default values and the sections of the
/// environments this collection has, never credentials; tags keep only environments that
/// exist here; a name in use becomes `<name>-2`.
#[gpui::test]
async fn copy_from_another_collection_fills_the_form(cx: &mut TestAppContext) {
    let src = collection(
        &[(
            "orders",
            "kind = \"postgres\"\nport = 5432\n\
             database = \"shop\"\nuser_var = \"DB_ORDERS_USER\"\n\
             password_var = \"DB_ORDERS_PASSWORD\"\nenvironments = [\"dev\", \"prod\"]\n\
             max_rows = 500\n\n[options]\napplication_name = \"rigel\"\n\n\
             [env.dev]\nhost = \"dev.shop\"\n\n[env.prod]\nhost = \"prod.shop\"\n",
        )],
        &[],
    );
    std::fs::write(
        src.path().join("rigel.toml"),
        "name = \"Shop\"\nformat = 1\n",
    )
    .unwrap();
    env_file(src.path(), "dev", &[]);
    env_file(src.path(), "prod", &[]);
    set_secret(src.path(), None, "DB_ORDERS_USER", "src-user");
    let here = collection(
        &[("orders", "kind = \"sqlite\"\ndatabase = \":memory:\"\n")],
        &[],
    );
    env_file(here.path(), "dev", &[]);
    env_file(here.path(), "staging", &[]);
    let (view, vcx) = open_view(cx, DatabaseView::new);
    let recent = vec![
        here.path().to_path_buf(),
        src.path().join("gone"),
        src.path().to_path_buf(),
    ];
    vcx.update(|_, cx| super::set_recent_collections(cx, &recent));
    view.update(vcx, |v, cx| {
        v.set_context(
            super::conn::DbContext {
                env_name: Some("staging".into()),
                ..context(here.path())
            },
            cx,
        )
    });
    loaded(&view, vcx);
    open_form(&view, vcx);
    view.update(vcx, |v, cx| v.open_copy_picker(cx));
    wait_until(vcx, "the picker", |c| {
        view.read_with(c, |v, _| v.copy.as_ref().is_some_and(|p| !p.loading))
    });
    view.read_with(vcx, |v, _| {
        let items = &v.copy.as_ref().unwrap().items;
        let names: Vec<_> = items
            .iter()
            .map(|i| (i.name.as_str(), i.collection.as_str()))
            .collect();
        assert_eq!(names, [("orders", "Shop")]);
    });
    vcx.update(|w, cx| view.update(cx, |v, cx| v.fill_from_copy(0, w, cx)));
    assert_eq!(field(&view, vcx, Field::Name), "orders-2");
    assert_eq!(field(&view, vcx, Field::Port), "5432");
    assert_eq!(field(&view, vcx, Field::Database), "shop");
    assert_eq!(field(&view, vcx, Field::User), "");
    assert_eq!(field(&view, vcx, Field::Password), "");
    view.read_with(vcx, |v, _| {
        let f = v.form.as_ref().unwrap();
        assert_eq!(f.kind, "postgres");
        assert_eq!(f.environments, ["dev"], "prod does not exist here");
        assert_eq!(f.copied_from.as_deref(), Some("Shop"));
        assert_eq!(
            super::edit::form_hint(f, Field::Password, false),
            super::copy::COPY_HINT
        );
        assert_eq!(f.tabs.section_names(), ["dev"], "prod does not exist here");
        assert_eq!(f.tabs.override_of("dev", Field::Host), Some("dev.shop"));
    });
    // Nothing connected while reading.
    assert!(view.read_with(vcx, |v, _| v.sessions.values().all(|s| s.db.is_none())));
    // Fill the environment the source has no value for, then save.
    vcx.update(|w, cx| view.update(cx, |v, cx| v.form_tab(Some("staging".into()), w, cx)));
    let host = view.read_with(vcx, |v, _| {
        v.form.as_ref().unwrap().inputs[&Field::Host].clone()
    });
    vcx.update(|w, cx| host.update(cx, |i, cx| i.set_value("stage.here", w, cx)));
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        c.update(|_, _| {
            here.path()
                .join("connections/databases/orders-2.toml")
                .exists()
        })
    });
    let cfg =
        rigel_db::load_connection(&crate::project_ui::conns(here.path()), "orders-2").unwrap();
    assert!(cfg.host.is_none());
    assert_eq!(cfg.env["dev"]["host"].as_str(), Some("dev.shop"));
    assert_eq!(cfg.env["staging"]["host"].as_str(), Some("stage.here"));
    assert!(!cfg.env.contains_key("prod"));
    assert_eq!(cfg.max_rows, 500);
    assert_eq!(
        cfg.options.get("application_name").map(String::as_str),
        Some("rigel")
    );
    assert!(cfg.user_var.is_none() && cfg.password_var.is_none());
    assert!(secret(here.path(), None, "DB_ORDERS_2_USER").is_none());
    // The existing connection is untouched.
    assert_eq!(
        rigel_db::load_connection(&crate::project_ui::conns(here.path()), "orders")
            .unwrap()
            .kind,
        "sqlite"
    );
}
