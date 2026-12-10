//! QA suite I11 (docs/qa/cases/I.md): the Connections window, a grid of the open
//! collection's connections (rows) by environment (columns, the active one first), driven by
//! clicks on its buttons. Local only (SQLite files, a closed port); the live variant against
//! every testenv service is at the end and needs `RIGEL_TEST_SERVICES=1`.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_ui::{click, closed_port, live, palette, shown, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::conn_window::ConnWindow;
use crate::panels::conn_window::probe::Outcome;
use crate::panels::host::Tool;
use rigel_model::connection::Availability;

/// I11 fixture `Shop`: environments `dev` and `prod` (red); `local` (SQLite, every
/// environment), `orders` (SQLite file in dev, another in prod), `dead-pg` (closed port),
/// `staging-only` (no values in dev or prod), an AMQP broker whose password is not in the
/// keychain, a file that does not parse. A recent collection `Billing` is never listed.
fn fixture() -> (Collection, Collection) {
    let shop = Collection::new();
    shop.file("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    shop.env("dev", &[]);
    shop.file(
        "environments/prod.toml",
        "name = \"prod\"\ncolor = \"red\"\n",
    );
    let db = shop.dir.join("shop.sqlite");
    let prod = shop.dir.join("prod.sqlite");
    sqlite_file(&db);
    sqlite_file(&prod);
    shop.file(
        "connections/databases/local.toml",
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", db.to_string_lossy()),
    );
    shop.file(
        "connections/databases/orders.toml",
        format!(
            "kind = \"sqlite\"\n\n[env.dev]\ndatabase = '{}'\n\n[env.prod]\ndatabase = '{}'\n",
            db.to_string_lossy(),
            prod.to_string_lossy()
        ),
    );
    shop.file(
        "connections/databases/staging-only.toml",
        "kind = \"postgres\"\n\n[env.staging]\nhost = \"stage-db\"\n",
    );
    shop.file(
        "connections/databases/dead-pg.toml",
        format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {}\ndatabase = \"x\"\nuser = \"app\"\n",
            closed_port()
        ),
    );
    shop.file(
        "connections/messaging/broken.toml",
        "kind = [\"not a string\"]\n",
    );
    shop.file(
        "connections/messaging/bus.toml",
        "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:5672\"\npassword_var = \"BUS_PASSWORD\"\n",
    );
    crate::trust::WorkspaceTrust::trust_created(&shop.dir);
    let billing = Collection::new();
    billing.file("rigel.toml", "name = \"Billing\"\nformat = 1\n");
    billing.file(
        "connections/databases/ledger.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    (shop, billing)
}

/// An empty SQLite database file (the probe opens files read-only and never creates them).
fn sqlite_file(path: &std::path::Path) {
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

/// The app on `here` (environment `env`), `recent` as recent collections, Connections
/// opened from the palette.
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
    wait_until(vcx, "the grid", |c| win.read_with(c, |w, _| !w.loading()));
    (app, win, vcx)
}

fn cell(
    win: &Entity<ConnWindow>,
    vcx: &mut VisualTestContext,
    name: &str,
    env: &str,
) -> (usize, usize) {
    win.read_with(vcx, |w, _| w.find(name).zip(w.env_col(env)))
        .unwrap_or_else(|| panic!("{name} in {env} is not in the grid"))
}

/// Click the cell's Test button and wait for its result.
fn click_test(
    win: &Entity<ConnWindow>,
    vcx: &mut VisualTestContext,
    name: &str,
    env: &str,
) -> Outcome {
    let (ri, ci) = cell(win, vcx, name, env);
    click(vcx, &format!("conn-test-{ri}-{ci}"));
    let mut out = None;
    wait_until(vcx, "the test result", |c| {
        out = win.read_with(c, |w, _| w.outcome(ri, ci).cloned());
        !matches!(out, None | Some(Outcome::Running))
    });
    out.unwrap()
}

fn rows(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext) -> Vec<String> {
    win.read_with(vcx, |w, _| {
        w.grid().rows.iter().map(|r| r.name.clone()).collect()
    })
}

/// I11.1 the grid: rows are this collection's connections only, columns its environments
/// with the active one first and prod in the production colour; I11.2 Test in a cell;
/// I11.3 a dead server; I11.4 a missing credential (Sign in); I11.5 an unreadable file and
/// a cell the connection isn't set up for have no Test.
#[gpui::test]
async fn qa_i11_grid_and_test_each_cell(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (_app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], Some("prod"));
    assert_eq!(
        rows(&win, vcx),
        [
            "dead-pg",
            "local",
            "orders",
            "staging-only",
            "broken",
            "bus"
        ],
        "only the open project"
    );
    let envs = win.read_with(vcx, |w, _| {
        w.grid()
            .envs
            .iter()
            .map(|e| (e.name.clone().unwrap_or_default(), e.production))
            .collect::<Vec<_>>()
    });
    assert_eq!(envs, [("prod".to_owned(), true), ("dev".to_owned(), false)]);
    for sel in [
        "conn-refresh",
        "conn-test-all",
        "conn-test-every",
        "conn-env-0",
        "conn-env-1",
    ] {
        visible(vcx, sel);
    }

    let ok = click_test(&win, vcx, "local", "prod");
    assert!(ok.text().starts_with("✓ Connected in "), "{ok:?}");
    let ok = click_test(&win, vcx, "orders", "dev");
    assert!(ok.text().starts_with("✓ "), "{ok:?}");
    let (ri, ci) = cell(&win, vcx, "local", "prod");
    visible(vcx, &format!("conn-result-{ri}-{ci}"));
    let dead = click_test(&win, vcx, "dead-pg", "prod");
    assert!(
        dead.text().starts_with("✗ ") && dead.text().contains("Cannot reach the server"),
        "{dead:?}"
    );
    assert!(matches!(
        click_test(&win, vcx, "bus", "dev"),
        Outcome::SignIn(v) if v == ["BUS_PASSWORD"]
    ));
    // Not set up for prod: "— not set up", no Test. A broken file: no Test anywhere.
    let (ri, ci) = cell(&win, vcx, "staging-only", "prod");
    assert_eq!(
        win.read_with(vcx, |w, _| w.grid().rows[ri].cells[ci].availability),
        Availability::NotSetUp
    );
    visible(vcx, &format!("conn-cell-{ri}-{ci}"));
    assert!(!shown(vcx, &format!("conn-test-{ri}-{ci}")));
    let (ri, _) = cell(&win, vcx, "broken", "prod");
    assert!(!shown(vcx, &format!("conn-test-{ri}-0")));
    assert!(!shown(vcx, &format!("conn-test-{ri}-1")));
}

