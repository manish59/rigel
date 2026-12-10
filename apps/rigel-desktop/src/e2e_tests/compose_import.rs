//! Import connections from a Docker Compose file (ADR 0039), through the New connection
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

fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = tempfile::tempdir().unwrap().keep();
    crate::test_project::make_bare(&root);
    std::fs::create_dir_all(root.join("environments")).unwrap();
    std::fs::write(root.join("environments/dev.toml"), "name = \"dev\"\n").unwrap();
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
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
fn the_preview_lists_known_and_unknown_services(cx: &mut TestAppContext) {
    let root = project(&[("compose.yaml", COMPOSE)]);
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
fn adding_writes_files_and_stores_the_password_in_the_vault(cx: &mut TestAppContext) {
    let root = project(&[("compose.yaml", COMPOSE)]);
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
    assert!(file.contains("password_var = \"DB_PASSWORD\""), "{file}");
    assert!(!file.contains("pg-secret-value"), "{file}");
    let broker = read(&root, "messaging/broker.toml");
    assert!(broker.contains("brokers = \"localhost:9094\""), "{broker}");
    let (store, scope) = crate::panels::env::secrets::store_for(&root);
    let stored = store
        .get(&SecretKey::new(&scope, None, "DB_PASSWORD"))
        .unwrap();
    assert_eq!(stored.as_deref(), Some("pg-secret-value"));
    let note = win.read_with(vcx, |w, _| w.note_text()).unwrap();
    assert!(note.0 && note.1.contains("Added 2 connections"), "{note:?}");
    assert!(!note.1.contains("pg-secret-value"));
}

/// A name that exists is refused where it is typed and nothing is written.
#[gpui::test]
fn a_name_that_clashes_is_refused(cx: &mut TestAppContext) {
    let root = project(&[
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
