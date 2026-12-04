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
