//! Docker-gated integration test against a single-node Redpanda (Kafka API + Schema Registry).
//! Runs only with `RIGEL_DOCKER_TESTS=1`.

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_stream::config::KafkaProfile;
use rigel_stream::filter::MessageFilter;
use rigel_stream::kafka::{KafkaClient, NewTopicSpec};
use rigel_stream::pipeline::Pipeline;
use rigel_stream::registry::{RegistryConfig, SchemaRegistry};
use rigel_stream::{ConsumeSpec, Flow, ProduceSpec, StartPosition, StreamClient, StreamMessage};
use serde_json::{Value, json};

const IMAGE: &str = "redpandadata/redpanda:v24.2.7";

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn start_redpanda(kafka: u16, registry: u16) -> Container {
    let name = format!("rigel-test-redpanda-{}", std::process::id());
    let _ = Command::new("docker").args(["rm", "-f", &name]).output();
    let out = Command::new("docker")
        .args(["run", "-d", "--name", &name])
        .args([
            "-p",
            &format!("{kafka}:{kafka}"),
            "-p",
            &format!("{registry}:{registry}"),
        ])
        .arg(IMAGE)
        .args([
            "redpanda",
            "start",
            "--smp",
            "1",
            "--memory",
            "512M",
            "--overprovisioned",
        ])
        .args(["--node-id", "0", "--mode", "dev-container"])
        .args(["--kafka-addr", &format!("0.0.0.0:{kafka}")])
        .args(["--advertise-kafka-addr", &format!("127.0.0.1:{kafka}")])
        .args(["--schema-registry-addr", &format!("0.0.0.0:{registry}")])
        .output()
        .expect("docker run");
    assert!(
        out.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Container(name)
}

async fn collect(client: &KafkaClient, spec: ConsumeSpec, limit: usize) -> Vec<StreamMessage> {
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    client
        .consume(
            spec,
            Box::new(move |m| {
                let mut g = sink.lock().unwrap();
                g.push(m);
                if g.len() >= limit {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            }),
        )
        .await
        .unwrap();
    got.lock().unwrap().clone()
}

fn spec(topic: &str, start: StartPosition) -> ConsumeSpec {
    ConsumeSpec {
        destination: topic.into(),
        start,
        partitions: Some(vec![0]),
        group: None,
        commit: false,
        stop_at_end: true,
        max_duration: Some(Duration::from_secs(30)),
    }
}

/// The Docker tests are `#[ignore]`d; asked for without `RIGEL_DOCKER_TESTS=1` they fail
/// rather than pass unrun (RIGEL-AUDIT-021).
fn docker_required() {
    assert!(
        std::env::var("RIGEL_DOCKER_TESTS").as_deref() == Ok("1"),
        "set RIGEL_DOCKER_TESTS=1 (Docker) to run this test"
    );
}

fn text(m: &StreamMessage) -> String {
    String::from_utf8(m.value.clone().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with RIGEL_DOCKER_TESTS=1 cargo test -p rigel-stream --test docker_kafka -- --ignored --skip stack_"]
async fn kafka_end_to_end() {
    docker_required();
    let (kp, rp) = (free_port(), free_port());
    let _c = start_redpanda(kp, rp);
    let profile = KafkaProfile {
        brokers: format!("127.0.0.1:{kp}"),
        registry: Some(RegistryConfig {
            url: format!("http://127.0.0.1:{rp}"),
            ..Default::default()
        }),
        ..Default::default()
    };
    let client = KafkaClient::new(&profile).unwrap();

    // Wait for the broker.
    let mut ready = false;
    for _ in 0..60 {
        if client.cluster().await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(ready, "redpanda did not become ready");

    // Topics.
    let create = |name: &str, parts: i32| NewTopicSpec {
        name: name.into(),
        partitions: parts,
        replication: 1,
        configs: vec![("retention.ms".into(), "86400000".into())],
    };
    client.create_topic(&create("events", 3)).await.unwrap();
    let info = client.describe_topic("events").await.unwrap();
    assert_eq!(info.partitions.len(), 3);
    assert_eq!(
        info.configs.get("retention.ms").map(String::as_str),
        Some("86400000")
    );
    assert!(
        client
            .cluster()
            .await
            .unwrap()
            .topics
            .iter()
            .any(|t| t.name == "events")
    );

    // Produce 10 messages to partition 0, with a timestamp gap after the fifth.
    let now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    let mut cut = 0;
    for i in 0..10 {
        if i == 5 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cut = now_ms();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let r = client
            .produce(ProduceSpec {
                destination: "events".into(),
                key: Some(format!("k{}", i % 2).into_bytes()),
                value: Some(
                    format!(
                        r#"{{"n":{i},"tag":"{}"}}"#,
                        if i == 7 { "special" } else { "plain" }
                    )
                    .into_bytes(),
                ),
                headers: vec![("source".into(), b"test".to_vec())],
                partition: Some(0),
                count: 1,
            })
            .await
            .unwrap();
        let f = r.first.as_ref().unwrap();
        assert_eq!((f.partition, f.offset), (0, i64::from(i)));
    }

    // Consume from earliest.
    let all = collect(&client, spec("events", StartPosition::Earliest), 100).await;
    assert_eq!(all.len(), 10);
    assert_eq!(
        all[0].headers,
        vec![("source".to_string(), b"test".to_vec())]
    );
    assert_eq!(all[3].key.as_deref(), Some(&b"k1"[..]));

    // From an offset and from latest.
    let from5 = collect(&client, spec("events", StartPosition::Offset(5)), 100).await;
    assert_eq!(
        from5.iter().map(|m| m.offset).collect::<Vec<_>>(),
        [5, 6, 7, 8, 9]
    );
    assert!(
        collect(&client, spec("events", StartPosition::Latest), 100)
            .await
            .is_empty()
    );

    // From a timestamp.
    let from_ts = collect(&client, spec("events", StartPosition::Timestamp(cut)), 100).await;
    assert_eq!(from_ts.first().map(|m| m.offset), Some(5));
    assert_eq!(from_ts.len(), 5);

    // Count limit via handler.
    assert_eq!(
        collect(&client, spec("events", StartPosition::Earliest), 3)
            .await
            .len(),
        3
    );

    // Pipeline filters + limit.
    let out = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = out.clone();
    let pipeline = Pipeline {
        registry: None,
        filter: MessageFilter {
            jsonpath: Some(
                rigel_stream::filter::JsonPathFilter::new("$.tag", Some("special")).unwrap(),
            ),
            ..Default::default()
        },
        limit: Some(1),
        sink: Box::new(move |v| {
            sink.lock().unwrap().push(v);
            rigel_stream::Flow::Continue
        }),
    };
    client
        .consume(
            spec("events", StartPosition::Earliest),
            pipeline.into_handler(),
        )
        .await
        .unwrap();
    let hits = out.lock().unwrap().clone();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["offset"], 7);
    assert_eq!(hits[0]["value"]["n"], 7);

    // Group lag: consume 4 and commit.
    let mut g = spec("events", StartPosition::Earliest);
    g.group = Some("rigel-group".into());
    g.commit = true;
    assert_eq!(collect(&client, g, 4).await.len(), 4);
    let lag = client
        .group_lag("rigel-group", &["events".to_string()])
        .await
        .unwrap();
    let p0 = lag.partitions.iter().find(|p| p.partition == 0).unwrap();
    assert_eq!((p0.committed, p0.end, p0.lag), (Some(4), 10, 6));
    assert_eq!(lag.total_lag, 6);
    // Uncommitted consumption (no --commit) must not move the group.
    let mut g2 = spec("events", StartPosition::Offset(4));
    g2.group = Some("rigel-group".into());
    assert_eq!(collect(&client, g2, 6).await.len(), 6);
    let lag = client
        .group_lag("rigel-group", &["events".to_string()])
        .await
        .unwrap();
    assert_eq!(lag.total_lag, 6);

    // Avro end to end through the registry.
    client.create_topic(&create("users", 1)).await.unwrap();
    let schema = r#"{"type":"record","name":"User","fields":[{"name":"id","type":"long"},{"name":"name","type":"string"}]}"#;
    let reg = client.registry.clone().unwrap();
    register(
        &format!("http://127.0.0.1:{rp}"),
        "users-value",
        json!({"schema": schema}),
    )
    .await;
    let user = json!({"id": 42, "name": "ada"});
    let bytes = reg.encode("users-value", &user, None).await.unwrap();
    client
        .produce(ProduceSpec {
            destination: "users".into(),
            value: Some(bytes),
            count: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let out = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = out.clone();
    let pipeline = Pipeline {
        registry: Some(reg.clone()),
        filter: MessageFilter::default(),
        limit: None,
        sink: Box::new(move |v| {
            sink.lock().unwrap().push(v);
            rigel_stream::Flow::Continue
        }),
    };
    client
        .consume(
            spec("users", StartPosition::Earliest),
            pipeline.into_handler(),
        )
        .await
        .unwrap();
    let got = out.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["value"], user);
    assert_eq!(got[0]["value_encoding"], "avro");
    assert!(got[0]["schema_id"].as_i64().is_some());

    // Protobuf end to end.
    client.create_topic(&create("pings", 1)).await.unwrap();
    register(
        &format!("http://127.0.0.1:{rp}"),
        "pings-value",
        json!({"schemaType": "PROTOBUF", "schema": "syntax = \"proto3\"; package demo; message Ping { string who = 1; int32 n = 2; }"}),
    )
    .await;
    let reg2 = SchemaRegistry::new(RegistryConfig {
        url: format!("http://127.0.0.1:{rp}"),
        ..Default::default()
    })
    .unwrap();
    let ping = json!({"who": "me", "n": 3});
    let bytes = reg2.encode("pings-value", &ping, None).await.unwrap();
    client
        .produce(ProduceSpec {
            destination: "pings".into(),
            value: Some(bytes),
            count: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let m = collect(&client, spec("pings", StartPosition::Earliest), 1).await;
    assert_eq!(
        reg2.decode(m[0].value.as_deref().unwrap())
            .await
            .unwrap()
            .json,
        ping
    );

    // N copies.
    let reports = client
        .produce(ProduceSpec {
            destination: "events".into(),
            value: Some(b"bulk".to_vec()),
            partition: Some(1),
            count: 500,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(reports.count, 500);
    let mut p1 = spec("events", StartPosition::Earliest);
    p1.partitions = Some(vec![1]);
    let bulk = collect(&client, p1, 1000).await;
    assert_eq!(bulk.len(), 500);
    assert!(bulk.iter().all(|m| text(m) == "bulk"));

    // Groups listing and delete.
    assert!(
        client
            .groups()
            .await
            .unwrap()
            .iter()
            .any(|g| g.name == "rigel-group")
    );
    client.delete_topic("events").await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !client
            .cluster()
            .await
            .unwrap()
            .topics
            .iter()
            .any(|t| t.name == "events")
    );
}

async fn register(base: &str, subject: &str, body: Value) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/subjects/{subject}/versions"))
        .header("Content-Type", "application/vnd.schemaregistry.v1+json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "register {subject}: {}",
        resp.text().await.unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with RIGEL_DOCKER_TESTS=1 cargo test -p rigel-stream --test docker_kafka -- --ignored --skip stack_"]
async fn kafka_consume_stops_promptly_on_an_idle_topic() {
    docker_required();
    let (kp, rp) = (free_port(), free_port());
    let _c = start_redpanda(kp, rp);
    let profile = KafkaProfile {
        brokers: format!("127.0.0.1:{kp}"),
        ..Default::default()
    };
    let client = KafkaClient::new(&profile).unwrap();
    let mut ready = false;
    for _ in 0..60 {
        if client.cluster().await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(ready, "redpanda did not start");
    client
        .create_topic(&NewTopicSpec {
            name: "idle".into(),
            partitions: 1,
            replication: 1,
            configs: vec![],
        })
        .await
        .unwrap();
    let spec = ConsumeSpec {
        destination: "idle".into(),
        start: StartPosition::Latest,
        partitions: None,
        group: Some("rigel-idle-test".into()),
        commit: false,
        stop_at_end: false,
        max_duration: Some(Duration::from_secs(600)),
    };
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    let client = Arc::new(client);
    let run = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .consume_until(spec, Box::new(|_| Flow::Continue), flag)
                .await
        }
    });
    // Let it reach the poll loop on the empty topic.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!run.is_finished());
    let t = std::time::Instant::now();
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let out = tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .expect("consume still running 2 s after cancel")
        .unwrap()
        .unwrap();
    assert_eq!(out.received, 0);
    assert!(!out.timed_out);
    assert!(
        t.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
}

/// Same check against an already running broker (`scripts/test-services.sh up`):
/// needs `RIGEL_TEST_KAFKA` to name it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the testenv Kafka; run with scripts/test-services.sh exec cargo test -p rigel-stream --test docker_kafka stack_ -- --ignored"]
async fn stack_kafka_consume_stops_promptly_on_an_idle_topic() {
    let brokers = std::env::var("RIGEL_TEST_KAFKA")
        .expect("set RIGEL_TEST_KAFKA (scripts/test-services.sh exec)");
    let client = Arc::new(
        KafkaClient::new(&KafkaProfile {
            brokers,
            ..Default::default()
        })
        .unwrap(),
    );
    // The stack auto-creates topics; an explicit create is best effort.
    let topic = std::env::var("RIGEL_TEST_KAFKA_IDLE_TOPIC")
        .unwrap_or_else(|_| format!("rigel-idle-{}", std::process::id()));
    let _ = client
        .create_topic(&NewTopicSpec {
            name: topic.clone(),
            partitions: 1,
            replication: 1,
            configs: vec![],
        })
        .await;
    let spec = ConsumeSpec {
        destination: topic.clone(),
        start: StartPosition::Latest,
        partitions: None,
        group: None,
        commit: false,
        stop_at_end: false,
        max_duration: Some(Duration::from_secs(600)),
    };
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let run = tokio::spawn({
        let (client, flag) = (client.clone(), cancel.clone());
        async move {
            client
                .consume_until(spec, Box::new(|_| Flow::Continue), flag)
                .await
        }
    });
    tokio::time::sleep(Duration::from_secs(5)).await;
    if run.is_finished() {
        panic!(
            "consume ended before the stop: {:?}",
            run.await.unwrap().err()
        );
    }
    let t = std::time::Instant::now();
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let out = tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .expect("consume still running 2 s after cancel")
        .unwrap()
        .unwrap();
    let took = t.elapsed();
    eprintln!("stopped (consumer closed) {took:?} after cancel");
    assert_eq!(out.received, 0);
    assert!(took < Duration::from_millis(1500), "{took:?}");
    if std::env::var("RIGEL_TEST_KAFKA_IDLE_TOPIC").is_err() {
        let _ = client.delete_topic(&topic).await;
    }
}
