//! Window-level test of the Kafka screen. No broker is available, so this
//! covers rendering, validation errors and the sample-data state.

use super::kafka::KafkaView;
use super::tests::open_view;

#[gpui::test]
fn kafka_window_renders_validates_and_shows_sample_data(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    // Connecting with no bootstrap servers is a form error, not a hang.
    view.update(vcx, |v, cx| v.connect(cx));
    vcx.run_until_parked();
    assert!(!view.read_with(vcx, |v, _| v.state().active()));
    // Consuming before connecting says so.
    view.update(vcx, |v, cx| v.start_consume(cx));
    vcx.run_until_parked();
    view.update_in(vcx, |v, w, cx| v.demo(w, cx));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.state().active()));
    let n = view.read_with(vcx, |v, cx| v.log_pane().read(cx).log().len());
    assert_eq!(n, 8);
}

#[gpui::test]
fn kafka_value_is_a_multi_line_editor(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let ed = view.read_with(vcx, |v, _| v.payload_editor().clone());
    ed.update(vcx, |e, cx| e.set_text("{\n  \"a\": 1\n}", cx));
    vcx.run_until_parked();
    assert!(ed.read_with(vcx, |e, _| e.text()).contains('\n'));
    let h = view.read_with(vcx, |v, _| v.payload_height());
    assert!(h == 0.0 || h >= super::form::PAYLOAD_MIN_H);
}

fn saved_kafka() -> rigel_model::Request {
    let mut r = rigel_model::Request::of_kind("produce", rigel_model::RequestKind::Kafka);
    r.kafka = Some(rigel_model::KafkaSpec {
        brokers: "{{kafka_brokers}}".into(),
        client_id: "ci".into(),
        sasl_mechanism: "scram-sha-512".into(),
        sasl_username: "{{kafka_user}}".into(),
        sasl_password: "{{kafka_pass}}".into(),
        tls: true,
        topic: "orders".into(),
        value: "{}".into(),
        ..Default::default()
    });
    r
}

#[gpui::test]
fn saved_item_keeps_brokers_and_resolves_variables_at_connect(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let req = saved_kafka();
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    // Saving writes the same connection back (no brokers lost).
    let back = view.read_with(vcx, |v, cx| v.to_request(&req, cx));
    assert_eq!(back, req);
    // Variables resolve from the active environment when connecting.
    let mut scopes = rigel_script::VariableScopes::default();
    for (k, val) in [
        ("kafka_brokers", "b1:9092"),
        ("kafka_user", "svc"),
        ("kafka_pass", "hunter22"),
    ] {
        scopes.environment.insert(k.into(), val.into());
    }
    view.update(vcx, |v, _| v.set_scopes(scopes));
    let p = view.read_with(vcx, |v, cx| v.adhoc(cx)).profile().unwrap();
    assert_eq!(p.brokers, "b1:9092");
    assert_eq!(p.client_id.as_deref(), Some("ci"));
    assert_eq!(p.sasl.unwrap().username.as_deref(), Some("svc"));
}

#[gpui::test]
fn unresolved_broker_variable_is_an_error_not_a_connect(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let req = saved_kafka();
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    view.update(vcx, |v, cx| v.tab_primary(cx));
    vcx.run_until_parked();
    assert!(!view.read_with(vcx, |v, _| v.state().active()));
    let n = view.read_with(vcx, |v, _| v.notice()).unwrap();
    assert!(n.contains("kafka_brokers"), "{n}");
}

#[gpui::test]
fn kafka_primary_follows_the_sub_tab(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let action =
        |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.tab_bar(cx).action);
    assert_eq!(action(vcx), "Produce");
    for (sub, want) in [
        ("consume", "Consume"),
        ("groups", "Load groups"),
        ("topics", "Refresh"),
        ("message", "Produce"),
    ] {
        view.update(vcx, |v, _| v.sub = sub);
        assert_eq!(action(vcx), want, "{sub}");
    }
}

#[test]
fn literal_passwords_are_refused_on_save() {
    let mut r = saved_kafka();
    assert!(super::bind::plaintext_secret_refusal(&r).is_none());
    r.kafka.as_mut().unwrap().sasl_password = "hunter22".into();
    let why = super::bind::plaintext_secret_refusal(&r).unwrap();
    assert!(
        why.contains("sasl_password") && why.contains("{{variable}}"),
        "{why}"
    );
    r.kafka.as_mut().unwrap().sasl_password = "vault://secret/data/k#p".into();
    assert!(super::bind::plaintext_secret_refusal(&r).is_none());
    let mut m = rigel_model::Request::of_kind("m", rigel_model::RequestKind::Message);
    m.message = Some(rigel_model::MessageSpec {
        address: "amqp://app:hunter22@mq".into(),
        ..Default::default()
    });
    assert!(
        super::bind::plaintext_secret_refusal(&m)
            .unwrap()
            .contains("URL")
    );
}

/// Hosts the request tab's Connection sub-tab of a Kafka item.
struct ConnTab(gpui::Entity<KafkaView>);

impl gpui::Render for ConnTab {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::prelude::*;
        let el = self
            .0
            .update(cx, |k, cx| k.tab_panel("connection", window, cx));
        gpui::div().size_full().children(el)
    }
}

/// BUG-022: the Connection sub-tab is a labelled vertical form: one field per row, wide
/// enough to read its placeholder, no second Connect button, at 900 px and at the minimum.
#[gpui::test]
fn kafka_connection_tab_is_a_labelled_form(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use gpui::{point, px, size};
    use gpui_component::PixelsExt as _;
    let (view, vcx) = open_view(cx, |w, cx| {
        let k = cx.new(|cx| KafkaView::new(0, w, cx));
        ConnTab(k)
    });
    for width in [900.0_f32, 760.0] {
        vcx.simulate_resize(size(px(width), px(700.)));
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let _ = (&view, point(px(0.), px(0.)));
        let mut last_bottom = 0.0_f32;
        for cap in ["Brokers", "Security", "Schema Registry URL (optional)"] {
            let id: &'static str = Box::leak(format!("field-{cap}").into_boxed_str());
            let b = vcx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("{cap} has no labelled field at {width}"));
            let (x, y) = (b.origin.x.as_f32(), b.origin.y.as_f32());
            assert!(
                x >= 0.0 && x + b.size.width.as_f32() <= width,
                "{cap} is cut off at {width}"
            );
            assert!(b.size.width.as_f32() >= 300.0, "{cap} is too narrow");
            assert!(y >= last_bottom, "{cap} shares a row with the field above");
            last_bottom = y + b.size.height.as_f32() - 1.0;
        }
    }
    // The top bar owns Connect: the form has no button of its own.
    assert!(vcx.debug_bounds("kafka-connect").is_none());
}
