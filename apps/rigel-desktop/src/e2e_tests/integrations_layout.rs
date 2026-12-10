//! The New / Edit connection dialog of the Connections sidebar (ADR 0038): the picker with a
//! tab per group opening each kind's existing form, the raw file's save-time checks, and
//! Edit opening the same editor as databases. (The list itself is in `qa_conn_window`.)

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use rigel_integrations::config::{self, FileKind};
use rigel_model::connection::Family;

use super::{init, wait_until};
use crate::panels::conn_window::{ConnWindow, ConnWindowEvent, Here};
use crate::panels::protocols::connections::Fld;

/// The window in a box narrower than usual: buttons must wrap, not run off the edge.
struct Host(Entity<ConnWindow>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(600.)).h(px(760.)).child(self.0.clone())
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A project with environments `dev` and `prod`, and `files`.
fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = tempfile::tempdir().unwrap().keep();
    crate::test_project::make_bare(&root);
    write(&root, "environments/dev.toml", "name = \"dev\"\n");
    write(
        &root,
        "environments/prod.toml",
        "name = \"prod\"\ncolor = \"red\"\n",
    );
    for (rel, text) in files {
        write(&root, rel, text);
    }
    root
}

/// The window on `root`, listed, and the events it emitted.
fn open(
    cx: &mut TestAppContext,
    root: PathBuf,
) -> (
    Entity<ConnWindow>,
    Rc<RefCell<Vec<ConnWindowEvent>>>,
    &mut VisualTestContext,
) {
    init(cx);
    let (host, vcx) = cx.add_window_view(move |window, cx| {
        Host(cx.new(|cx| {
            let mut w = ConnWindow::new(window, cx);
            w.open(
                Some(Here {
                    root,
                    env: Some("dev".into()),
                    scopes: Default::default(),
                    trusted: true,
                }),
                Default::default(),
                false,
                cx,
            );
            w
        }))
    });
    vcx.simulate_resize(size(px(1000.), px(900.)));
    vcx.executor().allow_parking();
    let win = host.read_with(vcx, |h, _| h.0.clone());
    let events: Rc<RefCell<Vec<ConnWindowEvent>>> = Rc::default();
    let e2 = events.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&win, move |_, ev: &ConnWindowEvent, _| {
            e2.borrow_mut().push(ev.clone())
        })
        .detach()
    });
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    (win, events, vcx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
}

fn shown(cx: &mut VisualTestContext, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    redraw(cx);
    let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
    cx.debug_bounds(id)
}

