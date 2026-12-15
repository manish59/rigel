//! `pm.messages.publish`: round trips on the in-process source, the shipped `e2e-orders`
//! example, trust, policy, masking, and Kafka request building (no broker needed).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rigel_engine::{HttpClient, RunOptions, RunSummary, Runner, Trust};
use rigel_queues::Message;
use rigel_script::{Engines, Limits};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request as WmRequest, Respond, ResponseTemplate};

use crate::e2e_tests::{RUN_ID, copy_dir};
use rigel_hubs::MessageHub;

type Seen = Arc<std::sync::Mutex<Vec<Message>>>;
type OrderMap = Arc<std::sync::Mutex<HashMap<String, Value>>>;

struct Orders {
    _dir: tempfile::TempDir,
    root: PathBuf,
    msgs: Arc<MessageHub>,
    server: MockServer,
    /// Orders the app created, by id.
    orders: OrderMap,
    /// Messages the app consumed from `orders`.
    seen: Seen,
}

struct OrderLookup(OrderMap);

impl Respond for OrderLookup {
    fn respond(&self, req: &WmRequest) -> ResponseTemplate {
        let id = req.url.path().trim_start_matches("/orders/").to_owned();
        match self.0.lock().unwrap().get(&id) {
            Some(o) => ResponseTemplate::new(200).set_body_json(o),
            None => ResponseTemplate::new(404),
        }
    }
}

/// The shipped `e2e-orders` example, with both Kafka sources swapped for in-process ones,
/// and an "app" that consumes `orders`, stores the order after a delay and emits
/// `order.processed`.
async fn orders() -> Orders {
    let dir = tempfile::tempdir().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf();
    let root = dir.path().join("e2e-orders");
    copy_dir(&repo.join("examples/e2e-orders"), &root);
    let p = root.join("01-order-flow.req.toml");
    let t = std::fs::read_to_string(&p).unwrap();
    std::fs::write(
        &p,
        t.replace("kafka:order-events", "mem:order-events")
            .replace("kafka:orders", "mem:orders"),
    )
    .unwrap();
    let msgs = MessageHub::new(root.clone());
    let (otx, mut orx) = mpsc::channel::<Message>(16);
    let (etx, erx) = mpsc::channel::<Message>(16);
    msgs.register_memory_sink("orders", otx);
    msgs.register_memory("order-events", Box::new(erx));
    let orders: OrderMap = Arc::default();
    let seen: Seen = Arc::default();
    {
        let (orders, seen) = (orders.clone(), seen.clone());
        tokio::spawn(async move {
            while let Some(m) = orx.recv().await {
                let v: Value = serde_json::from_slice(&m.body).unwrap();
                seen.lock().unwrap().push(m);
                // The order is not visible right away: the API has to be polled.
                tokio::time::sleep(Duration::from_millis(400)).await;
                let id = v["order_id"].as_str().unwrap().to_owned();
                orders.lock().unwrap().insert(id.clone(), v);
                let mut out = Message::new(
                    "order-events",
                    json!({"type": "order.processed", "order_id": id}).to_string(),
                );
                out.key = Some(id);
                let _ = etx.send(out).await;
            }
        });
    }
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(r"^/orders/.+"))
        .respond_with(OrderLookup(orders.clone()))
        .mount(&server)
        .await;
    Orders {
        _dir: dir,
        root,
        msgs,
        server,
        orders,
        seen,
    }
}

impl Orders {
    fn options(&self) -> RunOptions {
        let mut vars = rigel_script::VarMap::new();
        vars.insert("base_url".into(), self.server.uri());
        RunOptions {
            messages: Some(self.msgs.clone() as Arc<dyn rigel_script::MessageService>),
            run_id: Some(RUN_ID.into()),
            base_dir: self.root.clone(),
            run_values: vars,
            script_limits: Limits {
                timeout: Duration::from_secs(15),
                ..Limits::default()
            },
            ..RunOptions::default()
        }
    }

