//! QA suite I11 (docs/qa/cases/I.md): the Connections window driven by clicks on its
//! buttons. Local only (SQLite file, a closed port); the live variant against every testenv
//! service is at the end and needs `RIGEL_TEST_SERVICES=1`.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_ui::{click, closed_port, live, palette, svc, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::conn_window::ConnWindow;
use crate::panels::conn_window::probe::{Outcome, SIGN_IN};
use crate::panels::host::Tool;

/// I11 fixture: `Shop` (open) with a SQLite file and a dead Postgres; `Billing` (recent)
/// with a SQLite file, an AMQP broker whose password is not in the keychain, and a file
/// that does not parse.
fn fixture() -> (Collection, Collection) {
    let shop = Collection::new();
    shop.file("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    let db = shop.dir.join("shop.sqlite");
    rusqlite_free_create(&db);
    shop.file(
        "databases/local.toml",
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", db.to_string_lossy()),
    );
    shop.file(
        "databases/dead-pg.toml",
        format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {}\ndatabase = \"x\"\nuser = \"app\"\n",
            closed_port()
        ),
    );
    let billing = Collection::new();
    billing.file("rigel.toml", "name = \"Billing\"\nformat = 1\n");
    let bdb = billing.dir.join("billing.sqlite");
    rusqlite_free_create(&bdb);
    billing.file(
        "databases/ledger.toml",
        format!(
            "kind = \"sqlite\"\ndatabase = '{}'\n",
            bdb.to_string_lossy()
        ),
    );
    billing.file("messaging/broken.toml", "kind = [\"not a string\"]\n");
    billing.file(
        "messaging/orders.toml",
        "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:5672\"\npassword_var = \"ORDERS_PASSWORD\"\n",
    );
    crate::trust::WorkspaceTrust::trust_created(&billing.dir);
    (shop, billing)
}

/// An empty SQLite database file (the probe opens files read-only and never creates them).
fn rusqlite_free_create(path: &std::path::Path) {
    let cfg = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\nallow_writes = true\n",
        path.to_string_lossy()
    ))
    .unwrap();
    let ctx = crate::panels::database::conn::DbContext {
        root: path.parent().unwrap().to_path_buf(),
        scopes: rigel_script::VariableScopes::default(),
        env_name: None,
        production: false,
        trusted: true,
    };
    crate::exec::runtime().block_on(async {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let db = crate::panels::database::conn::open(&ctx, &cfg, true, false, flag)
            .await
            .unwrap();
        db.execute("CREATE TABLE t (id INTEGER)", &[])
            .await
            .unwrap();
        db.close().await.unwrap();
    });
}

/// The app on `here`, `recent` as recent collections, Connections opened from the palette.
fn open_window<'a>(
    cx: &'a mut TestAppContext,
    here: &Collection,
    recent: Vec<std::path::PathBuf>,
    env: Option<&str>,
) -> (
    Entity<AppView>,
    Entity<ConnWindow>,
    &'a mut VisualTestContext,
) {
    let (app, vcx) = open_app(cx, &here.dir);
    app.update(vcx, |v, _| v.settings.recent = recent);
    if let Some(e) = env {
        super::qa_live::select_env(&app, vcx, e);
    }
    palette(&app, vcx, "Connections:");
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(Tool::Connections)
    );
    let win = app.read_with(vcx, |v, _| v.tools.conns.clone());
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    (app, win, vcx)
}

fn row_id(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext, coll: &str, name: &str) -> usize {
    let (gi, ri) = win
        .read_with(vcx, |w, _| w.find(coll, name))
        .unwrap_or_else(|| panic!("{coll}/{name} is not listed"));
    gi * 10_000 + ri
}

/// Click the row's Test button and wait for its result.
fn click_test(
    win: &Entity<ConnWindow>,
    vcx: &mut VisualTestContext,
    coll: &str,
    name: &str,
) -> Outcome {
    let id = row_id(win, vcx, coll, name);
    let (gi, ri) = (id / 10_000, id % 10_000);
    click(vcx, &format!("conn-test-{id}"));
    let mut out = None;
    wait_until(vcx, "the test result", |c| {
        out = win.read_with(c, |w, _| w.outcome(gi, ri).cloned());
        !matches!(out, None | Some(Outcome::Running))
    });
    out.unwrap()
}

fn names(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext) -> Vec<(String, Vec<String>)> {
    win.read_with(vcx, |w, _| {
        w.groups()
            .iter()
            .map(|g| {
                (
                    g.name.clone(),
                    g.rows.iter().map(|r| r.name.clone()).collect(),
                )
            })
            .collect()
    })
}

/// I11.1 lists every connection grouped by collection; I11.2 Test on a working row;
/// I11.3 Test on a dead server; I11.4 missing credential; I11.5 unreadable file.
#[gpui::test]
async fn qa_i11_list_and_test_each_row(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (_app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], None);
    assert_eq!(
        names(&win, vcx),
        [
            (
                "Shop".to_owned(),
                vec!["dead-pg".to_owned(), "local".to_owned()]
            ),
            (
                "Billing".to_owned(),
                vec![
                    "ledger".to_owned(),
                    "broken".to_owned(),
                    "orders".to_owned()
                ]
            ),
        ]
    );
    // The bar: Refresh and Test all are on screen.
    visible(vcx, "conn-refresh");
    visible(vcx, "conn-test-all");

    let ok = click_test(&win, vcx, "Shop", "local");
    assert!(ok.text().starts_with("✓ Connected in "), "{ok:?}");
    let ok = click_test(&win, vcx, "Billing", "ledger");
    assert!(ok.text().starts_with("✓ "), "{ok:?}");
    let dead = click_test(&win, vcx, "Shop", "dead-pg");
    assert!(
        dead.text().starts_with("✗ ") && dead.text().contains("Cannot reach the server"),
        "{dead:?}"
    );
    assert_eq!(click_test(&win, vcx, "Billing", "orders").text(), SIGN_IN);
    // A file that does not parse has no Test button; its row says why.
    let id = row_id(&win, vcx, "Billing", "broken");
    assert!(
        !super::qa_ui::shown(vcx, &format!("conn-test-{id}")),
        "a broken file must not offer Test"
    );
}