fn click(cx: &mut VisualTestContext, id: &str) {
    let b = shown(cx, id).unwrap_or_else(|| panic!("{id} is not drawn"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn close_forms(win: &Entity<ConnWindow>, cx: &mut VisualTestContext) {
    for f in [Family::Messaging, Family::Storage, Family::Observability] {
        let form = win.read_with(cx, |w, _| w.form(f));
        form.update(cx, |f, cx| f.close_form(cx));
    }
}

fn form_open(win: &Entity<ConnWindow>, cx: &mut VisualTestContext, f: Family) -> bool {
    let form = win.read_with(cx, |w, _| w.form(f));
    form.read_with(cx, |f, _| f.form_open())
}

const ALL_FILES: [(&str, &str); 5] = [
    (
        "connections/databases/orders.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    ),
    (
        "connections/messaging/events.toml",
        "kind = \"kafka\"\nbrokers = \"localhost:9092\"\n",
    ),
    (
        "connections/storage/files.toml",
        "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\nregion = \"us-east-1\"\n\
         bucket = \"uploads\"\naccess_key = \"{{MINIO_USER}}\"\nsecret_key_var = \"MINIO_SECRET\"\n",
    ),
    (
        "connections/observability/logs.toml",
        "kind = \"loki\"\nurl = \"http://localhost:3100\"\n",
    ),
    ("browser.toml", "enabled = true\nheadless = true\n"),
];

/// The picker has a tab per group, each listing its products; Cancel closes the dialog.
#[gpui::test]
fn the_picker_has_a_tab_per_group(cx: &mut TestAppContext) {
    let (win, events, vcx) = open(cx, project(&[]));
    win.update(vcx, |w, cx| w.show_picker(cx));
    assert!(win.read_with(vcx, |w, _| w.picking()));
    let scroll = shown(vcx, "conn-window-scroll").expect("the body");
    for key in ["db", "msg", "s", "o", "b"] {
        let b = shown(vcx, &format!("conn-tab-{key}")).unwrap_or_else(|| panic!("{key} tab"));
        assert!(
            b.right() <= scroll.right() + px(0.5),
            "conn-tab-{key} inside the dialog: {b:?} {scroll:?}"
        );
    }
    for (tab, product) in [
        ("db", "postgres"),
        ("msg", "kafka"),
        ("s", "minio"),
        ("o", "loki"),
        ("b", "browser"),
    ] {
        click(vcx, &format!("conn-tab-{tab}"));
        assert!(
            shown(vcx, &format!("conn-pick-{product}")).is_some(),
            "{product}"
        );
    }
    click(vcx, "conn-new-cancel");
    assert!(!win.read_with(vcx, |w, _| w.picking()));
    assert_eq!(
        events.borrow().last(),
        Some(&ConnWindowEvent::Editor(false))
    );
}

/// New connection opens a picker; each kind opens its existing form (databases: the
/// Database window's, via the app), the browser its settings file.
#[gpui::test]
fn new_connection_opens_each_kinds_form(cx: &mut TestAppContext) {
    let (win, events, vcx) = open(cx, project(&ALL_FILES[..1]));
    for (tab, product, family) in [
        ("msg", "kafka", Family::Messaging),
        ("s", "minio", Family::Storage),
        ("o", "loki", Family::Observability),
    ] {
        win.update(vcx, |w, cx| w.show_picker(cx));
        assert!(win.read_with(vcx, |w, _| w.picking()));
        assert!(shown(vcx, "conn-new-cancel").is_some());
        click(vcx, &format!("conn-tab-{tab}"));
        click(vcx, &format!("conn-pick-{product}"));
        assert!(form_open(&win, vcx, family), "{product} opens its form");
        assert!(
            shown(vcx, "conn-form-save").is_some(),
            "{product} form drawn"
        );
        close_forms(&win, vcx);
    }
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-pick-postgres");
    assert_eq!(
        events.borrow().last(),
        Some(&ConnWindowEvent::Database {
            new: Some("postgres"),
            edit: None
        })
    );
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-tab-b");
    click(vcx, "conn-pick-browser");
    let (item, creating, _, _) = win.read_with(vcx, |w, _| w.file_state()).unwrap();
    assert_eq!((item.kind, creating), (FileKind::Browser, true));
    click(vcx, "conn-file-save");
    wait_until(vcx, "the browser group", |c| {
        win.read_with(c, |w, _| w.file_state().is_none())
    });
    assert!(config::load_browser(&item_root(&win, vcx)).unwrap().enabled);
    wait_until(vcx, "the browser file listed", |c| {
        win.read_with(c, |w, _| w.grid().root.join("browser.toml").exists())
    });
}

fn item_root(win: &Entity<ConnWindow>, cx: &mut VisualTestContext) -> PathBuf {
    win.read_with(cx, |w, _| w.grid().root.clone())
}

/// A raw file is checked before it is written: a name already used in the group, a literal
/// secret; a good one is saved and listed without Refresh.
#[gpui::test]
fn a_new_file_is_checked_before_it_is_written(cx: &mut TestAppContext) {
    let (win, _, vcx) = open(cx, project(&ALL_FILES[3..4]));
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-tab-o");
    click(vcx, "conn-pick-elasticsearch");
    let template = config::template(FileKind::Observability);
    win.update_in(vcx, |w, window, cx| {
        w.type_file("logs", template, window, cx)
    });
    click(vcx, "conn-file-save");
    wait_until(vcx, "the name check", |c| {
        win.read_with(c, |w, _| w.file_state().is_some_and(|s| s.2.is_some()))
    });
    let (_, _, name_err, _) = win.read_with(vcx, |w, _| w.file_state()).unwrap();
    assert!(
        name_err
            .as_deref()
            .is_some_and(|e| e.contains("already exists")),
        "{name_err:?}"
    );
    assert!(
        shown(vcx, "conn-file-name-error").is_some(),
        "shown at the field"
    );

    win.update_in(vcx, |w, window, cx| {
        w.type_file(
            "avatars",
            "kind = \"elasticsearch\"\nsecret = \"hunter2\"\n",
            window,
            cx,
        )
    });
    click(vcx, "conn-file-save");
    wait_until(vcx, "the file check", |c| {
        win.read_with(c, |w, _| w.file_state().is_some_and(|s| s.3.is_some()))
    });
    let (_, _, name_err, err) = win.read_with(vcx, |w, _| w.file_state()).unwrap();
    assert!(name_err.is_none());
    assert!(
        err.as_deref().is_some_and(|e| e.contains("literal secret")),
        "{err:?}"
    );
    assert!(shown(vcx, "conn-file-error").is_some());
    let root = item_root(&win, vcx);
    let path = crate::project_ui::conns(&root).join("observability/avatars.toml");
    assert!(!path.exists(), "nothing written");

    win.update_in(vcx, |w, window, cx| {
        w.type_file("avatars", template, window, cx)
    });
    click(vcx, "conn-file-save");
    wait_until(vcx, "the file written", |_| path.exists());
    wait_until(vcx, "the new row", |c| {
        win.read_with(c, |w, _| w.find("avatars").is_some())
    });
}

/// Edit on a storage row opens the same editor as databases: one set of values; saving
/// keeps what the form does not show and the list follows.
#[gpui::test]
fn storage_connections_use_the_same_editor(cx: &mut TestAppContext) {
    let (win, _, vcx) = open(cx, project(&ALL_FILES[2..3]));
    let ri = win.read_with(vcx, |w, _| w.find("files")).unwrap();
    win.update_in(vcx, |w, window, cx| w.edit_row(ri, window, cx));
    let storage = win.read_with(vcx, |w, _| w.form(Family::Storage));
    let addr = storage
        .read_with(vcx, |p, _| p.form_input(Fld::Addr))
        .unwrap();
    assert_eq!(
        addr.read_with(vcx, |i, _| i.value().to_string()),
        "http://localhost:9000"
    );
    assert!(
        shown(vcx, "conn-env-tab-prod").is_none(),
        "no environment tabs"
    );
    vcx.update(|w, cx| {
        crate::panels::protocols::form::set_text(&addr, "http://{{files_host}}:9000", w, cx)
    });
    let events: Rc<RefCell<Vec<crate::panels::protocols::conn_panel::ConnEvent>>> = Rc::default();
    let e2 = events.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&storage, move |_, ev: &_, _| {
            e2.borrow_mut().push(ev.clone())
        })
        .detach()
    });
    click(vcx, "conn-form-save");
    wait_until(vcx, "saved", |c| {
        !storage.read_with(c, |p, _| p.form_open())
    });
    {
        use crate::panels::protocols::conn_panel::ConnEvent;
        let ev = events.borrow();
        assert_eq!(
            ev.iter().filter(|e| **e == ConnEvent::Saved).count(),
            1,
            "{ev:?}"
        );
    }
    let root = item_root(&win, vcx);
    let text = std::fs::read_to_string(crate::project_ui::conns(&root).join("storage/files.toml"))
        .unwrap();
    let t: toml::Table = text.parse().unwrap();
    assert_eq!(t["endpoint"].as_str(), Some("http://{{files_host}}:9000"));
    assert!(t.get("env").is_none(), "no environment section");
    assert_eq!(t["bucket"].as_str(), Some("uploads"));
    assert_eq!(t["secret_key_var"].as_str(), Some("MINIO_SECRET"));
    assert_eq!(t["access_key"].as_str(), Some("{{MINIO_USER}}"));
    wait_until(vcx, "the list again", |c| {
        win.read_with(c, |w, _| {
            !w.loading() && w.grid().rows[ri].endpoint.contains("files_host")
        })
    });
}

/// In the app: the rail's Connections item shows the sidebar list (no window), + opens the
/// picker dialog, and a database product opens the Database window on its own New connection
/// form.
#[gpui::test]
fn database_opens_the_database_window(cx: &mut TestAppContext) {
    use crate::panels::host::Tool;
    let c = super::Collection::new();
    c.file("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    c.env("dev", &[]);
    let (app, vcx) = super::open_app(cx, &c.dir);
    click(vcx, "rail-connections");
    assert_eq!(app.read_with(vcx, |v, _| v.tools.open), None);
    let win = app.read_with(vcx, |v, _| v.tools.conns.clone());
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    click(vcx, "conn-new");
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(Tool::ConnEdit)
    );
    click(vcx, "conn-pick-sqlite");
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(Tool::Database)
    );
}

