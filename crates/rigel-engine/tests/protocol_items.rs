//! Saved non-HTTP items run by the collection runner, with fake backends.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_engine::protocol::{ProtocolCall, ProtocolFuture, ProtocolOutput, ProtocolService};
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, ConsumeSpec, DbSpec, Environment, GrpcSpec, KafkaSpec, KeyValue,
    MailSpec, MessageMatch, MessageSpec, PublishSpec, Request, RequestKind, SavedMessage, Script,
    ScriptLang, Scripts, Variable, WaitSpec, WebsocketSpec,
};
use rigel_script::{DbService, MessageService, TestStatus};
use serde_json::{Value, json};

#[derive(Debug, Default)]
struct FakeDb(Mutex<Vec<Value>>);

impl DbService for FakeDb {
    fn call(&self, arg: Value, _: Duration) -> Result<Value, String> {
        self.0.lock().unwrap().push(arg.clone());
        if arg["sql"].as_str() == Some("select boom") {
            return Err("no such table: boom".into());
        }
        Ok(json!([{"id": 1, "name": "ada"}, {"id": 2, "name": "bob"}]))
    }
}

#[derive(Debug, Default)]
struct FakeMsg(Mutex<Vec<Value>>);

impl MessageService for FakeMsg {
    fn call(&self, arg: Value, _: Duration) -> Result<Value, String> {
        self.0.lock().unwrap().push(arg.clone());
        match arg["op"].as_str() {
            Some("publish") => Ok(json!({"published": true})),
            Some("mail") => Ok(json!({
                "accepted": ["qa@h.test"], "rejected": [],
                "messageId": "abc@h.test", "reply": "250 queued", "size": 10,
            })),
            _ => Ok(json!({"key": "k1", "body": "{\"ok\":true}", "json": {"ok": true}})),
        }
    }
}

#[derive(Debug)]
struct FakeProto(Mutex<Vec<Request>>);

impl ProtocolService for FakeProto {
    fn call(&self, call: ProtocolCall) -> ProtocolFuture<'_> {
        self.0.lock().unwrap().push(call.request.clone());
        Box::pin(async move {
            if call.request.kind == RequestKind::Grpc {
                let mut extra = serde_json::Map::new();
                extra.insert("status".into(), json!({"code": 0}));
                return Ok(ProtocolOutput {
                    items: vec![json!({"msg": "hi"})],
                    extra,
                });
            }
            Ok(ProtocolOutput {
                items: vec![json!({"data": "a"}), json!({"data": "b", "json": {"n": 2}})],
                extra: Default::default(),
            })
        })
    }
}

fn tests(code: &str) -> Scripts {
    Scripts {
        tests: Some(Script {
            lang: ScriptLang::Js,
            code: code.into(),
        }),
        ..Default::default()
    }
}

fn write(root: &Path, reqs: Vec<(&str, Request)>) {
    save_collection_meta(
        root,
        &CollectionMeta {
            name: "Items".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
            network: Default::default(),
            git: Default::default(),
        },
    )
    .unwrap();
    for (file, r) in reqs {
        save_request(&root.join(file), &r).unwrap();
    }
}

