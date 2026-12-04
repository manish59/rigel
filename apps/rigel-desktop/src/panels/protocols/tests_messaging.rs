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
        view.read_with(c, |v, cx| {
            v.log_pane().read(cx).log().count(Dir::Received) > 0
        })
    });
    // The log opens with a "listening on" notice, then the message.
    let line = view
        .read_with(vcx, |v, cx| {
            let log = v.log_pane().read(cx).log();
            log.iter().find(|l| l.dir == Dir::Received).cloned()
        })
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
    view.update(vcx, |v, _| v.set_context(scopes, true));
    let f = view.read_with(vcx, |v, cx| v.form(cx));
    assert_eq!(f.addr, "127.0.0.1:4222");
    assert_eq!(f.secret, "tok-1234");
    assert!(f.tls);
}

fn amqp_item(secret: &str) -> rigel_model::Request {
    let mut req = rigel_model::Request::of_kind("jobs", rigel_model::RequestKind::Message);
    req.message = Some(rigel_model::MessageSpec {
        source: "amqp:jobs".into(),
        address: "amqp://127.0.0.1:1".into(),
        user: "rigel".into(),
        secret: secret.into(),
        publish: Some(rigel_model::PublishSpec {
            value: "{\"job\":1}".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    req
}

#[gpui::test]
fn listen_on_defaults_to_the_items_target(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let req = amqp_item("pw");
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    let f = view.read_with(vcx, |v, cx| v.form(cx));
    assert_eq!(
        f.sub, "jobs",
        "Wait / Subscribe listens on the item's queue"
    );
    // An emptied Listen on still falls back to the target.
    view.update_in(vcx, |v, w, cx| v.set_targets("jobs", "", w, cx));
    assert_eq!(view.read_with(vcx, |v, cx| v.form(cx)).sub, "jobs");
}

#[gpui::test]
fn unresolved_variables_block_publish_and_subscribe(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let req = amqp_item("{{mq_pw}}");
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    view.update(vcx, |v, cx| v.publish(cx));
    vcx.run_until_parked();
    let (notice, sent) = view.read_with(vcx, |v, cx| {
        (v.notice(), v.tab_status(cx).stats[0].1.clone())
    });
    let notice = notice.expect("an error instead of sending");
    assert!(notice.contains("mq_pw is not set"), "{notice}");
    assert_eq!(sent, "0", "nothing was sent with a literal {{mq_pw}}");
    view.update(vcx, |v, cx| v.start(cx));
    assert!(!view.read_with(vcx, |v, _| v.state().active()));
    // Defined in the environment, the same item goes ahead (and fails only
    // because nothing listens on port 1).
    let mut scopes = rigel_script::VariableScopes::default();
    scopes.environment.insert("mq_pw".into(), "rigel".into());
    view.update(vcx, |v, _| v.set_context(scopes, true));
    view.update(vcx, |v, cx| v.publish(cx));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.notice()).is_none());
}

#[gpui::test]
fn primary_follows_the_sub_tab_and_counts_only_messages(cx: &mut gpui::TestAppContext) {
    let addr = runtime().block_on(nats_server(0)).unwrap();
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_source(Source::Nats, w, cx);
        v.set_addr(&addr.to_string(), w, cx);
        v.set_targets("demo.orders", "demo.>", w, cx);
        v.set_payload("{\"order\":7}", w, cx);
    });
    assert_eq!(view.read_with(vcx, |v, cx| v.tab_bar(cx).action), "Publish");
    view.update(vcx, |v, _| v.set_sub_tab("subscribe"));
    assert_eq!(
        view.read_with(vcx, |v, cx| v.tab_bar(cx).action),
        "Subscribe"
    );
    // The primary action on Wait / Subscribe listens.
    view.update(vcx, |v, cx| v.tab_primary(cx));
    wait_for(vcx, "subscription", |c| {
        view.read_with(c, |v, _| *v.state() == ConnState::Connected)
    });
    let bar = view.read_with(vcx, |v, cx| v.tab_bar(cx));
    assert_eq!((bar.action.as_str(), bar.busy), ("Stop", true));
    // Publishing from the Message tab while listening.
    view.update(vcx, |v, _| v.set_sub_tab("message"));
    view.update(vcx, |v, cx| v.tab_primary(cx));
    wait_for(vcx, "the message", |c| {
        view.read_with(c, |v, cx| {
            v.log_pane().read(cx).log().count(Dir::Received) == 1
        })
    });
    wait_for(vcx, "the publish result", |c| {
        view.read_with(c, |v, _| v.outcome().is_some_and(|o| o.0 == "Published"))
    });
    let st = view.read_with(vcx, |v, cx| v.tab_status(cx));
    assert_eq!(
        st.stats[0],
        ("Sent", "1".to_owned()),
        "the notice is not counted"
    );
    assert_eq!(st.stats[1], ("Received", "1".to_owned()));
    assert_eq!(st.stats.len(), 2, "no Errors stat without errors");
    assert_eq!(st.text, "Listening");
    view.update(vcx, |v, _| v.set_sub_tab("subscribe"));
    view.update(vcx, |v, cx| v.tab_primary(cx));
    assert!(!view.read_with(vcx, |v, _| v.state().active()));
    let st = view.read_with(vcx, |v, cx| v.tab_status(cx));
    assert_eq!(
        st.text, "Published",
        "not \"Not connected\" after a publish"
    );
}

/// An untrusted saved item that skips certificate checks neither publishes nor
/// subscribes; in a trusted workspace the same item goes ahead.
#[gpui::test]
fn untrusted_saved_item_cannot_skip_tls_verification(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let mut req = amqp_item("pw");
    if let Some(m) = req.message.as_mut() {
        m.tls = true;
        m.insecure = true;
    }
    view.update_in(vcx, |v, w, cx| {
        v.set_context(Default::default(), false);
        v.load_request(&req, w, cx);
        v.publish(cx);
    });
    vcx.run_until_parked();
    let notice = view.read_with(vcx, |v, _| v.notice());
    assert_eq!(
        notice.as_deref(),
        Some(super::realtime::SKIP_VERIFY_UNTRUSTED)
    );
    view.update(vcx, |v, cx| v.start(cx));
    assert!(!view.read_with(vcx, |v, _| v.state().active()));
    view.update(vcx, |v, cx| {
        v.set_context(Default::default(), true);
        v.publish(cx);
    });
    vcx.run_until_parked();
    assert_ne!(
        view.read_with(vcx, |v, _| v.notice()).as_deref(),
        Some(super::realtime::SKIP_VERIFY_UNTRUSTED)
    );
}
