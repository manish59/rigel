//! QA suite K (docs/qa/cases/K.md): WebSocket, SSE, Socket.IO, GraphQL subscriptions and
//! gRPC driven by clicks against the in-process servers of `rigel-testkit` (no network).

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_testkit::{grpc::GrpcServer, ws};

use super::qa_ui::{click, closed_port, type_into, visible};
use super::{open_view, wait_until};
use crate::panels::protocols::grpc::GrpcView;
use crate::panels::protocols::model::{ConnState, Dir};
use crate::panels::protocols::realtime::RealtimeView;
use crate::panels::protocols::realtime::model::Kind;

fn kind_seg(k: Kind) -> String {
    format!(
        "rt-kind-{}",
        Kind::ALL.iter().position(|x| *x == k).unwrap()
    )
}

fn state(v: &Entity<RealtimeView>, c: &mut VisualTestContext) -> ConnState {
    v.read_with(c, |v, _| v.state().clone())
}

fn lines(v: &Entity<RealtimeView>, c: &mut VisualTestContext, dir: Dir) -> Vec<String> {
    v.read_with(c, |v, cx| {
        v.log_pane()
            .read(cx)
            .log()
            .iter()
            .filter(|l| l.dir == dir)
            .map(|l| format!("{} {}", l.label, l.body))
            .collect()
    })
}

/// Pick the kind, type the URL (and headers), press Connect; wait for the outcome.
fn connect<'a>(
    cx: &'a mut TestAppContext,
    kind: Kind,
    url: &str,
    headers: &str,
) -> (Entity<RealtimeView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    click(vcx, &kind_seg(kind));
    type_into(vcx, "rt-url", url);
    if !headers.is_empty() {
        type_into(vcx, "field-Headers", headers);
    }
    visible(vcx, "rt-connect");
    click(vcx, "rt-connect");
    wait_until(vcx, "the connection", |c| {
        !matches!(state(&view, c), ConnState::Idle | ConnState::Connecting)
    });
    (view, vcx)
}

fn send(vcx: &mut VisualTestContext, body: &str) {
    type_into(vcx, "rt-body", body);
    click(vcx, "rt-send");
}

/// K1.1 connect with an auth header; K1.2 send text, echo in the live log; K1.3 JSON
/// format; K1.4 save a message, load it back from the list; K1.5 Disconnect.
#[gpui::test]
async fn qa_k1_websocket_send_save_headers(cx: &mut TestAppContext) {
    let srv = ws::ws_echo();
    let (view, vcx) = connect(
        cx,
        Kind::WebSocket,
        &srv.ws_url(),
        "Authorization: Bearer qa-token-1",
    );
    assert_eq!(state(&view, vcx), ConnState::Connected);
    let hs = srv.handshakes();
    assert_eq!(
        hs.last().and_then(|h| h.header("authorization")),
        Some("Bearer qa-token-1"),
        "the header reaches the server"
    );

    send(vcx, "hello rigel");
    wait_until(vcx, "the echo", |c| {
        lines(&view, c, Dir::Received)
            .iter()
            .any(|l| l.contains("hello rigel"))
    });
    assert!(
        lines(&view, vcx, Dir::Sent)
            .iter()
            .any(|l| l.contains("hello rigel"))
    );

    click(vcx, "rt-fmt-1");
    send(vcx, "{\"op\":\"ping\",\"n\":1}");
    wait_until(vcx, "the JSON echo", |c| {
        lines(&view, c, Dir::Received)
            .iter()
            .any(|l| l.contains("\"op\""))
    });

    type_into(vcx, "rt-save-msg-name", "ping");
    click(vcx, "rt-save-msg");
    type_into(vcx, "rt-body", "something else");
    click(vcx, "rt-msg-0");
    let body = view.read_with(vcx, |v, cx| v.e2e_body(cx));
    assert!(
        body.contains("\"op\""),
        "the saved message loads back: {body}"
    );

    click(vcx, "rt-disconnect");
    wait_until(vcx, "closed", |c| {
        !matches!(state(&view, c), ConnState::Connected)
    });
}

/// K1.6 a refused connection fails with a reason.
#[gpui::test]
async fn qa_k1_websocket_refused_fails_correctly(cx: &mut TestAppContext) {
    let url = format!("ws://127.0.0.1:{}", closed_port());
    let (view, vcx) = connect(cx, Kind::WebSocket, &url, "");
    let ConnState::Failed(why) = state(&view, vcx) else {
        panic!("expected a failure, got {:?}", state(&view, vcx));
    };
    assert!(!why.is_empty());
}

/// K1.7 a malformed header line is refused before connecting.
#[gpui::test]
async fn qa_k1_websocket_bad_header_fails_correctly(cx: &mut TestAppContext) {
    let srv = ws::ws_echo();
    let (view, vcx) = open_view(cx, |w, cx| RealtimeView::new(0, w, cx));
    click(vcx, &kind_seg(Kind::WebSocket));
    type_into(vcx, "rt-url", &srv.ws_url());
    type_into(vcx, "field-Headers", "no colon here");
    click(vcx, "rt-connect");
    vcx.run_until_parked();
    assert!(
        !matches!(state(&view, vcx), ConnState::Connected),
        "a bad header must not connect"
    );
    assert!(srv.handshakes().is_empty(), "nothing was sent");
}

/// K2.1 SSE receives the stream's events.
#[gpui::test]
async fn qa_k2_sse_stream(cx: &mut TestAppContext) {
    let srv = ws::sse();
    let url = format!("{}/?count=3&every_ms=20", srv.http_url());
    let (view, vcx) = connect(cx, Kind::Sse, &url, "");
    wait_until(vcx, "three events", |c| {
        lines(&view, c, Dir::Received).len() >= 3
    });
}

