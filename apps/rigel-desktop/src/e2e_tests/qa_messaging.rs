//! QA suite J (docs/qa/cases/J.md): the Messaging window driven by clicks — pick the
//! source, type the address, Subscribe → Start, Publish → the message arrives in the live
//! log; wrong credentials and a stopped broker fail with a message.
//!
//! NATS against the in-process server runs in every `cargo test`; Redis pub/sub, MQTT,
//! RabbitMQ and NATS against the testenv brokers need `RIGEL_TEST_SERVICES=1`.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_live::Ports;
use super::qa_ui::{click, closed_port, live, type_into, visible};
use super::{open_view, wait_until};
use crate::panels::protocols::messaging::MessagingView;
use crate::panels::protocols::messaging::model::Source;
use crate::panels::protocols::model::{ConnState, Dir};

/// One broker case: what a user types.
struct Case<'a> {
    source: Source,
    addr: &'a str,
    user: &'a str,
    secret: &'a str,
    publish_to: &'a str,
    listen_on: &'a str,
}

fn source_chip(s: Source) -> String {
    let ix = Source::ALL.iter().position(|x| *x == s).unwrap();
    format!("msg-source-{ix}")
}

fn state(v: &Entity<MessagingView>, c: &mut VisualTestContext) -> ConnState {
    v.read_with(c, |v, _| v.state().clone())
}

/// Fill the connection fields and press Start on the Subscribe tab.
fn start(view: &Entity<MessagingView>, vcx: &mut VisualTestContext, k: &Case) {
    click(vcx, &source_chip(k.source));
    type_into(vcx, "field-Address", k.addr);
    if !k.user.is_empty() {
        type_into(vcx, "field-User", k.user);
    }
    if !k.secret.is_empty() {
        type_into(vcx, "field-Secret", k.secret);
    }
    click(vcx, "msg-tab-1");
    type_into(vcx, "field-Listen on", k.listen_on);
    visible(vcx, "msg-start");
    click(vcx, "msg-start");
    wait_until(vcx, "the subscription", |c| {
        !matches!(state(view, c), ConnState::Idle | ConnState::Connecting)
    });
}

/// Publish `payload` from the Publish tab and wait until the live log shows it.
fn publish_and_receive(
    view: &Entity<MessagingView>,
    vcx: &mut VisualTestContext,
    k: &Case,
    payload: &str,
) -> String {
    click(vcx, "msg-tab-0");
    type_into(vcx, "field-Publish to", k.publish_to);
    type_into(vcx, "field-Payload", payload);
    click(vcx, "msg-publish");
    let mut got = String::new();
    wait_until(vcx, "the message in the live log", |c| {
        view.read_with(c, |v, cx| {
            let log = v.log_pane().read(cx).log();
            if let Some(l) = log
                .iter()
                .find(|l| l.dir == Dir::Received && l.body.contains(payload))
            {
                got = l.label.clone();
                true
            } else {
                false
            }
        })
    });
    got
}