fn opts(root: &Path, db: &Arc<FakeDb>, msg: &Arc<FakeMsg>, proto: &Arc<FakeProto>) -> RunOptions {
    RunOptions {
        base_dir: root.to_path_buf(),
        environment: Some(Environment {
            name: "local".into(),
            variables: vec![Variable {
                key: "who".into(),
                value: "ada".into(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        db: Some(db.clone()),
        messages: Some(msg.clone()),
        protocols: Some(proto.clone()),
        ..Default::default()
    }
}

#[tokio::test]
async fn every_kind_runs_with_tests_and_steps() {
    let dir = project_dir();
    let mut ws = Request::of_kind("ws", RequestKind::Websocket);
    ws.seq = 1;
    ws.websocket = Some(WebsocketSpec {
        url: "wss://h/{{who}}".into(),
        messages: vec![SavedMessage {
            name: "m".into(),
            format: Default::default(),
            body: "hello {{who}}".into(),
            event: None,
        }],
        ..Default::default()
    });
    ws.scripts = tests(
        r#"
        pm.test("two messages", () => pm.expect(pm.response.messages.length).to.equal(2));
        pm.test("json", () => pm.expect(pm.response.json().messages[1].json.n).to.equal(2));
    "#,
    );
    let mut grpc = Request::of_kind("grpc", RequestKind::Grpc);
    grpc.seq = 2;
    grpc.grpc = Some(GrpcSpec {
        target: "localhost:1".into(),
        service: "pkg.S".into(),
        method: "M".into(),
        message: r#"{"name":"{{who}}"}"#.into(),
        ..Default::default()
    });
    grpc.scripts =
        tests(r#"pm.test("reply", () => pm.expect(pm.response.messages[0].msg).to.equal("hi"));"#);
    let mut db = Request::of_kind("db", RequestKind::Db);
    db.seq = 3;
    db.db = Some(DbSpec {
        connection: "main".into(),
        sql: "select * from users where name = ?".into(),
        params: vec!["{{who}}".into()],
    });
    db.scripts = tests(
        r#"
        pm.test("rows", () => pm.expect(pm.response.rows.length).to.equal(2));
        pm.test("first", () => pm.expect(pm.response.rows[0].name).to.equal("ada"));
    "#,
    );
    let mut produce = Request::of_kind("produce", RequestKind::Kafka);
    produce.seq = 4;
    produce.kafka = Some(KafkaSpec {
        topic: "orders".into(),
        key: "k".into(),
        value: r#"{"who":"{{who}}"}"#.into(),
        headers: vec![KeyValue::new("h", "1")],
        ..Default::default()
    });
    let mut consume = Request::of_kind("consume", RequestKind::Kafka);
    consume.seq = 5;
    consume.kafka = Some(KafkaSpec {
        topic: "orders".into(),
        consume: Some(ConsumeSpec {
            from: "earliest".into(),
            filter: Some(MessageMatch {
                key: Some("k1".into()),
                ..Default::default()
            }),
            limit: 2,
            timeout_ms: 500,
            ..Default::default()
        }),
        ..Default::default()
    });
    consume.scripts =
        tests(r#"pm.test("got two", () => pm.expect(pm.response.messages.length).to.equal(2));"#);
    let mut publish = Request::of_kind("publish", RequestKind::Message);
    publish.seq = 6;
    publish.message = Some(MessageSpec {
        source: "redis:chan".into(),
        publish: Some(PublishSpec {
            value: "x".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut wait = Request::of_kind("wait", RequestKind::Message);
    wait.seq = 7;
    wait.message = Some(MessageSpec {
        source: "redis:chan".into(),
        wait: Some(WaitSpec::default()),
        ..Default::default()
    });
    wait.scripts = tests(
        r#"pm.test("body", () => pm.expect(pm.response.messages[0].json.ok).to.equal(true));"#,
    );
    write(
        dir.path(),
        vec![
            ("a-ws.req.toml", ws),
            ("b-grpc.req.toml", grpc),
            ("c-db.req.toml", db),
            ("d-produce.req.toml", produce),
            ("e-consume.req.toml", consume),
            ("f-publish.req.toml", publish),
            ("g-wait.req.toml", wait),
        ],
    );
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let (fdb, fmsg, fproto) = (
        Arc::new(FakeDb::default()),
        Arc::new(FakeMsg::default()),
        Arc::new(FakeProto(Mutex::default())),
    );
    let summary = Runner::default()
        .run(&collection, &opts(dir.path(), &fdb, &fmsg, &fproto), |_| {})
        .await;
    for r in &summary.results {
        assert!(r.error.is_none(), "{}: {:?}", r.name, r.error);
        assert!(
            r.tests.iter().all(|t| t.status == TestStatus::Passed),
            "{}: {:?}",
            r.name,
            r.tests
        );
    }
    assert_eq!(summary.results.len(), 7);
    // Variables are resolved before the backend sees the item.
    let seen = fproto.0.lock().unwrap();
    assert_eq!(seen[0].websocket.as_ref().unwrap().url, "wss://h/ada");
    assert_eq!(
        seen[0].websocket.as_ref().unwrap().messages[0].body,
        "hello ada"
    );
    assert_eq!(seen[1].grpc.as_ref().unwrap().message, r#"{"name":"ada"}"#);
    let dbs = fdb.0.lock().unwrap();
    assert_eq!(dbs[0]["params"], json!(["ada"]));
    assert_eq!(dbs[0]["op"], "query");
    let msgs = fmsg.0.lock().unwrap();
    assert_eq!(msgs[0]["source"], "kafka:orders");
    assert_eq!(msgs[0]["op"], "publish");
    assert_eq!(msgs[0]["value"], r#"{"who":"ada"}"#);
    assert_eq!(msgs[1]["op"], "wait");
    assert_eq!(msgs[1]["match"]["key"], "k1");
    // Every item adds a step to the e2e timeline.
    let db_item = summary.results.iter().find(|r| r.name == "db").unwrap();
    assert_eq!(db_item.steps.len(), 1);
    assert_eq!(db_item.steps[0].kind, "db");
    assert_eq!(db_item.steps[0].outcome, "2 row(s)");
    let ws_item = summary.results.iter().find(|r| r.name == "ws").unwrap();
    assert_eq!(ws_item.steps[0].kind, "websocket");
    assert_eq!(ws_item.method, "WEBSOCKET");
    let consume_item = summary
        .results
        .iter()
        .find(|r| r.name == "consume")
        .unwrap();
    assert_eq!(consume_item.steps.len(), 2);
}

#[tokio::test]
async fn failing_backend_fails_the_item_and_missing_backend_is_reported() {
    let dir = project_dir();
    let mut db = Request::of_kind("db", RequestKind::Db);
    db.seq = 1;
    db.db = Some(DbSpec {
        connection: "main".into(),
        sql: "select boom".into(),
        params: vec![],
    });
    let mut ws = Request::of_kind("ws", RequestKind::Websocket);
    ws.seq = 2;
    write(dir.path(), vec![("a.req.toml", db), ("b.req.toml", ws)]);
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let (fdb, fmsg, fproto) = (
        Arc::new(FakeDb::default()),
        Arc::new(FakeMsg::default()),
        Arc::new(FakeProto(Mutex::default())),
    );
    let summary = Runner::default()
        .run(&collection, &opts(dir.path(), &fdb, &fmsg, &fproto), |_| {})
        .await;
    assert!(
        summary.results[0]
            .error
            .as_deref()
            .unwrap()
            .contains("no such table")
    );
    assert!(!summary.results[0].steps[0].ok);

    // Without backends the items fail with a clear message instead of panicking.
    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                base_dir: dir.path().to_path_buf(),
                ..Default::default()
            },
            |_| {},
        )
        .await;
    assert!(
        summary.results[0]
            .error
            .as_deref()
            .unwrap()
            .contains("database")
    );
    assert!(
        summary.results[1]
            .error
            .as_deref()
            .unwrap()
            .contains("not available")
    );
}

#[tokio::test]
async fn restricted_workspaces_refuse_items() {
    let dir = project_dir();
    let mut db = Request::of_kind("db", RequestKind::Db);
    db.db = Some(DbSpec {
        connection: "main".into(),
        sql: "select 1".into(),
        params: vec![],
    });
    write(dir.path(), vec![("a.req.toml", db)]);
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let (fdb, fmsg, fproto) = (
        Arc::new(FakeDb::default()),
        Arc::new(FakeMsg::default()),
        Arc::new(FakeProto(Mutex::default())),
    );
    let mut o = opts(dir.path(), &fdb, &fmsg, &fproto);
    o.trust = rigel_engine::Trust::Restricted;
    let summary = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(
        summary.results[0]
            .error
            .as_deref()
            .unwrap()
            .contains("not trusted")
    );
    assert!(fdb.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scripts_read_declared_choices_and_wrong_values_warn() {
    let dir = project_dir();
    let mut r = Request::new("c", "GET", "http://127.0.0.1:1/");
    r.scripts = Scripts {
        pre_request: Some(Script {
            lang: ScriptLang::Js,
            code: r##"pm.test("choices", () => pm.expect(pm.variables.choices("stage").join("|") + "#" + pm.variables.choices("nope").length).to.equal("dev|prod#0")); pm.execution.skipRequest();"##.into(),
        }),
        ..Default::default()
    };
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            name: "C".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
            network: Default::default(),
            git: Default::default(),
        },
    )
    .unwrap();
    save_request(&dir.path().join("a.req.toml"), &r).unwrap();
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let env = Environment {
        name: "e".into(),
        variables: vec![Variable {
            key: "stage".into(),
            value: "weird".into(),
            choices: vec!["dev".into(), "prod".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    let (summary, runtime) = Runner::default()
        .run_full(
            &collection,
            &RunOptions {
                base_dir: dir.path().to_path_buf(),
                environment: Some(env),
                ..Default::default()
            },
            |_| {},
        )
        .await;
    assert!(
        summary.results[0]
            .tests
            .iter()
            .all(|t| t.status == TestStatus::Passed)
            && !summary.results[0].tests.is_empty(),
        "{:?}",
        summary.results[0]
    );
    assert!(
        runtime
            .warnings
            .iter()
            .any(|w| w.contains("`weird`") && w.contains("stage")),
        "{:?}",
        runtime.warnings
    );
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}

/// Records every call; an `expect_none` reports `listenedBefore` only when a `listen` of the
/// same source came first (as the real hub does), unless `deaf` ignores listens.
#[derive(Debug, Default)]
struct RaceMsg {
    calls: Mutex<Vec<Value>>,
    deaf: bool,
}

impl MessageService for RaceMsg {
    fn call(&self, arg: Value, _: Duration) -> Result<Value, String> {
        let mut calls = self.calls.lock().unwrap();
        let listened = !self.deaf
            && calls
                .iter()
                .any(|c| c["op"] == "listen" && c["source"] == arg["source"]);
        calls.push(arg.clone());
        match arg["op"].as_str() {
            Some("publish") => Ok(json!({"published": true})),
            Some("expect_none") => {
                Ok(json!({"absent": true, "windowMs": 10, "listenedBefore": listened}))
            }
            _ => Ok(Value::Null),
        }
    }
}

fn race_collection(dir: &Path) -> rigel_model::Collection {
    let mut send = Request::of_kind("send", RequestKind::Kafka);
    send.seq = 1;
    send.kafka = Some(KafkaSpec {
        topic: "orders".into(),
        value: "{}".into(),
        ..Default::default()
    });
    let mut none = Request::of_kind("none", RequestKind::Kafka);
    none.seq = 2;
    none.kafka = Some(KafkaSpec {
        topic: "orders".into(),
        consume: Some(ConsumeSpec {
            expect: "none".into(),
            timeout_ms: 10,
            ..Default::default()
        }),
        ..Default::default()
    });
    write(dir, vec![("a.req.toml", send), ("b.req.toml", none)]);
    rigel_model::fs::load_collection(dir).unwrap()
}

fn race_opts(dir: &Path, msg: Arc<RaceMsg>) -> RunOptions {
    let mut o = opts(
        dir,
        &Arc::new(FakeDb::default()),
        &Arc::new(FakeMsg::default()),
        &Arc::new(FakeProto(Mutex::default())),
    );
    o.messages = Some(msg);
    o
}

#[tokio::test]
async fn expect_none_listens_before_the_first_item_sends() {
    let dir = project_dir();
    let collection = race_collection(dir.path());
    let msg = Arc::new(RaceMsg::default());
    let o = race_opts(dir.path(), msg.clone());
    let (summary, runtime) = Runner::default().run_full(&collection, &o, |_| {}).await;
    let calls = msg.calls.lock().unwrap();
    let ops: Vec<&str> = calls.iter().map(|c| c["op"].as_str().unwrap()).collect();
    assert_eq!(ops, ["listen", "publish", "expect_none"], "{calls:?}");
    assert!(
        summary.results.iter().all(|r| r.error.is_none()),
        "{summary:?}"
    );
    assert!(runtime.warnings.is_empty(), "{:?}", runtime.warnings);
}

#[tokio::test]
async fn an_expect_none_that_attached_late_is_a_run_warning() {
    let dir = project_dir();
    let collection = race_collection(dir.path());
    let msg = Arc::new(RaceMsg {
        deaf: true,
        ..Default::default()
    });
    let o = race_opts(dir.path(), msg);
    let (_, runtime) = Runner::default().run_full(&collection, &o, |_| {}).await;
    assert_eq!(runtime.warnings.len(), 1, "{:?}", runtime.warnings);
    assert!(runtime.warnings[0].contains("attached when its step began"));
}

#[tokio::test]
async fn mail_item_sends_resolved_fields_and_exposes_the_receipt() {
    let dir = project_dir();
    std::fs::create_dir_all(dir.path().join("fixtures")).unwrap();
    std::fs::write(dir.path().join("fixtures/a.txt"), b"attached").unwrap();
    let mut mail = Request::of_kind("mail", RequestKind::Mail);
    mail.seq = 1;
    mail.mail = Some(MailSpec {
        from: "T <t@h.test>".into(),
        to: vec!["{{who}}@h.test".into()],
        subject: "Hi {{who}}".into(),
        body: "<b>{{who}}</b>".into(),
        html: true,
        headers: vec![KeyValue::new("X-Who", "{{who}}")],
        attachments: vec!["fixtures/a.txt".into()],
        ..Default::default()
    });
    mail.scripts = tests(
        r#"pm.test("receipt", () => {
            pm.expect(pm.response.json().accepted[0]).to.equal("qa@h.test");
            pm.expect(pm.response.json().messageId).to.equal("abc@h.test");
        });"#,
    );
    let mut escape = Request::of_kind("escape", RequestKind::Mail);
    escape.seq = 2;
    escape.mail = Some(MailSpec {
        to: vec!["a@h.test".into()],
        attachments: vec!["../outside.txt".into()],
        ..Default::default()
    });
    write(
        dir.path(),
        vec![("a.req.toml", mail), ("b.req.toml", escape)],
    );
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let (fdb, fmsg, fproto) = (
        Arc::new(FakeDb::default()),
        Arc::new(FakeMsg::default()),
        Arc::new(FakeProto(Mutex::default())),
    );
    let summary = Runner::default()
        .run(&collection, &opts(dir.path(), &fdb, &fmsg, &fproto), |_| {})
        .await;
    let ok = &summary.results[0];
    assert!(ok.error.is_none(), "{:?}", ok.error);
    assert!(
        ok.tests.iter().all(|t| t.status == TestStatus::Passed),
        "{:?}",
        ok.tests
    );
    assert_eq!(ok.steps[0].kind, "mail");
    assert_eq!(ok.steps[0].outcome, "sent to 1 recipient(s)");
    let bad = &summary.results[1];
    assert!(
        bad.error
            .as_deref()
            .unwrap_or("")
            .contains("inside the collection"),
        "{:?}",
        bad.error
    );
    let seen = fmsg.0.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "the escaping attachment never reaches the sender"
    );
    assert_eq!(seen[0]["op"], "mail");
    assert_eq!(seen[0]["to"], json!(["ada@h.test"]));
    assert_eq!(seen[0]["subject"], "Hi ada");
    assert_eq!(seen[0]["html"], "<b>ada</b>");
    assert_eq!(seen[0]["headers"]["X-Who"], "ada");
    assert_eq!(seen[0]["attachments"][0]["filename"], "a.txt");
    assert_eq!(seen[0]["attachments"][0]["base64"], "YXR0YWNoZWQ=");
}
