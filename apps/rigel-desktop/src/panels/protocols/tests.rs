//! Window-level tests of the protocol screens against loopback servers.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;

use super::demo;
use super::model::Dir;
use super::picker::Choice;
use super::realtime::RealtimeView;
use super::realtime::model::Kind;
use crate::app::AppView;
use crate::exec::runtime;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::actions::bind(cx);
        crate::widgets::editor::bind(cx);
        crate::theme::set_dark(cx, true);
    });
}

/// Open `make`'s view as the root of a test window.
pub fn open_view<V: gpui::Render + 'static>(
    cx: &mut TestAppContext,
    make: impl FnOnce(&mut gpui::Window, &mut gpui::Context<V>) -> V + 'static,
) -> (Entity<V>, &mut VisualTestContext) {
    init(cx);
    let slot: Rc<RefCell<Option<Entity<V>>>> = Rc::default();
    let s2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| make(window, cx));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    vcx.executor().allow_parking();
    vcx.run_until_parked();
    (view, vcx)
}

/// Poll (with real sleeps: the engines run on the tokio runtime) until `f` holds.
pub fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut f: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..300 {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        if f(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

#[gpui::test]
async fn realtime_tab_talks_to_a_websocket_echo(cx: &mut TestAppContext) {
    let addr = runtime().block_on(demo::ws_echo(0)).unwrap();
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_url(&format!("ws://{addr}"), w, cx);
        v.connect(cx);
    });
    wait_for(vcx, "connect", |c| {
        view.read_with(c, |v, _| {
            *v.state() == crate::panels::protocols::model::ConnState::Connected
        })
    });
    view.update(vcx, |v, cx| {
        v.set_body("hello rigel", cx);
        v.send(cx);
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_for(vcx, "echo", |c| {
        pane.read_with(c, |p, _| {
            p.log()
                .iter()
                .any(|l| l.dir == Dir::Received && l.body.contains("\"echo\":\"hello rigel\""))
        })
    });
    pane.read_with(vcx, |p, _| {
        assert!(
            p.log()
                .iter()
                .any(|l| l.dir == Dir::Sent && &*l.body == "hello rigel")
        );
    });
    view.update(vcx, |v, cx| v.disconnect(cx));
    wait_for(vcx, "close", |c| {
        view.read_with(c, |v, _| {
            matches!(
                v.state(),
                crate::panels::protocols::model::ConnState::Closed(_)
            )
        })
    });
}

#[gpui::test]
async fn realtime_tab_streams_sse(cx: &mut TestAppContext) {
    let addr = runtime().block_on(demo::sse_ticker(3, 30)).unwrap();
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_kind(Kind::Sse, cx);
        v.set_url(&format!("http://{addr}/events"), w, cx);
        v.connect(cx);
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_for(vcx, "three events", |c| {
        pane.read_with(c, |p, _| {
            p.log()
                .iter()
                .filter(|l| l.dir == Dir::Received && l.label.starts_with("update"))
                .count()
                >= 3
        })
    });
}

#[gpui::test]
async fn realtime_connect_failure_is_reported(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_url("ws://127.0.0.1:1", w, cx);
        v.connect(cx);
    });
    wait_for(vcx, "failure", |c| {
        view.read_with(c, |v, _| {
            matches!(
                v.state(),
                crate::panels::protocols::model::ConnState::Failed(_)
            )
        })
    });
}

fn open_app(
    cx: &mut TestAppContext,
) -> (Entity<AppView>, &mut VisualTestContext, std::path::PathBuf) {
    init(cx);
    let dir = tempfile::tempdir().unwrap().keep();
    rigel_model::fs::save_collection(&dir, &crate::demo::collection(1)).unwrap();
    let slot: Rc<RefCell<Option<Entity<AppView>>>> = Rc::default();
    let s2 = slot.clone();
    let d2 = dir.clone();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx, Some(d2.clone()), true));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    vcx.executor().allow_parking();
    wait_for(vcx, "collection", |c| {
        view.read_with(c, |v, _| v.ws.is_some())
    });
    (view, vcx, dir)
}