/// I11.6 Test all fills the active environment's column only; Test every environment fills
/// the rest. I11.7 Refresh clears results and re-reads the files (a new file appears).
#[gpui::test]
async fn qa_i11_test_all_and_refresh(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (_app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], Some("dev"));
    click(vcx, "conn-test-all");
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    let done = |win: &Entity<ConnWindow>, vcx: &mut VisualTestContext, ci: usize| {
        win.read_with(vcx, |w, _| {
            (0..w.grid().rows.len())
                .filter(|ri| w.outcome(*ri, ci).is_some())
                .count()
        })
    };
    // dev: dead-pg, local, orders, bus (staging-only isn't set up; broken can't be read).
    assert_eq!(done(&win, vcx, 0), 4);
    assert_eq!(
        done(&win, vcx, 1),
        0,
        "Test all is the active environment only"
    );
    let summary = win.read_with(vcx, |w, _| w.summary_text());
    assert!(
        summary.starts_with("6 connections · 2 environments · 2 connected, 2 failed"),
        "{summary}"
    );
    click(vcx, "conn-test-every");
    wait_until(vcx, "every environment", |c| {
        win.read_with(c, |w, _| !w.busy())
    });
    assert_eq!(done(&win, vcx, 1), 4);

    shop.file(
        "connections/databases/added.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    click(vcx, "conn-refresh");
    wait_until(vcx, "the grid", |c| win.read_with(c, |w, _| !w.loading()));
    assert!(rows(&win, vcx).contains(&"added".to_owned()));
    assert!(
        win.read_with(vcx, |w, _| w.outcome(0, 0).is_none()),
        "Refresh clears earlier results"
    );
}

/// I11.8 A recent collection's connections are not listed (copy one with "Copy from
/// another collection…" in the New connection form instead).
#[gpui::test]
async fn qa_i11_other_collections_are_not_listed(cx: &mut TestAppContext) {
    let (shop, billing) = fixture();
    let (_app, win, vcx) = open_window(cx, &shop, vec![billing.dir.clone()], None);
    assert!(!rows(&win, vcx).contains(&"ledger".to_owned()));
    assert_eq!(win.read_with(vcx, |w, _| w.grid().name.clone()), "Shop");
}

/// I11.9 A collection without saved connections shows the empty state, not a blank grid.
#[gpui::test]
async fn qa_i11_empty_state(cx: &mut TestAppContext) {
    let empty = Collection::new();
    let (_app, win, vcx) = open_window(cx, &empty, Vec::new(), None);
    assert!(rows(&win, vcx).is_empty());
    let summary = win.read_with(vcx, |w, _| w.summary_text());
    assert!(summary.starts_with("0 connections"), "{summary}");
    // Nothing to test, nothing to refresh: those buttons are not drawn.
    for gone in ["conn-test-all", "conn-test-every", "conn-refresh"] {
        assert!(!shown(vcx, gone), "{gone} hidden with 0 connections");
    }
    assert!(shown(vcx, "conn-new-db"), "the picker is the page");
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
        w.grid()
            .rows
            .iter()
            .enumerate()
            .map(|(ri, r)| (r.name.clone(), w.outcome(ri, 0).map(|o| o.text())))
            .collect::<Vec<_>>()
    });
    let text = |n: &str| {
        rows.iter()
            .find(|(name, _)| name == n)
            .and_then(|(_, t)| t.clone())
            .unwrap_or_else(|| panic!("{n} has no result: {rows:?}"))
    };
    // `RIGEL_TEST_LIVE_ONLY=pg,mysql,...`: only these services are running (a partial stack);
    // the others are not checked. Unset: every service.
    let only: Option<Vec<String>> = std::env::var("RIGEL_TEST_LIVE_ONLY")
        .ok()
        .map(|v| v.split(',').map(|x| x.trim().to_owned()).collect());
    let running = |n: &str| {
        only.as_ref()
            .is_none_or(|o| o.iter().any(|x| n == x || n.starts_with(&format!("{x}-"))))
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
    ]
    .into_iter()
    .filter(|n| running(n))
    {
        assert!(text(ok).starts_with("✓ "), "{ok}: {}", text(ok));
    }
    for bad in [
        "pg-wrong-password",
        "mysql-wrong-password",
        "amqp-wrong-password",
    ]
    .into_iter()
    .filter(|n| running(n))
    {
        assert!(text(bad).starts_with("✗ "), "{bad}: {}", text(bad));
        assert!(
            !text(bad).contains("not-the-password"),
            "{bad} leaks the password"
        );
    }
    assert!(text("pg-down").starts_with("✗ "), "{}", text("pg-down"));
}