    async fn run(&self, c: &rigel_model::Collection, opts: &RunOptions) -> RunSummary {
        Runner::new(HttpClient::new(None), Engines::default())
            .run(c, opts, |_| {})
            .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orders_example_publishes_polls_and_waits() {
    let h = orders().await;
    let c = rigel_model::fs::load_collection(&h.root).unwrap();
    let s = h.run(&c, &h.options()).await;
    for r in &s.results {
        assert!(!r.failed(), "{}: {:?} {:?}", r.name, r.error, r.tests);
    }
    assert!(s.success(), "{s:#?}");

    // The timeline shows the publish as a step, between the listen and the wait.
    let steps: Vec<String> = s.results[0]
        .steps
        .iter()
        .map(|st| format!("{} {} {}", st.kind, st.name, st.target))
        .collect();
    assert_eq!(
        steps,
        [
            "messages listen mem:order-events",
            "messages publish mem:orders",
            "messages wait mem:order-events"
        ]
    );
    assert_eq!(s.results[0].steps[1].outcome, "published");

    // The app received the key, headers and JSON-encoded value.
    let seen = h.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].key.as_deref(), Some("ord-r42"));
    assert_eq!(seen[0].header("x-test-run"), Some("r42"));
    assert_eq!(h.orders.lock().unwrap()["ord-r42"]["total"], 42);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restricted_trust_runs_no_publish() {
    let h = orders().await;
    let c = rigel_model::fs::load_collection(&h.root).unwrap();
    let mut opts = h.options();
    opts.trust = Trust::Restricted;
    let s = h.run(&c, &opts).await;
    assert!(s.results.iter().all(|r| r.steps.is_empty()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.seen.lock().unwrap().is_empty(), "nothing was published");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn publish_steps_and_errors_never_leak_secrets() {
    let h = orders().await;
    let mut c = rigel_model::fs::load_collection(&h.root).unwrap();
    let leaky = r#"
        pm.test("leaky", async () => {
          const k = pm.collectionVariables.get("api_key");
          await pm.messages.publish({ source: "mem:nowhere-" + k, value: { token: k } });
        });
        "#;
    if let rigel_model::Item::Request(r) = &mut c.root.items[0] {
        r.request
            .scripts
            .tests
            .as_mut()
            .unwrap()
            .code
            .push_str(leaky);
    }
    let mut opts = h.options();
    crate::e2e_tests::secret_env(&mut opts, "api_key", "SUPERSECRET-123");
    let s = h.run(&c, &opts).await;
    let st = s.results[0]
        .steps
        .iter()
        .find(|x| x.target.starts_with("mem:nowhere"))
        .expect("the failed publish is on the timeline");
    assert!(!st.ok);
    assert!(st.target.contains("***"), "{st:?}");
    let json = serde_json::to_string(&s).unwrap();
    if let Some(i) = json.find("SUPERSECRET") {
        panic!(
            "leak: {}",
            &json[i.saturating_sub(200)..(i + 100).min(json.len())]
        );
    }
    assert!(!crate::report_html::html(&s).contains("SUPERSECRET"));
    assert!(!crate::report::junit(&s).unwrap().contains("SUPERSECRET"));
}

#[tokio::test]
async fn publish_then_wait_round_trips_on_the_in_process_source() {
    let dir = tempfile::tempdir().unwrap();
    let msgs = MessageHub::new(dir.path().to_path_buf());
    let (tx, rx) = mpsc::channel::<Message>(4);
    msgs.register_memory_sink("loop", tx);
    msgs.register_memory("loop", Box::new(rx));
    let r = msgs
        .run(
            json!({"op":"publish","source":"mem:loop","key":"k1","value":{"a":{"b":1}},"headers":{"h":"v","n":3}}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    let m = msgs
        .run(
            json!({"op":"wait","source":"mem:loop","match":{"json":{"path":"$.a.b","value":1}},"timeout_ms":1000}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(m["key"], "k1");
    assert_eq!(m["headers"]["h"], "v");
    assert_eq!(m["headers"]["n"], "3");
    // A plain string is sent as is, not JSON-quoted.
    msgs.run(
        json!({"op":"publish","source":"mem:loop","value":"hello"}),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let m = msgs
        .run(
            json!({"op":"wait","source":"mem:loop","timeout_ms":1000}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(m["body"], "hello");
    let e = msgs
        .run(
            json!({"op":"publish","source":"mem:missing","value":"x"}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("no in-process sink"), "{e:#}");
}

#[derive(Debug)]
struct DenyHost(&'static str);

impl rigel_engine::single::SendGuard for DenyHost {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        // The broker connection is checked (CONNECT), then the publish itself (PUBLISH).
        assert!(matches!(method, "CONNECT" | "PUBLISH"), "{method}");
        if url.contains(self.0) {
            Err(format!("host {} is on the deny list", self.0))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn publish_honours_allow_publish_and_the_policy_deny_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
    let msgs = MessageHub::new(root.clone());
    let publish = |src: &str| {
        let msgs = msgs.clone();
        let src = src.to_owned();
        async move {
            msgs.run(
                json!({"op":"publish","source":src,"value":"x"}),
                Duration::from_secs(2),
            )
            .await
            .map_err(|e| format!("{e:#}"))
        }
    };
    // `allow_publish = false` forbids publishing through that profile.
    std::fs::write(
        root.join("connections/messaging/kafka.toml"),
        "brokers = \"blocked.example:9092\"\nallow_publish = false\n",
    )
    .unwrap();
    let e = publish("kafka:orders").await.unwrap_err();
    assert!(e.contains("allow_publish"), "{e}");

    // A policy deny list is consulted for the broker host before any connection.
    std::fs::write(
        root.join("connections/messaging/kafka.toml"),
        "brokers = \"ok.example:9092,blocked.example:9092\"\n",
    )
    .unwrap();
    msgs.set_guard(Arc::new(DenyHost("blocked.example")));
    let e = publish("kafka:orders").await.unwrap_err();
    assert!(e.contains("refused by policy"), "{e}");
    assert!(e.contains("deny list"), "{e}");

    std::fs::write(
        root.join("connections/messaging/redis.toml"),
        "url = \"redis://user:hunter2@blocked.example:6379\"\n",
    )
    .unwrap();
    let e = publish("redis:channel:news").await.unwrap_err();
    assert!(e.contains("refused by policy"), "{e}");
    assert!(!e.contains("hunter2"), "credentials stay out: {e}");

    let e = publish("mem:nope").await.unwrap_err();
    assert!(e.contains("no in-process sink"), "{e}");
}

/// RIGEL-AUDIT-081, with the real policy guard: a database or broker host that a `[hosts]`
/// alias points at a private address is refused before any connection, under a rule scoped
/// to the host's name. `allow_cidrs` admits no host name, so an alias cannot pass it either.
/// The aliases point at 127.0.0.1 port 1, so nothing outside this machine is ever dialed.
#[tokio::test(flavor = "multi_thread")]
async fn aliased_hosts_follow_the_address_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
    std::fs::create_dir_all(root.join("connections/databases")).unwrap();
    std::fs::write(
        root.join("connections/messaging/redis.toml"),
        "url = \"redis://cache.example:1\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("connections/databases/orders.toml"),
        "kind = \"postgres\"\nhost = \"db.example\"\nport = 1\n",
    )
    .unwrap();
    let mut hosts = std::collections::BTreeMap::new();
    hosts.insert("cache.example".to_owned(), "127.0.0.1".parse().unwrap());
    hosts.insert("db.example".to_owned(), "127.0.0.1".parse().unwrap());
    let aliases = rigel_model::hosts::HostAliases::new(&hosts);
    let guard = |rule: &str| -> Arc<dyn rigel_engine::single::SendGuard> {
        let p = rigel_policy::Policy::parse(
            &format!("version = 1\n[[rule]]\nid = \"np\"\n{rule}"),
            rigel_policy::Level::Org,
        )
        .unwrap();
        Arc::new(rigel_policy::PolicyGuard::new(Arc::new(p), None, None))
    };
    for rule in [
        "hosts = [\"*.example\"]\nno_private_networks = true\n",
        "allow_cidrs = [\"203.0.113.0/24\"]\n",
    ] {
        let msgs = MessageHub::new(root.clone());
        msgs.set_context(rigel_hubs::HubContext {
            aliases: aliases.clone(),
            ..Default::default()
        });
        msgs.set_guard(guard(rule));
        let e = msgs
            .run(
                json!({"op":"publish","source":"redis:channel:news","value":"x"}),
                Duration::from_secs(5),
            )
            .await
            .map_err(|e| format!("{e:#}"))
            .unwrap_err();
        assert!(
            e.contains("cache.example:1 refused by policy") && e.contains("np"),
            "{rule}: {e}"
        );
        let db = rigel_hubs::db::DbHub::with_store(
            root.clone(),
            Default::default(),
            None,
            false,
            false,
            Arc::new(rigel_secrets::MemoryStore::new()),
        );
        db.set_host_aliases(aliases.clone());
        db.set_guard(guard(rule));
        let e = db
            .run(
                json!({"conn":"orders","sql":"select 1"}),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(
            e.contains("db.example:1 refused by policy") && e.contains("np"),
            "{rule}: {e}"
        );
    }
}

#[tokio::test]
async fn kafka_publish_requests_are_built_and_encoded_without_a_broker() {
    use rigel_hubs::publish::{Publish, kafka_spec, kafka_value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let reg = MockServer::start().await;
    let avro = r#"{"type":"record","name":"Order","fields":[{"name":"id","type":"string"},{"name":"total","type":"long"}]}"#;
    Mock::given(method("GET"))
        .and(path("/subjects/orders-value/versions/latest"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"subject":"orders-value","version":1,"id":7,"schema": avro})),
        )
        .mount(&reg)
        .await;
    Mock::given(method("GET"))
        .and(path("/schemas/ids/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"schema": avro})))
        .mount(&reg)
        .await;
    std::fs::create_dir_all(root.join("kafka")).unwrap();
    std::fs::write(
        root.join("kafka/main.kafka.toml"),
        format!(
            "brokers = \"b:9092\"\n[registry]\nurl = \"{}\"\n",
            reg.uri()
        ),
    )
    .unwrap();
    let table: toml::Table = "profile = \"main\"".parse().unwrap();

    // Plain: objects are JSON-encoded, strings go as is.
    let p = Publish::from_arg(&json!({
        "value": {"id": "o1", "total": 5}, "key": "o1", "partition": 2,
        "headers": {"trace": "t-1", "n": 4},
    }));
    let v = kafka_value(&table, root, &p, &|s| s.to_owned(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v, br#"{"id":"o1","total":5}"#);
    let spec = kafka_spec("orders", &p, Some(v));
    assert_eq!(spec.destination, "orders");
    assert_eq!(spec.key.as_deref(), Some(&b"o1"[..]));
    assert_eq!(spec.partition, Some(2));
    assert_eq!(spec.count, 1);
    assert!(spec.headers.contains(&("trace".into(), b"t-1".to_vec())));
    assert!(spec.headers.contains(&("n".into(), b"4".to_vec())));
    let p = Publish::from_arg(&json!({"value": "raw text"}));
    assert_eq!(
        kafka_value(&table, root, &p, &|s| s.to_owned(), None)
            .await
            .unwrap()
            .unwrap(),
        b"raw text"
    );

    // Schema Registry: Confluent wire format (magic byte, big-endian id, Avro body).
    let p = Publish::from_arg(
        &json!({"value": {"id": "o1", "total": 5}, "schema": {"subject": "orders-value"}}),
    );
    let v = kafka_value(&table, root, &p, &|s| s.to_owned(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&v[..5], &[0, 0, 0, 0, 7]);
    assert!(v.len() > 5 && v != br#"{"id":"o1","total":5}"#);
    // By id, and with the value given as a JSON string.
    let p =
        Publish::from_arg(&json!({"value": "{\"id\":\"o1\",\"total\":5}", "schema": {"id": 9}}));
    let v = kafka_value(&table, root, &p, &|s| s.to_owned(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&v[..5], &[0, 0, 0, 0, 9]);
    // Errors are explicit.
    let p = Publish::from_arg(&json!({"value": {}, "schema": {}}));
    let e = kafka_value(&table, root, &p, &|s| s.to_owned(), None)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("subject"), "{e:#}");
    let bare: toml::Table = "brokers = \"b:9092\"".parse().unwrap();
    let p = Publish::from_arg(&json!({"value": {}, "schema": {"id": 1}}));
    let e = kafka_value(&bare, root, &p, &|s| s.to_owned(), None)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("[registry]"), "{e:#}");
}

/// Kafka produce against a live broker; opt in with `RIGEL_TEST_KAFKA=host:port`.
#[tokio::test]
#[ignore = "needs a Kafka broker; run with scripts/test-services.sh test"]
async fn kafka_publish_against_a_live_broker_when_opted_in() {
    let brokers = std::env::var("RIGEL_TEST_KAFKA")
        .expect("set RIGEL_TEST_KAFKA=host:port (scripts/test-services.sh test)");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("connections/messaging")).unwrap();
    std::fs::write(
        dir.path().join("connections/messaging/kafka.toml"),
        format!("brokers = \"{brokers}\"\n"),
    )
    .unwrap();
    let msgs = MessageHub::new(dir.path().to_path_buf());
    let r = msgs
        .run(
            json!({"op":"publish","source":"kafka:rigel-e2e-publish","key":"k","value":{"hello":"world"}}),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
    assert!(r["offset"].is_number() && r["partition"].is_number(), "{r}");
}
