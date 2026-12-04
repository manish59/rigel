//! gRPC screen against the in-process demo server.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::grpc::{GrpcView, demo};
use super::logpane::LogPane;
use super::model::Dir;
use super::tests::{open_view, wait_for};
use crate::exec::runtime;

fn count(c: &mut VisualTestContext, pane: &Entity<LogPane>, dir: Dir, label: &str) -> usize {
    pane.read_with(c, |p, _| {
        p.log()
            .iter()
            .filter(|l| l.dir == dir && l.label.starts_with(label))
            .count()
    })
}

#[gpui::test]
async fn grpc_tab_loads_a_proto_and_streams(cx: &mut TestAppContext) {
    let (addr, proto) = runtime().block_on(demo::start()).unwrap();
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_addr(&addr.to_string(), w, cx);
        v.use_protos(&proto.display().to_string(), w, cx);
        v.load_schema(cx);
    });
    wait_for(vcx, "schema", |c| {
        view.read_with(c, |v, _| v.items().len() == 5)
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    let ix = |v: &GrpcView, n: &str| v.items().iter().position(|i| i.name == n).unwrap();

    // Server streaming: three messages and an OK status.
    view.update(vcx, |v, cx| {
        let i = ix(v, "ServerStream");
        v.select(i, cx);
        v.set_request("{\"name\":\"s\",\"n\":3}", cx);
        v.call(cx);
    });
    wait_for(vcx, "stream end", |c| {
        count(c, &pane, Dir::Info, "status") == 1 && !view.read_with(c, |v, _| v.calling())
    });
    assert_eq!(count(vcx, &pane, Dir::Received, "message"), 3);

    // Client streaming: two messages in, one summary out.
    view.update(vcx, |v, cx| {
        let i = ix(v, "ClientStream");
        v.select(i, cx);
        v.set_request("[{\"n\":1},{\"n\":4}]", cx);
        v.call(cx);
    });
    wait_for(vcx, "client stream", |c| {
        count(c, &pane, Dir::Received, "message") == 4
    });
    assert!(pane.read_with(vcx, |p, _| p.log().iter().any(|l| l.body.contains("got 2"))));

    // A failing call shows the status as an error.
    wait_for(vcx, "idle", |c| !view.read_with(c, |v, _| v.calling()));
    view.update(vcx, |v, cx| {
        let i = ix(v, "Fail");
        v.select(i, cx);
        v.call(cx);
    });
    wait_for(vcx, "error status", |c| {
        count(c, &pane, Dir::Error, "status") == 1
    });
    assert!(pane.read_with(vcx, |p, _| {
        p.log().iter().any(|l| l.body.contains("NOT_FOUND"))
    }));
}

#[gpui::test]
async fn grpc_connect_error_is_logged(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_addr("127.0.0.1:1", w, cx);
        v.load_schema(cx);
    });
    let pane = view.read_with(vcx, |v, _| v.log_pane().clone());
    wait_for(vcx, "error line", |c| {
        count(c, &pane, Dir::Error, "error") == 1
    });
}

#[gpui::test]
fn grpc_message_is_a_multi_line_editor(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    let ed = view.read_with(vcx, |v, _| v.payload_editor().clone());
    ed.update(vcx, |e, cx| e.set_text("{\n  \"a\": 1\n}", cx));
    vcx.run_until_parked();
    assert!(ed.read_with(vcx, |e, _| e.text()).contains('\n'));
    let h = view.read_with(vcx, |v, _| v.payload_height());
    assert!(h == 0.0 || h >= super::form::PAYLOAD_MIN_H);
}

/// An untrusted saved gRPC item set to "TLS (skip verify)" does not connect.
#[gpui::test]
async fn untrusted_saved_grpc_item_cannot_skip_tls_verification(cx: &mut TestAppContext) {
    let mut req = rigel_model::Request::new("g", "POST", "127.0.0.1:1");
    req.kind = rigel_model::RequestKind::Grpc;
    req.grpc = Some(rigel_model::GrpcSpec {
        target: "127.0.0.1:1".into(),
        tls: true,
        insecure: true,
        ..Default::default()
    });
    let (view, vcx) = open_view(cx, |w, cx| GrpcView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_context(Default::default(), None, false);
        v.load_request(&req, w, cx);
        v.load_schema(cx);
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(v.status(), Some(super::realtime::SKIP_VERIFY_UNTRUSTED));
    });
    view.update(vcx, |v, cx| {
        v.set_context(Default::default(), None, true);
        v.load_schema(cx);
    });
    view.read_with(vcx, |v, _| {
        assert_ne!(v.status(), Some(super::realtime::SKIP_VERIFY_UNTRUSTED));
    });
}