/// Opening the window on another project drops what was open for the first: a raw file,
/// a form, the note.
#[gpui::test]
fn opening_another_project_closes_the_editors(cx: &mut TestAppContext) {
    let (win, _, vcx) = open(cx, project(&ALL_FILES));
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-tab-msg");
    click(vcx, "conn-pick-kafka");
    assert!(form_open(&win, vcx, Family::Messaging));
    win.update_in(vcx, |w, window, cx| {
        w.new_file(FileKind::Storage, window, cx)
    });
    assert!(win.read_with(vcx, |w, _| w.file_state()).is_some());
    let b = project(&[]);
    win.update(vcx, |w, cx| {
        w.open(
            Some(Here {
                root: b,
                env: None,
                scopes: Default::default(),
                trusted: true,
            }),
            Default::default(),
            false,
            cx,
        )
    });
    assert!(win.read_with(vcx, |w, _| w.file_state()).is_none());
    assert!(!win.read_with(vcx, |w, _| w.picking()));
    for f in [Family::Messaging, Family::Storage, Family::Observability] {
        assert!(!form_open(&win, vcx, f), "{f:?} form closed");
    }
    assert!(win.read_with(vcx, |w, _| w.note_text()).is_none());
}

/// New connection works while a form or file is open: it closes them and shows the picker.
#[gpui::test]
fn new_connection_closes_an_open_form(cx: &mut TestAppContext) {
    let (win, _, vcx) = open(cx, project(&ALL_FILES[..2]));
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-tab-s");
    click(vcx, "conn-pick-s3");
    assert!(form_open(&win, vcx, Family::Storage));
    win.update(vcx, |w, cx| w.show_picker(cx));
    assert!(win.read_with(vcx, |w, _| w.picking()));
    assert!(!form_open(&win, vcx, Family::Storage));
    assert!(shown(vcx, "conn-tab-s").is_some());
    // From the picker, another kind replaces an open form too.
    click(vcx, "conn-tab-msg");
    click(vcx, "conn-pick-kafka");
    assert!(form_open(&win, vcx, Family::Messaging));
}

