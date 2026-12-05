//! Connections window: every saved connection of the open and recent collections, with
//! Test per row. Local only: SQLite in memory, a closed port on 127.0.0.1, temp collections.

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

/// The app on a collection with a working and a dead database, a recent collection with a
/// broken file, and the Connections window open on them.
fn opened(
    cx: &mut TestAppContext,
) -> (Entity<AppView>, Entity<ConnWindow>, &mut VisualTestContext) {
    let here = Collection::new();
    here.file(
        "databases/local.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    here.file(
        "databases/dead.toml",
        format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {}\ndatabase = \"x\"\nuser = \"app\"\n",
            closed_port()
        ),
    );
    let other = Collection::new();
    other.file("rigel.toml", "name = \"Other\"\nformat = 1\n");
    other.file("messaging/broken.toml", "kind = [\"not a string\"]\n");
    other.file(
        "messaging/orders.toml",
        "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:5672\"\npassword_var = \"ORDERS_PASSWORD\"\n",
    );
    crate::trust::WorkspaceTrust::trust_created(&other.dir);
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
    wait_until(vcx, "the list", |c| win.read_with(c, |w, _| !w.loading()));
    (app, win, vcx)
}

fn press_test(
    win: &Entity<ConnWindow>,
    vcx: &mut VisualTestContext,
    coll: &str,
    name: &str,
) -> Outcome {
    let (gi, ri) = win
        .read_with(vcx, |w, _| w.find(coll, name))
        .unwrap_or_else(|| panic!("{coll}/{name} is not listed"));
    win.update(vcx, |w, cx| w.test(gi, ri, cx));
    let mut out = None;
    wait_until(vcx, "the test result", |c| {
        out = win.read_with(c, |w, _| w.outcome(gi, ri).cloned());
        !matches!(out, None | Some(Outcome::Running))
    });
    out.unwrap()
}

#[gpui::test]
async fn connections_list_and_test_passes(cx: &mut TestAppContext) {
    let (_app, win, vcx) = opened(cx);
    let groups = win.read_with(vcx, |w, _| {
        w.groups()
            .iter()
            .map(|g| {
                (
                    g.name.clone(),
                    g.current,
                    g.rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(
        groups,
        [
            (
                "e2e".to_owned(),
                true,
                vec!["dead".to_owned(), "local".to_owned()]
            ),
            (
                "Other".to_owned(),
                false,
                vec!["broken".to_owned(), "orders".to_owned()]
            ),
        ]
    );
    let ok = press_test(&win, vcx, "e2e", "local");
    assert!(ok.text().starts_with("✓ Connected in "), "{ok:?}");
    // A credential with no keychain value: asks to open the collection, never prompts here.
    assert_eq!(
        press_test(&win, vcx, "Other", "orders").text(),
        crate::panels::conn_window::probe::SIGN_IN
    );
}

#[gpui::test]
async fn connections_test_fails_correctly(cx: &mut TestAppContext) {
    let (app, win, vcx) = opened(cx);
    let bad = press_test(&win, vcx, "e2e", "dead");
    assert!(
        bad.text().starts_with("✗ ") && bad.text().contains("Cannot reach the server"),
        "{bad:?}"
    );
    let broken = press_test(&win, vcx, "Other", "broken");
    assert!(broken.text().contains("Cannot read the file"), "{broken:?}");
    // Test all finishes every row (the cap queues, the timeout bounds).
    win.update(vcx, |w, cx| w.test_all(cx));
    wait_until(vcx, "test all", |c| win.read_with(c, |w, _| !w.busy()));
    // Open collection goes through the app's open path and closes the window.
    let other = win.read_with(vcx, |w, _| w.groups()[1].root.clone());
    win.update(vcx, |_, cx| {
        cx.emit(crate::panels::conn_window::ConnWindowEvent::Open(
            other.clone(),
        ))
    });
    let other = rigel_model::portable::canonicalize(&other).unwrap();
    wait_until(vcx, "the other collection", |c| {
        app.read_with(c, |v, _| {
            v.tools.open.is_none() && v.ws.as_ref().is_some_and(|w| w.root == other)
        })
    });
}
