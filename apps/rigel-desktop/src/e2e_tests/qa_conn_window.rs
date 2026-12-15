//! QA suite I11 (docs/qa/cases/I.md): the Connections section of the left sidebar (ADR 0038),
//! a tree of the open project's connections by kind, driven by clicks on its icon buttons.
//! Local only (SQLite files, a closed port); the live variant against every testenv service
//! is at the end and needs `RIGEL_TEST_SERVICES=1`.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_ui::{click, closed_port, live, shown, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::conn_window::ConnWindow;
use crate::panels::conn_window::probe::Outcome;

/// I11 fixture `Shop`: environments `dev` and `prod` (red); `local` (SQLite), `orders`
/// (another SQLite file), `dead-pg` (closed port), an AMQP broker whose password is not in
/// the keychain, a file that does not parse.
fn fixture() -> Collection {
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
            "kind = \"sqlite\"\ndatabase = '{}'\n",
            prod.to_string_lossy()
        ),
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
    shop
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

/// The app on `here` (environment `env`), the Connections section shown.
fn open_section<'a>(
    cx: &'a mut TestAppContext,
    here: &Collection,
    env: Option<&str>,
) -> (
    Entity<AppView>,
    Entity<ConnWindow>,
    &'a mut VisualTestContext,
) {
    let (app, vcx) = open_app(cx, &here.dir);
    if let Some(e) = env {
        super::qa_live::select_env(&app, vcx, e);
    }
    app.update(vcx, |v, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        None,
        "no window opens"
    );
    let win = app.read_with(vcx, |v, _| v.tools.conns.clone());
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    (app, win, vcx)
}

fn row(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext, name: &str) -> usize {
    win.read_with(vcx, |w, _| w.find(name))
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

/// Click the row's test icon and wait for its result.
fn click_test(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext, name: &str) -> Outcome {
    let ri = row(win, vcx, name);
    click(vcx, &format!("conn-test-{ri}"));
    let mut out = None;
    wait_until(vcx, "the test result", |c| {
        out = win.read_with(c, |w, _| w.outcome(ri).cloned());
        !matches!(out, None | Some(Outcome::Running))
    });
    out.unwrap()
}

fn rows(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext) -> Vec<String> {
    win.read_with(vcx, |w, _| {
        w.grid().rows.iter().map(|r| r.name.clone()).collect()
    })
}

/// I11.1 the list: this project's connections only, with test and edit icons; I11.2 Test a
/// row; I11.3 a dead server; I11.4 a missing credential (Sign in); I11.5 an unreadable file
/// has no Test.
#[gpui::test]
async fn qa_i11_list_and_test_each_row(cx: &mut TestAppContext) {
    let shop = fixture();
    let (_app, win, vcx) = open_section(cx, &shop, Some("prod"));
    assert_eq!(
        rows(&win, vcx),
        ["dead-pg", "local", "orders", "broken", "bus"]
    );
    for sel in [
        "conn-test-all",
        "conn-new",
        "conn-group-db",
        "conn-group-msg",
        "conn-test-group-db",
    ] {
        visible(vcx, sel);
    }
    let ok = click_test(&win, vcx, "local");
    assert!(ok.text().starts_with("✓ Connected in "), "{ok:?}");
    let ri = row(&win, vcx, "local");
    visible(vcx, &format!("conn-dot-{ri}"));
    visible(vcx, &format!("conn-edit-{ri}"));
    let dead = click_test(&win, vcx, "dead-pg");
    assert!(
        dead.text().starts_with("✗ ") && dead.text().contains("Cannot reach the server"),
        "{dead:?}"
    );
    assert!(matches!(
        click_test(&win, vcx, "bus"),
        Outcome::SignIn(v) if v == ["BUS_PASSWORD"]
    ));
    let ri = row(&win, vcx, "broken");
    assert!(!shown(vcx, &format!("conn-test-{ri}")));
    visible(vcx, &format!("conn-edit-{ri}"));
}

/// I11.6 A group's test fills only that group; Test all fills every row; a group folds.
#[gpui::test]
async fn qa_i11_test_all_group_and_fold(cx: &mut TestAppContext) {
    let shop = fixture();
    let (_app, win, vcx) = open_section(cx, &shop, None);
    click(vcx, "conn-test-group-msg");
    wait_until(vcx, "the group test", |c| {
        win.read_with(c, |w, _| !w.busy())
    });
    let done = |win: &Entity<ConnWindow>, vcx: &mut VisualTestContext| {
        win.read_with(vcx, |w, _| {
            (0..w.grid().rows.len())
                .filter(|ri| w.outcome(*ri).is_some())
                .count()
        })
    };
    assert_eq!(done(&win, vcx), 1, "only the messaging group: bus");
    click(vcx, "conn-test-all");
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    // dead-pg, local, orders, bus (broken cannot be read).
    assert_eq!(done(&win, vcx), 4);
    let ri = row(&win, vcx, "local");
    click(vcx, "conn-group-db");
    assert!(win.read_with(vcx, |w, _| {
        w.is_collapsed(crate::panels::conn_window::groups::Group::Databases)
    }));
    click(vcx, "conn-group-db");
    visible(vcx, &format!("conn-row-{ri}"));
}

/// I11.7 Switching the environment tests every connection again, without a click.
#[gpui::test]
async fn qa_i11_environment_switch_tests_again(cx: &mut TestAppContext) {
    let shop = fixture();
    let (app, win, vcx) = open_section(cx, &shop, Some("dev"));
    super::qa_live::select_env(&app, vcx, "prod");
    wait_until(vcx, "the new tests", |c| {
        win.read_with(c, |w, _| {
            !w.loading() && !w.busy() && w.outcome(0).is_some()
        })
    });
    let tested = win.read_with(vcx, |w, _| {
        (0..w.grid().rows.len())
            .filter(|ri| w.outcome(*ri).is_some())
            .count()
    });
    assert_eq!(tested, 4);
}

/// I11.8 + opens the dialog with the kind picker: a tab for every group, products listed.
#[gpui::test]
async fn qa_i11_new_connection_picker(cx: &mut TestAppContext) {
    let shop = fixture();
    let (app, win, vcx) = open_section(cx, &shop, None);
    click(vcx, "conn-new");
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(crate::panels::host::Tool::ConnEdit)
    );
    for sel in [
        "conn-tab-db",
        "conn-tab-msg",
        "conn-tab-s",
        "conn-tab-o",
        "conn-tab-b",
        "conn-pick-postgres",
    ] {
        visible(vcx, sel);
    }
    click(vcx, "conn-tab-msg");
    visible(vcx, "conn-pick-kafka");
    assert_eq!(
        win.read_with(vcx, |w, _| w.pick_tab()),
        crate::panels::conn_window::groups::Group::Messaging
    );
    click(vcx, "conn-pick-kafka");
    assert!(win.read_with(vcx, |w, _| !w.picking()));
}

