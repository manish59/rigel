//! Window-level test of the Kafka screen. No broker is available, so this
//! covers rendering, validation errors and the sample-data state.

use gpui::AppContext as _;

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