fn round_trip(cx: &mut TestAppContext, k: Case) {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    start(&view, vcx, &k);
    assert_eq!(
        state(&view, vcx),
        ConnState::Connected,
        "{:?}",
        k.source.name()
    );
    let marker = format!(
        "{{\"order\":7,\"qa\":\"{}\"}}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let label = publish_and_receive(&view, vcx, &k, &marker);
    assert!(
        label.contains(k.publish_to.rsplit(':').next().unwrap_or(k.publish_to)),
        "the log names where it came from: {label}"
    );
    // Stop lives on the Subscribe tab.
    click(vcx, "msg-tab-1");
    click(vcx, "msg-stop");
    wait_until(vcx, "stopped", |c| {
        !matches!(state(&view, c), ConnState::Connected)
    });
}

fn fails(cx: &mut TestAppContext, k: Case) -> String {
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    start(&view, vcx, &k);
    match state(&view, vcx) {
        ConnState::Failed(why) => why,
        other => panic!("{}: expected a failure, got {other:?}", k.source.name()),
    }
}

/// J5.1 NATS subscribe + publish against the in-process server (always on).
#[gpui::test]
async fn qa_j5_nats_round_trip_local(cx: &mut TestAppContext) {
    let addr = crate::exec::runtime()
        .block_on(crate::panels::protocols::messaging::demo::nats_server(0))
        .unwrap()
        .to_string();
    round_trip(
        cx,
        Case {
            source: Source::Nats,
            addr: &addr,
            user: "",
            secret: "",
            publish_to: "qa.orders",
            listen_on: "qa.>",
        },
    );
}

/// J4.2 / J5.3: a broker that is not running fails with a message, the UI stays usable.
#[gpui::test]
async fn qa_j_broker_down_fails_correctly(cx: &mut TestAppContext) {
    let addr = format!("127.0.0.1:{}", closed_port());
    for source in [Source::Nats, Source::Mqtt] {
        let why = fails(
            cx,
            Case {
                source,
                addr: &addr,
                user: "",
                secret: "",
                publish_to: "t",
                listen_on: "t",
            },
        );
        assert!(!why.is_empty(), "{}", source.name());
    }
}

/// J3.1 Redis pub/sub (live).
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j3_live_redis_pubsub(cx: &mut TestAppContext) {
    if !live("qa_j3_live_redis_pubsub") {
        return;
    }
    let addr = format!("redis://127.0.0.1:{}", Ports::from_env().redis);
    round_trip(
        cx,
        Case {
            source: Source::Redis,
            addr: &addr,
            user: "",
            secret: "",
            publish_to: "qa.news",
            listen_on: "p:qa.*",
        },
    );
}

/// J4.1 MQTT (live).
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j4_live_mqtt(cx: &mut TestAppContext) {
    if !live("qa_j4_live_mqtt") {
        return;
    }
    let addr = format!("127.0.0.1:{}", Ports::from_env().mqtt);
    round_trip(
        cx,
        Case {
            source: Source::Mqtt,
            addr: &addr,
            user: "",
            secret: "",
            publish_to: "qa/orders",
            listen_on: "qa/#",
        },
    );
}

/// J5.2 NATS (live).
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j5_live_nats(cx: &mut TestAppContext) {
    if !live("qa_j5_live_nats") {
        return;
    }
    let addr = format!("127.0.0.1:{}", Ports::from_env().nats);
    round_trip(
        cx,
        Case {
            source: Source::Nats,
            addr: &addr,
            user: "",
            secret: "",
            publish_to: "qa.orders",
            listen_on: "qa.>",
        },
    );
}

/// J1.1 RabbitMQ: subscribe to a queue, publish to it through the default exchange.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j1_live_amqp_queue(cx: &mut TestAppContext) {
    if !live("qa_j1_live_amqp_queue") {
        return;
    }
    let port = Ports::from_env().amqp;
    // The app under test owns its queues; Rigel's subscribe does not create them (J1.4).
    crate::exec::runtime().block_on(async {
        use rigel_messaging::amqp::{AmqpClient, AmqpConfig, QueueDeclare};
        let cfg = AmqpConfig::from_url(&format!("amqp://rigel:rigel@127.0.0.1:{port}")).unwrap();
        let c = AmqpClient::connect(&cfg).await.unwrap();
        let d = QueueDeclare {
            durable: false,
            exclusive: false,
            auto_delete: false,
        };
        c.declare_queue("qa.orders", &d).await.unwrap();
        c.close().await;
    });
    let addr = format!("127.0.0.1:{port}");
    round_trip(
        cx,
        Case {
            source: Source::Amqp,
            addr: &addr,
            user: "rigel",
            secret: "rigel",
            publish_to: "qa.orders",
            listen_on: "qa.orders",
        },
    );
}

/// J1.4 Subscribing to a queue that does not exist names it (Rigel does not create it).
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j1_live_amqp_missing_queue_fails_correctly(cx: &mut TestAppContext) {
    if !live("qa_j1_live_amqp_missing_queue_fails_correctly") {
        return;
    }
    let addr = format!("127.0.0.1:{}", Ports::from_env().amqp);
    let why = fails(
        cx,
        Case {
            source: Source::Amqp,
            addr: &addr,
            user: "rigel",
            secret: "rigel",
            publish_to: "qa.none",
            listen_on: "qa.no-such-queue",
        },
    );
    assert!(why.contains("qa.no-such-queue"), "{why}");
}

/// J1.3 RabbitMQ with a wrong password: refused, and the error never shows the password.
#[gpui::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored"]
async fn qa_j1_live_amqp_wrong_password_fails_correctly(cx: &mut TestAppContext) {
    if !live("qa_j1_live_amqp_wrong_password_fails_correctly") {
        return;
    }
    let addr = format!("127.0.0.1:{}", Ports::from_env().amqp);
    let why = fails(
        cx,
        Case {
            source: Source::Amqp,
            addr: &addr,
            user: "rigel",
            secret: "not-the-password",
            publish_to: "qa.orders",
            listen_on: "qa.orders",
        },
    );
    assert!(!why.contains("not-the-password"), "{why}");
}