/// No project: an empty state says so; no picker with dead buttons.
#[gpui::test]
fn no_project_shows_an_empty_state(cx: &mut TestAppContext) {
    init(cx);
    let (host, vcx) = cx.add_window_view(|window, cx| {
        Host(cx.new(|cx| {
            let mut w = ConnWindow::new(window, cx);
            w.open(None, Default::default(), false, cx);
            w
        }))
    });
    vcx.simulate_resize(size(px(1000.), px(900.)));
    let win = host.read_with(vcx, |h, _| h.0.clone());
    win.update(vcx, |w, cx| w.show_picker(cx));
    assert!(!win.read_with(vcx, |w, _| w.picking()));
    assert!(shown(vcx, "conn-tab-db").is_none());
}

/// A raw file that cannot be read shows why and opens no editor (an empty file could
/// otherwise be saved over it).
#[gpui::test]
fn an_unreadable_file_opens_no_editor(cx: &mut TestAppContext) {
    let root = project(&[(
        "connections/observability/es.toml",
        "kind = \"elasticsearch\"\nurl = \"http://localhost:9200\"\n",
    )]);
    let (win, _, vcx) = open(cx, root.clone());
    let ri = win.read_with(vcx, |w, _| w.find("es")).unwrap();
    std::fs::remove_file(crate::project_ui::conns(&root).join("observability/es.toml")).unwrap();
    win.update_in(vcx, |w, window, cx| w.edit_row(ri, window, cx));
    wait_until(vcx, "the read error", |c| {
        win.read_with(c, |w, _| w.note_text().is_some())
    });
    let (ok, text) = win.read_with(vcx, |w, _| w.note_text()).unwrap();
    assert!(!ok && text.starts_with("Cannot read"), "{text}");
    assert!(win.read_with(vcx, |w, _| w.file_state()).is_none());
}

/// Edit on a database row asks the app to open the Database window on that connection.
#[gpui::test]
fn editing_a_database_names_the_connection(cx: &mut TestAppContext) {
    let (win, events, vcx) = open(cx, project(&ALL_FILES[..1]));
    let ri = win.read_with(vcx, |w, _| w.find("orders")).unwrap();
    win.update_in(vcx, |w, window, cx| w.edit_row(ri, window, cx));
    assert_eq!(
        events.borrow().last(),
        Some(&ConnWindowEvent::Database {
            new: None,
            edit: Some("orders".into())
        })
    );
}
