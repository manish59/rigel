//! Import connections from a Docker Compose file (ADR 0042), through the New connection
//! dialog: the preview, name checks, and the files and vault entries it writes.

use std::path::{Path, PathBuf};

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use rigel_secrets::SecretKey;

use super::{init, wait_until};
use crate::panels::conn_window::{ConnWindow, Here};

struct Host(Entity<ConnWindow>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(700.)).h(px(900.)).child(self.0.clone())
    }
}

const COMPOSE: &str = r#"
services:
  db:
    image: postgres:16
    ports: ["55432:5432"]
    environment:
      POSTGRES_USER: orders
      POSTGRES_PASSWORD: pg-secret-value
      POSTGRES_DB: ordersdb
  web:
    image: nginx:1.27
    ports: ["8080:80"]
  broker:
    image: bitnami/kafka:3.7
    ports: ["9094:9094"]
    environment:
      KAFKA_CFG_ADVERTISED_LISTENERS: EXTERNAL://localhost:9094
"#;

/// A project folder; the `TempDir` must stay alive as long as the test uses it.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    crate::test_project::make_bare(&root);
    std::fs::create_dir_all(root.join("environments")).unwrap();
    std::fs::write(root.join("environments/dev.toml"), "name = \"dev\"\n").unwrap();
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    (tmp, root)
}

fn open(cx: &mut TestAppContext, root: PathBuf) -> (Entity<ConnWindow>, &mut VisualTestContext) {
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
    vcx.simulate_resize(size(px(1000.), px(1000.)));
    vcx.executor().allow_parking();
    let win = host.read_with(vcx, |h, _| h.0.clone());
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    (win, vcx)
}

fn shown(cx: &mut VisualTestContext, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
    cx.debug_bounds(id)
}

