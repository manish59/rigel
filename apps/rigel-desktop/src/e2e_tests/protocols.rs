//! Realtime and gRPC screens against the testkit servers. Pairs of
//! `_passes` / `_fails_correctly`.

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_testkit::{grpc::GrpcServer, ws};

use super::{open_view, wait_until};
use crate::panels::protocols::grpc::GrpcView;
use crate::panels::protocols::logpane::LogPane;
use crate::panels::protocols::model::{ConnState, Dir};
use crate::panels::protocols::realtime::RealtimeView;
use crate::panels::protocols::realtime::model::Kind;

fn has(c: &mut VisualTestContext, pane: &Entity<LogPane>, dir: Dir, needle: &str) -> bool {
    pane.read_with(c, |p, _| {
        p.log()
            .iter()
            .any(|l| l.dir == dir && (l.body.contains(needle) || l.label.contains(needle)))
    })
}

fn realtime<'a>(
    cx: &'a mut TestAppContext,
    kind: Kind,
    url: String,
) -> (Entity<RealtimeView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_kind(kind, cx);
        v.set_url(&url, w, cx);
        v.connect(cx);
    });
    (view, vcx)
}

fn connected(c: &mut VisualTestContext, v: &Entity<RealtimeView>) -> bool {
    v.read_with(c, |v, _| *v.state() == ConnState::Connected)
}

fn failed(c: &mut VisualTestContext, v: &Entity<RealtimeView>) -> bool {
    v.read_with(c, |v, _| matches!(v.state(), ConnState::Failed(_)))
}

#[gpui::test]
async fn websocket_echo_passes(cx: &mut TestAppContext) {
    let srv = ws::ws_echo();
    let (view, vcx) = realtime(cx, Kind::WebSocket, srv.ws_url());
    wait_until(vcx, "connect", |c| connected(c, &view));
    view.update(vcx, |v, cx| {
        v.set_body("hello rigel", cx);
        v.send(cx);
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "echo", |c| has(c, &pane, Dir::Received, "hello rigel"));
    assert!(srv.received().iter().any(|m| m.contains("hello rigel")));
}

#[gpui::test]
async fn websocket_echo_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = realtime(cx, Kind::WebSocket, "ws://127.0.0.1:1".into());
    wait_until(vcx, "failure", |c| failed(c, &view));
    let ConnState::Failed(why) = view.read_with(vcx, |v, _| v.state().clone()) else {
        unreachable!()
    };
    assert!(!why.is_empty());
}

#[gpui::test]
async fn sse_stream_passes(cx: &mut TestAppContext) {
    let srv = ws::sse();
    let (view, vcx) = realtime(
        cx,
        Kind::Sse,
        format!("{}/?count=3&every_ms=20", srv.http_url()),
    );
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "three events", |c| {
        pane.read_with(c, |p, _| {
            p.log().iter().filter(|l| l.dir == Dir::Received).count() >= 3
        })
    });
}

#[gpui::test]
async fn sse_stream_fails_correctly(cx: &mut TestAppContext) {
    let srv = ws::sse();
    let (view, vcx) = realtime(cx, Kind::Sse, format!("{}/?status=503", srv.http_url()));
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "failure", |c| {
        failed(c, &view) || has(c, &pane, Dir::Error, "503")
    });
}

#[gpui::test]
async fn socketio_passes(cx: &mut TestAppContext) {
    let srv = ws::socketio();
    let (view, vcx) = realtime(cx, Kind::SocketIo, srv.http_url());
    wait_until(vcx, "connect", |c| connected(c, &view));
}

#[gpui::test]
async fn socketio_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = realtime(cx, Kind::SocketIo, "http://127.0.0.1:1".into());
    wait_until(vcx, "failure", |c| failed(c, &view));
}

#[gpui::test]
async fn graphql_subscription_passes(cx: &mut TestAppContext) {
    let srv = ws::graphql_ws();
    let (view, vcx) = realtime(cx, Kind::GraphQl, srv.ws_url());
    wait_until(vcx, "connect", |c| connected(c, &view));
}

#[gpui::test]
async fn graphql_subscription_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = realtime(cx, Kind::GraphQl, "ws://127.0.0.1:1".into());
    wait_until(vcx, "failure", |c| failed(c, &view));
}

fn grpc<'a>(
    cx: &'a mut TestAppContext,
    g: &GrpcServer,
    reflect: bool,
) -> (Entity<GrpcView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    let (addr, proto) = (g.addr.to_string(), g.proto.display().to_string());
    view.update_in(vcx, |v, w, cx| {
        v.set_addr(&addr, w, cx);
        if !reflect {
            v.use_protos(&proto, w, cx);
        }
        v.load_schema(cx);
    });
    wait_until(vcx, "schema", |c| {
        view.read_with(c, |v, _| !v.items().is_empty())
    });
    (view, vcx)
}

fn call(view: &Entity<GrpcView>, vcx: &mut VisualTestContext, method: &str, body: &str) {
    let (m, b) = (method.to_owned(), body.to_owned());
    view.update(vcx, |v, cx| {
        let i = v.items().iter().position(|i| i.name == m).unwrap();
        v.select(i, cx);
        v.set_request(&b, cx);
        v.call(cx);
    });
    wait_until(vcx, "call end", |c| !view.read_with(c, |v, _| v.calling()));
}

#[gpui::test]
async fn grpc_unary_passes(cx: &mut TestAppContext) {
    let g = GrpcServer::start(false);
    let (view, vcx) = grpc(cx, &g, false);
    call(&view, vcx, "Unary", "{\"name\":\"bob\",\"n\":3}");
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "reply", |c| has(c, &pane, Dir::Received, "hello bob"));
}

#[gpui::test]
async fn grpc_unary_fails_correctly(cx: &mut TestAppContext) {
    let g = GrpcServer::start(false);
    let (view, vcx) = grpc(cx, &g, false);
    call(&view, vcx, "Fail", "{}");
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "error status", |c| {
        has(c, &pane, Dir::Error, "NOT_FOUND")
    });
    assert!(has(vcx, &pane, Dir::Error, "no such user"));
}

#[gpui::test]
async fn grpc_reflection_passes(cx: &mut TestAppContext) {
    let g = GrpcServer::start(true);
    let (view, vcx) = grpc(cx, &g, true);
    assert!(view.read_with(vcx, |v, _| v.items().iter().any(|i| i.name == "Unary")));
}

#[gpui::test]
async fn grpc_reflection_fails_correctly(cx: &mut TestAppContext) {
    let g = GrpcServer::start(false);
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    let addr = g.addr.to_string();
    view.update_in(vcx, |v, w, cx| {
        v.set_addr(&addr, w, cx);
        v.load_schema(cx);
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "error line", |c| has(c, &pane, Dir::Error, "error"));
    assert!(view.read_with(vcx, |v, _| v.items().is_empty()));
}
