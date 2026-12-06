//! Connections window: the open collection's connections by environment, with Test per
//! cell. Local only: SQLite in memory, a closed port on 127.0.0.1, temp collections.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::conn_window::ConnWindow;
use crate::panels::conn_window::probe::Outcome;
use crate::panels::host::Tool;

fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    port
}

/// The app on a collection with a working and a dead database and a connection whose
/// password is not in the keychain; a recent collection that must not be listed.
fn opened(
    cx: &mut TestAppContext,
) -> (Entity<AppView>, Entity<ConnWindow>, &mut VisualTestContext) {
    let here = Collection::new();
    here.file(
        "connections/databases/local.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    here.file(
        "connections/databases/dead.toml",
        format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {}\ndatabase = \"x\"\nuser = \"app\"\n",
            closed_port()
        ),
    );
    here.file(
        "connections/messaging/orders.toml",
        "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:5672\"\npassword_var = \"ORDERS_PASSWORD\"\n",
    );
    let other = Collection::new();
    other.file("rigel.toml", "name = \"Other\"\nformat = 1\n");
    other.file(
        "connections/databases/elsewhere.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    let (app, vcx) = open_app(cx, &here.dir);
    let o = other.dir.clone();
    vcx.update(|w, a| {
        app.update(a, |v, cx| {
            v.settings.recent = vec![o];
            v.toggle_tool(Tool::Connections, w, cx);
        })
    });
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        Some(Tool::Connections)
    );
    let win = app.read_with(vcx, |v, _| v.tools.conns.clone());
    wait_until(vcx, "the grid", |c| win.read_with(c, |w, _| !w.loading()));
    (app, win, vcx)
}

fn press_test(win: &Entity<ConnWindow>, vcx: &mut VisualTestContext, name: &str) -> Outcome {
    let ri = win
        .read_with(vcx, |w, _| w.find(name))
        .unwrap_or_else(|| panic!("{name} is not listed"));
    win.update(vcx, |w, cx| w.test(ri, 0, cx));
    let mut out = None;
    wait_until(vcx, "the test result", |c| {
        out = win.read_with(c, |w, _| w.outcome(ri, 0).cloned());
        !matches!(out, None | Some(Outcome::Running))
    });
    out.unwrap()
}

#[gpui::test]
async fn connections_grid_and_test_passes(cx: &mut TestAppContext) {
    let (_app, win, vcx) = opened(cx);
    let names = win.read_with(vcx, |w, _| {
        w.grid()
            .rows
            .iter()
            .map(|r| r.name.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        names,
        ["dead", "local", "orders"],
        "recent collections are not listed"
    );
    let ok = press_test(&win, vcx, "local");
    assert!(ok.text().starts_with("✓ Connected in "), "{ok:?}");
    // A credential with no keychain value: asks to sign in, never prompts here.
    assert!(matches!(
        press_test(&win, vcx, "orders"),
        Outcome::SignIn(v) if v == ["ORDERS_PASSWORD"]
    ));
}

#[gpui::test]
async fn connections_test_fails_correctly(cx: &mut TestAppContext) {
    let (_app, win, vcx) = opened(cx);
    let bad = press_test(&win, vcx, "dead");
    assert!(
        bad.text().starts_with("✗ ") && bad.text().contains("Cannot reach the server"),
        "{bad:?}"
    );
    // Test all finishes every row (the cap queues, the timeout bounds).
    win.update(vcx, |w, cx| w.test_all(cx));
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    let done = win.read_with(vcx, |w, _| {
        (0..3).filter(|ri| w.outcome(*ri, 0).is_some()).count()
    });
    assert_eq!(done, 3);
}