/// I11.9 A project without saved connections says so, with + to add one.
#[gpui::test]
async fn qa_i11_empty_state(cx: &mut TestAppContext) {
    let empty = Collection::new();
    let (_app, win, vcx) = open_section(cx, &empty, None);
    assert!(rows(&win, vcx).is_empty());
    visible(vcx, "conn-new");
    assert!(!shown(vcx, "conn-group-db"));
    assert!(!win.read_with(vcx, |w, _| w.busy()));
}

/// I11.10 (live) Test all across every testenv service: databases and brokers connect,
/// wrong password and stopped server fail with the driver's message.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_i11_live_test_all_services(cx: &mut TestAppContext) {
    if !live("qa_i11_live_test_all_services") {
        return;
    }
    let c = super::qa_live::testenv_collection();
    let (_app, win, vcx) = open_section(cx, &c, Some("qa"));
    click(vcx, "conn-test-all");
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    let rows = win.read_with(vcx, |w, _| {
        w.grid()
            .rows
            .iter()
            .enumerate()
            .map(|(ri, r)| (r.name.clone(), w.outcome(ri).map(|o| o.text())))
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

/// Clicking a connection's row opens it (as its Edit icon does); its Test icon only tests.
#[gpui::test]
async fn clicking_a_row_opens_the_connection(cx: &mut TestAppContext) {
    let shop = fixture();
    let (app, win, vcx) = open_section(cx, &shop, None);
    let ri = row(&win, vcx, "local");
    click_test(&win, vcx, "local");
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        None,
        "Test opens nothing"
    );
    click(vcx, &format!("conn-name-{ri}"));
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(crate::panels::host::Tool::Database),
        "the row opens the database's form"
    );
}
