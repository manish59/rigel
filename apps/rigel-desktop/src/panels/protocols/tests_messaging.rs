//! Window-level tests of the Messaging screen against an in-process NATS server.

use super::messaging::MessagingView;
use super::messaging::demo::nats_server;
use super::messaging::model::Source;
use super::model::{ConnState, Dir};
use super::tests::{open_view, wait_for};
use crate::exec::runtime;

#[gpui::test]
fn nats_subscribe_and_publish_round_trip(cx: &mut gpui::TestAppContext) {
    let addr = runtime().block_on(nats_server(0)).unwrap();
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_source(Source::Nats, w, cx);
        v.set_addr(&addr.to_string(), w, cx);
        v.set_targets("demo.orders", "demo.>", w, cx);
        v.set_payload("{\"order\":7}", w, cx);
        v.start(cx);
    });
    wait_for(vcx, "subscription", |c| {
        view.read_with(c, |v, _| *v.state() == ConnState::Connected)
    });
    view.update(vcx, |v, cx| v.publish(cx));
    wait_for(vcx, "the published message", |c| {
        view.read_with(c, |v, cx| !v.log_pane().read(cx).log().is_empty())
    });
    let line = view
        .read_with(vcx, |v, cx| v.log_pane().read(cx).log().get(0).cloned())
        .unwrap();
    assert_eq!(line.dir, Dir::Received);
    assert!(line.label.starts_with("demo.orders"));
    assert!(line.body.contains("\"order\":7"));
    view.update(vcx, |v, cx| v.stop(cx));
}

#[gpui::test]
fn redis_console_refuses_writes_until_allowed(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_source(Source::Redis, w, cx);
        v.set_console("SET k v", w, cx);
        v.run_console(cx);
    });
    vcx.run_until_parked();
    let (n, second) = view.read_with(vcx, |v, cx| {
        let p = v.console_pane().read(cx);
        (p.log().len(), p.log().get(1).map(|l| l.dir))
    });
    assert_eq!(n, 2, "the command and the refusal, nothing sent");
    assert_eq!(second, Some(Dir::Error));
}

#[gpui::test]
fn connect_errors_are_logged_not_thrown(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_source(Source::Mqtt, w, cx);
        v.set_addr("127.0.0.1:1", w, cx);
        v.set_targets("t", "t/#", w, cx);
        v.start(cx);
    });
    wait_for(vcx, "a failure", |c| {
        view.read_with(c, |v, _| matches!(v.state(), ConnState::Failed(_)))
    });
}

#[gpui::test]
fn messaging_body_is_a_multi_line_editor(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let ed = view.read_with(vcx, |v, _| v.payload_editor().clone());
    ed.update(vcx, |e, cx| e.set_text("{\n  \"a\": 1\n}", cx));
    vcx.run_until_parked();
    assert!(ed.read_with(vcx, |e, _| e.text()).contains('\n'));
    let h = view.read_with(vcx, |v, _| v.payload_height());
    assert!(h == 0.0 || h >= super::form::PAYLOAD_MIN_H);
}

#[gpui::test]
fn saved_item_keeps_its_address_and_resolves_variables_at_connect(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let mut req = rigel_model::Request::of_kind("pub", rigel_model::RequestKind::Message);
    req.message = Some(rigel_model::MessageSpec {
        source: "nats:orders".into(),
        address: "{{nats_url}}".into(),
        user: "svc".into(),
        secret: "{{nats_token}}".into(),
        tls: true,
        publish: Some(rigel_model::PublishSpec {
            value: "{}".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    let back = view.read_with(vcx, |v, cx| v.to_request(&req, cx));
    assert_eq!(back, req);
    let mut scopes = rigel_script::VariableScopes::default();
    scopes
        .environment
        .insert("nats_url".into(), "127.0.0.1:4222".into());
    scopes
        .environment
        .insert("nats_token".into(), "tok-1234".into());
    view.update(vcx, |v, _| v.set_context(scopes));
    let f = view.read_with(vcx, |v, cx| v.form(cx));
    assert_eq!(f.addr, "127.0.0.1:4222");
    assert_eq!(f.secret, "tok-1234");
    assert!(f.tls);
}