fn click(cx: &mut VisualTestContext, id: &str) {
    let b = shown(cx, id).unwrap_or_else(|| panic!("{id} is not drawn"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn start(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext) {
    win.update(vcx, |w, cx| w.show_picker(cx));
    click(vcx, "conn-import-compose");
    wait_until(vcx, "the services", |c| {
        win.read_with(c, |w, _| w.composing() && !w.compose_busy())
    });
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join("connections").join(rel)).unwrap()
}

/// The preview lists every service: known ones ticked, unknown ones greyed and never ticked.
#[gpui::test]
#[ignore = "compose import hidden (owner, 2026-12-11)"]
fn the_preview_lists_known_and_unknown_services(cx: &mut TestAppContext) {
    let (_tmp, root) = project(&[("compose.yaml", COMPOSE)]);
    let (win, vcx) = open(cx, root);
    start(&win, vcx);
    let rows = win.read_with(vcx, |w, _| w.compose_rows());
    assert_eq!(
        rows,
        vec![
            ("db".into(), true, true, Some("localhost:55432".into())),
            ("web".into(), false, false, None),
            ("broker".into(), true, true, Some("localhost:9094".into())),
        ]
    );
    assert!(shown(vcx, "compose-chk-0").is_some());
    // Unknown services have no tick box.
    assert!(shown(vcx, "compose-chk-1").is_none());
    assert!(shown(vcx, "compose-host-name-0").is_some());
    click(vcx, "compose-cancel");
    assert!(!win.read_with(vcx, |w, _| w.composing()));
}

/// Adding writes the files and the vault entry; no file holds the password.
#[gpui::test]
#[ignore = "compose import hidden (owner, 2026-12-11)"]
fn adding_writes_files_and_stores_the_password_in_the_vault(cx: &mut TestAppContext) {
    let (_tmp, root) = project(&[("compose.yaml", COMPOSE)]);
    let (win, vcx) = open(cx, root.clone());
    start(&win, vcx);
    click(vcx, "compose-create");
    wait_until(vcx, "the connections", |c| {
        win.read_with(c, |w, _| {
            !w.composing() && !w.loading() && w.find("db").is_some() && w.find("broker").is_some()
        })
    });
    let file = read(&root, "databases/db.toml");
    assert!(file.contains("kind = \"postgres\""), "{file}");
    assert!(file.contains("port = 55432"), "{file}");
    assert!(file.contains("password_var = \"DB_DB_PASSWORD\""), "{file}");
    assert!(!file.contains("pg-secret-value"), "{file}");
    let broker = read(&root, "messaging/broker.toml");
    assert!(broker.contains("brokers = \"localhost:9094\""), "{broker}");
    let (store, scope) = crate::panels::env::secrets::store_for(&root);
    let stored = store
        .get(&SecretKey::new(&scope, None, "DB_DB_PASSWORD"))
        .unwrap();
    assert_eq!(stored.as_deref(), Some("pg-secret-value"));
    let note = win.read_with(vcx, |w, _| w.note_text()).unwrap();
    assert!(note.0 && note.1.contains("Added 2 connections"), "{note:?}");
    assert!(!note.1.contains("pg-secret-value"));
}

/// The sidebar's Import button opens the screen; a compose file and a separate `.env` file
/// (outside the project, as a user may pick) are previewed, imported, and the password lands
/// in the vault, never in a file. Nothing of the `.env` stays on screen afterwards.
#[gpui::test]
#[ignore = "compose import hidden (owner, 2026-12-11)"]
fn the_sidebar_import_button_reads_a_compose_file_and_a_separate_env_file(cx: &mut TestAppContext) {
    use super::qa_ui::click as app_click;
    let c = super::Collection::new();
    c.file("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    c.env("dev", &[]);
    c.file(
        "compose.yaml",
        "services:\n  db:\n    image: postgres:16\n    ports: ['${PGPORT}:5432']\n    environment:\n      POSTGRES_USER: app\n      POSTGRES_PASSWORD: ${PGPASS}\n  mail:\n    image: axllent/mailpit\n    ports: ['1025:1025']\n",
    );
    // The .env beside the file says one thing; the picked file (elsewhere) another.
    c.file(".env", "PGPORT=5000\nPGPASS=beside-value\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let qa = elsewhere.path().join(".env.qa");
    std::fs::write(&qa, "PGPORT=5099\nPGPASS=qa-env-value\n").unwrap();
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (app, vcx) = super::open_app(cx, &c.dir);
    app_click(vcx, "rail-connections");
    let win = app.read_with(vcx, |v, _| v.tools.conns.clone());
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    app_click(vcx, "conn-import");
    wait_until(vcx, "the services", |c| {
        win.read_with(c, |w, _| w.composing() && !w.compose_busy())
    });
    let rows = win.read_with(vcx, |w, _| w.compose_rows());
    assert_eq!(rows[0].3.as_deref(), Some("localhost:5000"), "{rows:?}");
    assert!(shown(vcx, "compose-file-line").is_some());
    assert!(shown(vcx, "compose-env-line").is_some());
    // Pick the other .env file.
    win.update_in(vcx, |w, window, cx| {
        w.use_dotenv(Some(qa.clone()), window, cx)
    });
    wait_until(vcx, "the services again", |c| {
        win.read_with(c, |w, _| w.composing() && !w.compose_busy())
    });
    let rows = win.read_with(vcx, |w, _| w.compose_rows());
    assert_eq!(rows[0].3.as_deref(), Some("localhost:5099"), "{rows:?}");
    assert_eq!(rows[1].3.as_deref(), Some("localhost:1025"));
    app_click(vcx, "compose-create");
    wait_until(vcx, "the connections", |c| {
        win.read_with(c, |w, _| {
            !w.composing() && !w.loading() && w.find("db").is_some() && w.find("mail").is_some()
        })
    });
    // Nothing of the files stays on the screen.
    assert!(!win.read_with(vcx, |w, _| w.compose_holds_values()));
    assert!(win.read_with(vcx, |w, _| w.compose_env_choice()).is_none());
    // The password is in the vault, not in any file of the project; the picked path is
    // nowhere in the project.
    let (store, scope) = crate::panels::env::secrets::store_for(&c.dir);
    let key = SecretKey::new(&scope, None, "DB_DB_PASSWORD");
    assert_eq!(store.get(&key).unwrap().as_deref(), Some("qa-env-value"));
    let db = std::fs::read_to_string(c.dir.join("connections/databases/db.toml")).unwrap();
    assert!(db.contains("port = 5099") && db.contains("password_var = \"DB_DB_PASSWORD\""));
    let mail = std::fs::read_to_string(c.dir.join("connections/messaging/mail.toml")).unwrap();
    assert!(mail.contains("kind = \"smtp\""), "{mail}");
    let qa_path = qa.to_string_lossy().into_owned();
    for f in walk(&c.dir) {
        if f.file_name().is_some_and(|n| n == ".env") {
            continue; // the project's own .env, as the person wrote it
        }
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        assert!(
            !text.contains("qa-env-value"),
            "{} holds a .env value",
            f.display()
        );
        assert!(
            !text.contains(&qa_path),
            "{} holds the .env path",
            f.display()
        );
    }
    let _ = store.delete(&key);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// Cancel drops everything read, the `.env` choice included.
#[gpui::test]
#[ignore = "compose import hidden (owner, 2026-12-11)"]
fn cancel_forgets_the_files_and_the_env_choice(cx: &mut TestAppContext) {
    let (_tmp, root) = project(&[("compose.yaml", COMPOSE)]);
    let (win, vcx) = open(cx, root);
    start(&win, vcx);
    assert!(win.read_with(vcx, |w, _| w.compose_holds_values()));
    click(vcx, "compose-cancel");
    assert!(!win.read_with(vcx, |w, _| w.composing()));
    assert!(!win.read_with(vcx, |w, _| w.compose_holds_values()));
}

/// A name that exists is refused where it is typed and nothing is written.
#[gpui::test]
#[ignore = "compose import hidden (owner, 2026-12-11)"]
fn a_name_that_clashes_is_refused(cx: &mut TestAppContext) {
    let (_tmp, root) = project(&[
        ("compose.yaml", COMPOSE),
        (
            "connections/messaging/db.toml",
            "kind = \"kafka\"\nbrokers = \"localhost:9092\"\n",
        ),
    ]);
    let (win, vcx) = open(cx, root.clone());
    start(&win, vcx);
    click(vcx, "compose-chk-2");
    assert!(
        shown(vcx, "compose-name-error-0").is_some(),
        "name error shown"
    );
    click(vcx, "compose-create");
    assert_eq!(
        win.read_with(vcx, |w, _| w.compose_error()).as_deref(),
        Some("Fix the names marked in red.")
    );
    assert!(!root.join("connections/databases/db.toml").exists());
    // Renaming it fixes it.
    win.update_in(vcx, |w, window, cx| {
        w.compose_name(0, "orders-db", window, cx)
    });
    click(vcx, "compose-create");
    wait_until(vcx, "the connection", |c| {
        win.read_with(c, |w, _| !w.composing() && w.find("orders-db").is_some())
    });
    assert!(root.join("connections/databases/orders-db.toml").is_file());
}

/// Every database file the import writes loads as the Database window and `rigel db` read it.
#[test]
fn database_files_load_as_connection_configs() {
    let yaml = r#"
services:
  pg: {image: postgres, ports: ["5432:5432"], environment: {POSTGRES_PASSWORD: a}}
  my: {image: mysql, ports: ["3306:3306"], environment: {MYSQL_ROOT_PASSWORD: a}}
  ma: {image: mariadb, ports: ["3307:3306"], environment: {MARIADB_ROOT_PASSWORD: a}}
  ms: {image: "mcr.microsoft.com/mssql/server:2022", ports: ["1433:1433"], environment: {MSSQL_SA_PASSWORD: a}}
  mo: {image: mongo, ports: ["27017:27017"]}
  re: {image: redis, ports: ["6379:6379"]}
  dy: {image: amazon/dynamodb-local, ports: ["8000:8000"]}
"#;
    let c = rigel_import::compose::parse("c.yaml", yaml, &[], "", &|_| None).unwrap();
    assert_eq!(c.services.len(), 7);
    for s in &c.services {
        let d = rigel_import::compose::build(
            s,
            &s.service,
            rigel_import::compose::HostChoice::Localhost,
            false,
        )
        .unwrap();
        let text = toml::to_string(&d.table).unwrap();
        let cfg = rigel_db::config::ConnectionConfig::from_toml(&text)
            .unwrap_or_else(|e| panic!("{}: {e}\n{text}", s.service));
        assert_eq!(cfg.kind, d.kind);
        assert!(cfg.missing_required().is_empty(), "{}: {text}", s.service);
    }
}