/// K2.2 SSE with an error status fails with it.
#[gpui::test]
async fn qa_k2_sse_error_status_fails_correctly(cx: &mut TestAppContext) {
    let srv = ws::sse();
    let url = format!("{}/?status=503", srv.http_url());
    let (view, vcx) = connect(cx, Kind::Sse, &url, "");
    wait_until(vcx, "the failure", |c| {
        matches!(state(&view, c), ConnState::Failed(_) | ConnState::Closed(_))
    });
    let st = state(&view, vcx);
    assert!(format!("{st:?}").contains("503"), "{st:?}");
}

/// K2.3 Socket.IO: the welcome event arrives; an event is echoed back.
#[gpui::test]
async fn qa_k2_socketio_events(cx: &mut TestAppContext) {
    let srv = ws::socketio();
    let (view, vcx) = connect(cx, Kind::SocketIo, &srv.http_url(), "");
    assert_eq!(state(&view, vcx), ConnState::Connected);
    wait_until(vcx, "the welcome event", |c| {
        lines(&view, c, Dir::Received)
            .iter()
            .any(|l| l.contains("welcome"))
    });
    type_into(vcx, "field-Event", "chat");
    send(vcx, "[\"hi from qa\"]");
    wait_until(vcx, "the echo", |c| {
        lines(&view, c, Dir::Received)
            .iter()
            .any(|l| l.contains("hi from qa"))
    });
}

/// K3.1 GraphQL subscription: Subscribe receives the `next` messages, then complete.
#[gpui::test]
async fn qa_k3_graphql_subscription(cx: &mut TestAppContext) {
    let srv = ws::graphql_ws();
    let (view, vcx) = connect(cx, Kind::GraphQl, &srv.ws_url(), "");
    assert_eq!(state(&view, vcx), ConnState::Connected);
    type_into(vcx, "field-Variables (JSON)", "{\"count\":2}");
    send(vcx, "subscription { tick }");
    wait_until(vcx, "two ticks", |c| {
        lines(&view, c, Dir::Received)
            .iter()
            .filter(|l| l.contains("tick"))
            .count()
            >= 2
    });
}

/// K3.2 a subscription the server rejects shows its error.
#[gpui::test]
async fn qa_k3_graphql_error_fails_correctly(cx: &mut TestAppContext) {
    let srv = ws::graphql_ws();
    let (view, vcx) = connect(cx, Kind::GraphQl, &srv.ws_url(), "");
    send(vcx, "subscription { fail }");
    wait_until(vcx, "the error", |c| {
        !lines(&view, c, Dir::Error).is_empty()
            || lines(&view, c, Dir::Received)
                .iter()
                .any(|l| l.to_lowercase().contains("error"))
    });
}

fn grpc_view<'a>(
    cx: &'a mut TestAppContext,
    g: &GrpcServer,
    reflect: bool,
) -> (Entity<GrpcView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    type_into(vcx, "grpc-addr", &g.addr.to_string());
    if !reflect {
        click(vcx, "grpc-src-1");
        type_into(vcx, "grpc-protos", &g.proto.display().to_string());
    }
    click(vcx, "grpc-load");
    (view, vcx)
}

fn grpc_call(view: &Entity<GrpcView>, vcx: &mut VisualTestContext, method: &str, body: &str) {
    let ix = view
        .read_with(vcx, |v, _| v.items().iter().position(|i| i.name == method))
        .unwrap_or_else(|| panic!("no method {method}"));
    click(vcx, &format!("grpc-method-{ix}"));
    type_into(vcx, "grpc-request", body);
    click(vcx, "grpc-call");
    wait_until(vcx, "the call", |c| !view.read_with(c, |v, _| v.calling()));
}

fn grpc_has(view: &Entity<GrpcView>, c: &mut VisualTestContext, dir: Dir, needle: &str) -> bool {
    view.read_with(c, |v, cx| {
        v.log_pane()
            .read(cx)
            .log()
            .iter()
            .any(|l| l.dir == dir && (l.body.contains(needle) || l.label.contains(needle)))
    })
}

/// K4.1 reflection lists the methods; K4.2 a unary call answers.
#[gpui::test]
async fn qa_k4_grpc_reflection_and_unary(cx: &mut TestAppContext) {
    let g = GrpcServer::start(true);
    let (view, vcx) = grpc_view(cx, &g, true);
    wait_until(vcx, "the methods", |c| {
        view.read_with(c, |v, _| v.items().iter().any(|i| i.name == "Unary"))
    });
    grpc_call(&view, vcx, "Unary", "{\"name\":\"qa\",\"n\":1}");
    wait_until(vcx, "the reply", |c| {
        grpc_has(&view, c, Dir::Received, "hello qa")
    });
}

/// K4.3 .proto files instead of reflection; K4.4 an error status is shown with its text.
#[gpui::test]
async fn qa_k4_grpc_proto_files_and_error_status(cx: &mut TestAppContext) {
    let g = GrpcServer::start(false);
    let (view, vcx) = grpc_view(cx, &g, false);
    wait_until(vcx, "the methods", |c| {
        view.read_with(c, |v, _| !v.items().is_empty())
    });
    grpc_call(&view, vcx, "Fail", "{}");
    wait_until(vcx, "the status", |c| {
        grpc_has(&view, c, Dir::Error, "NOT_FOUND")
    });
}