/// I11.6 Test all finishes every row; the summary counts them. I11.7 Refresh clears
/// results and re-reads the files (a new file appears).
#[gpui::test]
async fn qa_i11_test_all_and_refresh(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (_app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], None);
    click(vcx, "conn-test-all");
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    let done = win.read_with(vcx, |w, _| {
        w.groups()
            .iter()
            .enumerate()
            .flat_map(|(gi, g)| (0..g.rows.len()).map(move |ri| (gi, ri)))
            .filter(|&(gi, ri)| w.outcome(gi, ri).is_some())
            .count()
    });
    assert_eq!(done, 5, "every row has a result after Test all");
    let summary = win.read_with(vcx, |w, _| w.e2e_summary());
    let all = win.read_with(vcx, |w, _| {
        (0..2)
            .flat_map(|gi| (0..3).map(move |ri| (gi, ri)))
            .map(|(gi, ri)| format!("{gi}/{ri}: {:?}", w.outcome(gi, ri)))
            .collect::<Vec<_>>()
    });
    assert!(
        summary.starts_with("5 connections in 2 collections · 2 connected, 2 failed"),
        "{summary}: {all:?}"
    );

    shop.file(
        "databases/added.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    click(vcx, "conn-refresh");
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    assert!(names(&win, vcx)[0].1.contains(&"added".to_owned()));
    assert!(
        win.read_with(vcx, |w, _| w.outcome(0, 0).is_none()),
        "Refresh clears earlier results"
    );
}

/// I11.8 Open collection on a row of another collection switches the app to it and
/// closes the window.
#[gpui::test]
async fn qa_i11_open_collection_button(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], None);
    // The open collection's rows have no Open button; the other's do.
    let here = row_id(&win, vcx, "Shop", "local");
    assert!(!super::qa_ui::shown(vcx, &format!("conn-open-{here}")));
    let there = row_id(&win, vcx, "Billing", "ledger");
    click(vcx, &format!("conn-open-{there}"));
    let target = rigel_model::portable::canonicalize(&billing.dir).unwrap();
    wait_until(vcx, "the other collection", |c| {
        app.read_with(c, |v, _| {
            v.tools.open.is_none() && v.ws.as_ref().is_some_and(|w| w.root == target)
        })
    });
}

/// I11.9 A collection without saved connections shows the empty state, not a blank list.
#[gpui::test]
async fn qa_i11_empty_state(cx: &mut TestAppContext) {
    let empty = Collection::new();
    let (_app, win, vcx) = open_window(cx, &empty, Vec::new(), None);
    assert!(names(&win, vcx).iter().all(|(_, rows)| rows.is_empty()));
    let summary = win.read_with(vcx, |w, _| w.e2e_summary());
    assert!(summary.starts_with("0 connections"), "{summary}");
    // Test all on nothing does nothing and does not hang.
    click(vcx, "conn-test-all");
    assert!(!win.read_with(vcx, |w, _| w.busy()));
}

/// I11.10 (live) Test all across every testenv service: databases and brokers connect,
/// wrong password and stopped server fail with the driver's message.
#[gpui::test]
async fn qa_i11_live_test_all_services(cx: &mut TestAppContext) {
    if !live("qa_i11_live_test_all_services") {
        return;
    }
    let c = super::qa_live::testenv_collection();
    let (_app, win, vcx) = open_window(cx, &c, Vec::new(), Some("qa"));
    click(vcx, "conn-test-all");
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    let rows = win.read_with(vcx, |w, _| {
        let g = &w.groups()[0];
        g.rows
            .iter()
            .enumerate()
            .map(|(ri, r)| (r.name.clone(), w.outcome(0, ri).map(|o| o.text())))
            .collect::<Vec<_>>()
    });
    let text = |n: &str| {
        rows.iter()
            .find(|(name, _)| name == n)
            .and_then(|(_, t)| t.clone())
            .unwrap_or_else(|| panic!("{n} has no result: {rows:?}"))
    };
    for ok in [
        "pg",
        "mysql",
        "mssql",
        "mongo",
        "redis",
        "dynamo",
        "amqp",
        "kafka",
        "mqtt",
        "nats",
        "redis-bus",
    ] {
        assert!(text(ok).starts_with("✓ "), "{ok}: {}", text(ok));
    }
    for bad in [
        "pg-wrong-password",
        "mysql-wrong-password",
        "amqp-wrong-password",
    ] {
        assert!(text(bad).starts_with("✗ "), "{bad}: {}", text(bad));
        assert!(
            !text(bad).contains("not-the-password"),
            "{bad} leaks the password"
        );
    }
    assert!(text("pg-down").starts_with("✗ "), "{}", text("pg-down"));
    let _ = svc;
}
