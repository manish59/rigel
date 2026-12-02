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
use crate::panels::host::Tool;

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

    // WebSocket opens the realtime window and closes the picker.
    app.update_in(vcx, |a, w, cx| a.pick_type(Choice::WebSocket, w, cx));
    app.read_with(vcx, |a, _| {
        assert!(a.tools.protocols.picker.is_none());
        assert_eq!(a.tools.open, Some(Tool::Realtime));
    });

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
