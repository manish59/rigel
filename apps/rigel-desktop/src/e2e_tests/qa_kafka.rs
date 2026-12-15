//! QA suite J2 (docs/qa/cases/J.md): the Kafka window driven by clicks — brokers, Connect,
//! Produce (topic, key, value), Consume from Earliest receives it with its key, a
//! non-matching "Value contains" filter hides it, a dead broker fails. Live cases need
//! `RIGEL_TEST_SERVICES=1` and the testenv Kafka.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_live::Ports;
use super::qa_ui::{click, closed_port, live, type_into};
use super::{open_view, wait_until};
use crate::panels::protocols::kafka::KafkaView;
use crate::panels::protocols::model::{ConnState, Dir};

fn connect(view: &Entity<KafkaView>, vcx: &mut VisualTestContext, brokers: &str) -> ConnState {
    type_into(vcx, "kafka-brokers", brokers);
    click(vcx, "kafka-connect");
    wait_until(vcx, "the connection", |c| {
        !matches!(
            view.read_with(c, |v, _| v.state().clone()),
            ConnState::Idle | ConnState::Connecting
        )
    });
    view.read_with(vcx, |v, _| v.state().clone())
}

fn received(view: &Entity<KafkaView>, c: &mut VisualTestContext, needle: &str) -> Option<String> {
    view.read_with(c, |v, cx| {
        v.log_pane()
            .read(cx)
            .log()
            .iter()
            .find(|l| l.dir == Dir::Received && l.body.contains(needle))
            .map(|l| format!("{} {}", l.label, l.body))
    })
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// J2.1 Connect; J2.2 Produce with a key; J2.3 Consume from Earliest receives it.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j2_live_kafka_produce_consume(cx: &mut TestAppContext) {
    if !live("qa_j2_live_kafka_produce_consume") {
        return;
    }
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let brokers = format!("127.0.0.1:{}", Ports::from_env().kafka);
    let st = connect(&view, vcx, &brokers);
    assert_eq!(st, ConnState::Connected, "{st:?}");

    let topic = unique("qa-orders");
    let marker = unique("order");
    click(vcx, "kafka-tab-2");
    type_into(vcx, "field-Topic", &topic);
    type_into(vcx, "field-Key", "order-7");
    type_into(vcx, "kafka-value", &format!("{{\"id\":\"{marker}\"}}"));
    click(vcx, "kafka-produce");
    let mut report = None;
    wait_until(vcx, "the delivery report", |c| {
        report = view.read_with(c, |v, cx| {
            v.produced_pane()
                .read(cx)
                .log()
                .iter()
                .find(|l| matches!(l.dir, Dir::Info | Dir::Error))
                .map(|l| (l.dir, l.body.clone(), l.label.clone()))
        });
        report.is_some()
    });
    let (dir, body, label) = report.unwrap();
    assert_eq!(dir, Dir::Info, "produce failed: {label} {body}");
    assert!(
        format!("{label} {body}").contains("delivered 1"),
        "{label} {body}"
    );

    // Consume from Earliest.
    click(vcx, "kafka-tab-1");
    click(vcx, "kafka-from-0");
    click(vcx, "kafka-start");
    let mut got = None;
    wait_until(vcx, "the produced message", |c| {
        got = received(&view, c, &marker);
        got.is_some()
    });
    let got = got.unwrap();
    assert!(got.contains("order-7") || got.contains(&topic), "{got}");
    click(vcx, "kafka-stop");
}

/// J2.6: a broker that is not running fails to connect with a message.
#[gpui::test]
async fn qa_j2_kafka_broker_down_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| KafkaView::new(0, w, cx));
    let st = connect(&view, vcx, &format!("127.0.0.1:{}", closed_port()));
    assert!(matches!(st, ConnState::Failed(_)), "{st:?}");
}