#[gpui::test]
async fn type_picker_opens_and_routes_each_choice(cx: &mut TestAppContext) {
    let (app, vcx, dir) = open_app(cx);
    app.update(vcx, |a, cx| a.show_type_picker(String::new(), cx));
    vcx.run_until_parked();
    assert!(app.read_with(vcx, |a, _| a.tools.protocols.picker.is_some()));

    // WebSocket saves a websocket item in the collection and closes the picker.
    app.update_in(vcx, |a, w, cx| a.pick_type(Choice::WebSocket, w, cx));
    vcx.run_until_parked();
    app.read_with(vcx, |a, _| assert!(a.tools.protocols.picker.is_none()));
    let saved = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .any(|t| t.contains("kind = \"websocket\""));
    assert!(saved, "a websocket item file was created");

    // GraphQL saves a request with a GraphQL body.
    app.update(vcx, |a, cx| a.show_type_picker(String::new(), cx));
    app.update_in(vcx, |a, w, cx| a.pick_type(Choice::GraphQl, w, cx));
    vcx.run_until_parked();
    let found = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .any(|t| t.contains("graphql") && t.contains("POST"));
    assert!(found, "a GraphQL request file was created");
}

#[gpui::test]
fn realtime_payload_is_a_multi_line_editor(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    let ed = view.read_with(vcx, |v, _| v.payload_editor().clone());
    ed.update(vcx, |e, cx| e.set_text("{\n  \"a\": 1\n}", cx));
    vcx.run_until_parked();
    assert!(ed.read_with(vcx, |e, _| e.text()).contains('\n'));
    let h = view.read_with(vcx, |v, _| v.payload_height());
    assert!(h == 0.0 || h >= super::form::PAYLOAD_MIN_H);
}

#[test]
fn bind_adapters_round_trip() {
    use super::bind::*;
    use rigel_model::RequestKind;
    let r = starter("ws", RequestKind::Websocket, None);
    let c = conn_from_request(&r);
    let back = request_from_conn(&r, &c);
    assert_eq!(back.websocket, r.websocket);
    assert_eq!(back.kind, RequestKind::Websocket);
    for s in super::messaging::model::Source::ALL {
        assert_eq!(source_of(scheme(s)), Some(s));
    }
    let h = headers_from_lines("A: 1\nB: 2");
    assert_eq!(lines_from_headers(&h), "A: 1\nB: 2");
}

/// A saved item from an untrusted workspace cannot turn certificate checks off on Connect;
/// the user's own choice (flipping the toggle) still can.
#[gpui::test]
async fn untrusted_saved_item_cannot_skip_tls_verification(cx: &mut TestAppContext) {
    let mut req = rigel_model::Request::new("ws", "GET", "wss://127.0.0.1:1/");
    req.kind = rigel_model::RequestKind::Websocket;
    req.websocket = Some(rigel_model::WebsocketSpec {
        url: "wss://127.0.0.1:1/".into(),
        insecure: true,
        ..Default::default()
    });
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_context(Default::default(), None, false, cx);
        v.load_request(&req, w, cx);
        v.connect(cx);
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(
            v.status(),
            Some(super::realtime::SKIP_VERIFY_UNTRUSTED),
            "untrusted insecure item must not connect"
        );
        assert!(!v.state().active());
    });
    // Trusted: the same item connects (and fails, nothing listens on port 1).
    view.update(vcx, |v, cx| {
        v.set_context(Default::default(), None, true, cx);
        v.connect(cx);
    });
    wait_for(vcx, "attempt", |c| {
        view.read_with(c, |v, _| {
            matches!(
                v.state(),
                crate::panels::protocols::model::ConnState::Failed(_)
            )
        })
    });
}
