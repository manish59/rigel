//! End-to-end assertions: `pm.db`, `pm.messages` and the combined report, driven through
//! the collection runner with SQLite, the capture server and an in-process message source.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rigel_capture::{Capture, CaptureOptions};
use rigel_engine::{HttpClient, RunOptions, RunSummary, Runner, Trust};
use rigel_queues::Message;
use rigel_script::{Engines, Limits, VariableScopes};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request as WmRequest, Respond, ResponseTemplate};

use rigel_hubs::DbHub;
use rigel_hubs::MessageHub;

pub(crate) const RUN_ID: &str = "r42";
const EMAIL: &str = "run-r42+signup@test.local";

pub(crate) fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

/// The shipped example, with its Kafka source swapped for an in-process one.
fn example(dir: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/e2e-signup");
    let root = dir.join("e2e-signup");
    copy_dir(&src, &root);
    for f in ["01-signup.req.toml", "02-verify.req.toml"] {
        let p = root.join(f);
        let t = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, t.replace("kafka:user-events", "mem:user-events")).unwrap();
    }
    let db = dir.join("app.db");
    let local = root.join("environments/local.toml");
    let rigel = std::fs::read_to_string(&local).unwrap();
    std::fs::write(
        &local,
        rigel.replace(
            "value = \"app.db\"",
            // A TOML literal string: Windows paths contain backslashes.
            &format!("value = '{}'", db.display()),
        ),
    )
    .unwrap();
    root
}

fn db_vars(root: &Path) -> VariableScopes {
    let c = rigel_model::fs::load_collection(root).unwrap();
    let mut v = VariableScopes::default();
    for var in &c.environment("local").unwrap().variables {
        v.environment.insert(var.key.clone(), var.value.clone());
    }
    v
}

/// Give the run an environment holding the secret variable `key`, its value supplied as an
/// override (as `RIGEL_SECRET_<KEY>` does).
pub(crate) fn secret_env(opts: &mut RunOptions, key: &str, value: &str) {
    opts.environment
        .get_or_insert_with(|| rigel_model::Environment {
            name: "test".into(),
            ..Default::default()
        })
        .variables
        .push(rigel_model::Variable {
            key: key.into(),
            value: String::new(),
            enabled: true,
            secret: true,
            description: None,
        });
    opts.environment_overrides.insert(key.into(), value.into());
}

fn hub(root: &Path, production: bool, allow_prod: bool) -> Arc<DbHub> {
    DbHub::new(
        root.to_path_buf(),
        db_vars(root),
        None,
        production,
        allow_prod,
    )
}

async fn db(h: &DbHub, arg: Value) -> Result<Value, String> {
    h.run(arg, Duration::from_secs(10)).await
}

async fn create_users(h: &DbHub) {
    db(
        h,
        json!({"op": "exec", "conn": "app", "sql":
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, verified INTEGER NOT NULL DEFAULT 0)"}),
    )
    .await
    .unwrap();
}

/// A tiny SMTP client: one message.
async fn send_mail(addr: std::net::SocketAddr, rcpt: &str, data: &str) {
    let s = TcpStream::connect(addr).await.unwrap();
    let (rd, mut wr) = s.into_split();
    let mut rd = BufReader::new(rd);
    let mut line = String::new();
    rd.read_line(&mut line).await.unwrap();
    for cmd in [
        "EHLO t".to_owned(),
        "MAIL FROM:<app@example.test>".to_owned(),
        format!("RCPT TO:<{rcpt}>"),
        "DATA".to_owned(),
    ] {
        wr.write_all(format!("{cmd}\r\n").as_bytes()).await.unwrap();
        loop {
            line.clear();
            rd.read_line(&mut line).await.unwrap();
            if line.as_bytes().get(3) != Some(&b'-') {
                break;
            }
        }
    }
    wr.write_all(format!("{data}\r\n.\r\n").as_bytes())
        .await
        .unwrap();
    line.clear();
    rd.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("250"), "{line}");
    wr.write_all(b"QUIT\r\n").await.unwrap();
}

/// The app under test: signup inserts a row and mails a code; verify checks the code and
/// publishes `user.verified`.
struct App {
    db_path: PathBuf,
    smtp: std::net::SocketAddr,
    events: mpsc::Sender<Message>,
}

impl Respond for App {
    fn respond(&self, req: &WmRequest) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        let email = body["email"].as_str().unwrap().to_owned();
        match req.url.path() {
            "/signup" => {
                // Side effects run on their own runtime and finish before the 202.
                let (db_path, smtp) = (self.db_path.clone(), self.smtp);
                std::thread::spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(async {
                            let conn = rigel_db::ConnectionConfig {
                                database: Some(db_path.display().to_string()),
                                allow_writes: true,
                                ..rigel_db::ConnectionConfig::new("sqlite")
                            };
                            let ctx = rigel_db::ResolveContext {
                                vars: &VariableScopes::default(),
                                store: None,
                                scope: "t",
                                environment: None,
                            };
                            let spec = conn.resolve(&ctx).unwrap();
                            let d = rigel_db::Database::open(
                                &rigel_db::Registry::with_builtin(),
                                &spec,
                                rigel_db::WritePolicy::default(),
                            )
                            .await
                            .unwrap();
                            d.execute(
                                "INSERT INTO users (email) VALUES (?)",
                                &[rigel_db::DbValue::Text(email.clone())],
                            )
                            .await
                            .unwrap();
                            d.close().await.unwrap();
                            send_mail(
                                smtp,
                                &email,
                                &format!(
                                    "To: {email}\r\nSubject: Welcome aboard\r\n\r\nYour code is 482913."
                                ),
                            )
                            .await;
                        });
                })
                .join()
                .unwrap();
                ResponseTemplate::new(202)
            }
            "/verify" if body["code"] == "482913" => {
                let m = Message::new(
                    "user-events",
                    json!({"type": "user.verified", "user_id": 7, "email": email}).to_string(),
                );
                self.events.try_send(m).unwrap();
                ResponseTemplate::new(200)
            }
            _ => ResponseTemplate::new(400),
        }
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: Arc<DbHub>,
    msgs: Arc<MessageHub>,
    events: mpsc::Sender<Message>,
    cap: Capture,
    server: MockServer,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = example(dir.path());
    let db = hub(&root, false, false);
    create_users(&db).await;
    let msgs = MessageHub::new(root.clone());
    let (tx, rx) = mpsc::channel::<Message>(16);
    msgs.register_memory("user-events", Box::new(rx));
    let cap = Capture::start(CaptureOptions {
        smtp: Some("127.0.0.1:0".parse().unwrap()),
        http: Some("127.0.0.1:0".parse().unwrap()),
        ..CaptureOptions::default()
    })
    .await
    .unwrap();
    let server = MockServer::start().await;
    let app = || App {
        db_path: dir.path().join("app.db"),
        smtp: cap.smtp_addr.unwrap(),
        events: tx.clone(),
    };
    for p in ["/signup", "/verify"] {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(app())
            .mount(&server)
            .await;
    }
    Harness {
        _dir: dir,
        root,
        db,
        msgs,
        events: tx,
        cap,
        server,
    }
}

impl Harness {
    fn options(&self) -> RunOptions {
        let mut globals = rigel_script::VarMap::new();
        globals.insert("base_url".into(), self.server.uri());
        RunOptions {
            db: Some(self.db.clone() as Arc<dyn rigel_script::DbService>),
            messages: Some(self.msgs.clone() as Arc<dyn rigel_script::MessageService>),
            capture: Some(self.cap.handler(Some(RUN_ID.into()))),
            run_id: Some(RUN_ID.into()),
            base_dir: self.root.clone(),
            run_values: globals,
            script_limits: Limits {
                timeout: Duration::from_secs(15),
                ..Limits::default()
            },
            ..RunOptions::default()
        }
    }

    async fn run(&self, opts: &RunOptions) -> RunSummary {
        let c = rigel_model::fs::load_collection(&self.root).unwrap();
        Runner::new(HttpClient::new(None), Engines::default())
            .run(&c, opts, |_| {})
            .await
    }

    async fn users(&self) -> usize {
        db(
            &self.db,
            json!({"op": "query", "conn": "app", "sql": "SELECT * FROM users"}),
        )
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .len()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signup_example_runs_end_to_end() {
    let h = harness().await;
    let s = h.run(&h.options()).await;
    let _ = &h.events;
    for r in &s.results {
        assert!(!r.failed(), "{}: {:?} {:?}", r.name, r.error, r.tests);
    }
    assert!(s.success(), "{s:#?}");
    assert_eq!(s.results.len(), 2);

    // The timeline: signup did a listen, a db read and a mail wait; verify a message wait.
    let kinds = |i: usize| -> Vec<String> {
        s.results[i]
            .steps
            .iter()
            .map(|st| format!("{} {}", st.kind, st.name))
            .collect()
    };
    assert_eq!(kinds(0), ["messages listen", "db one", "mail wait"]);
    assert_eq!(kinds(1), ["messages wait"]);
    assert!(s.results.iter().flat_map(|r| &r.steps).all(|st| st.ok));

    // The teardown deleted the row, and its exec is on the timeline.
    assert_eq!(h.users().await, 0);
    let td = s
        .hooks
        .iter()
        .find(|x| format!("{:?}", x.kind) == "Teardown");
    let td = td.expect("teardown hook ran");
    assert!(td.ok, "{td:?}");
    assert_eq!(td.steps[0].name, "exec");
    // The outcome carries the connect/run timing note after the row count.
    assert!(
        td.steps[0].outcome.starts_with("1 row(s) affected ("),
        "{}",
        td.steps[0].outcome
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_carry_the_timeline_without_bodies_or_secrets() {
    let h = harness().await;
    let mut opts = h.options();
    // A secret that a script (carelessly) puts into a statement and a message body.
    secret_env(&mut opts, "api_key", "SUPERSECRET-123");
    let mut c = rigel_model::fs::load_collection(&h.root).unwrap();
    let leaky = r#"
        pm.test("leaky", async () => {
          await pm.db.query("app", "SELECT '" + pm.collectionVariables.get("api_key") + "' AS k");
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
    let s = Runner::new(HttpClient::new(None), Engines::default())
        .run(&c, &opts, |_| {})
        .await;
    let first = &s.results[0];
    let q = first.steps.iter().find(|x| x.name == "query").unwrap();
    assert!(!q.target.contains("SUPERSECRET"), "{q:?}");
    assert!(q.target.contains("***"), "{q:?}");

    let json = serde_json::to_string(&s).unwrap();
    assert!(!json.contains("SUPERSECRET"));
    assert!(
        !json.contains("482913"),
        "mail bodies stay out of the report"
    );
    assert!(json.contains("\"steps\""));

    let html = crate::report_html::html(&s);
    assert!(html.contains("End-to-end timeline"));
    assert!(html.contains("db query"));
    assert!(!html.contains("SUPERSECRET"));

    let junit = crate::report::junit(&s).unwrap();
    assert!(junit.contains("system-out"));
    assert!(junit.contains("db query"));
    assert!(!junit.contains("SUPERSECRET"));
}

#[tokio::test]
async fn db_reads_params_one_and_row_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let root = example(dir.path());
    let h = hub(&root, false, false);
    create_users(&h).await;
    db(&h, json!({"op":"exec","conn":"app","sql":"INSERT INTO users (email) VALUES (?), (?)","params":["a@x","b@x"]}))
        .await
        .unwrap();
    let rows = db(&h, json!({"op":"query","conn":"app","sql":"SELECT email FROM users WHERE email = ?","params":["a@x"]}))
        .await
        .unwrap();
    assert_eq!(rows, json!([{"email": "a@x"}]));
    let one = db(&h, json!({"op":"one","conn":"app","sql":"SELECT email, verified FROM users WHERE email = ?","params":["b@x"]}))
        .await
        .unwrap();
    assert_eq!(one, json!({"email": "b@x", "verified": 0}));
    let none = db(
        &h,
        json!({"op":"one","conn":"app","sql":"SELECT 1 FROM users WHERE email = 'zz'"}),
    )
    .await;
    assert!(none.unwrap_err().contains("no rows"));
    let many = db(
        &h,
        json!({"op":"one","conn":"app","sql":"SELECT 1 FROM users"}),
    )
    .await;
    assert!(many.unwrap_err().contains("expected one row, got 2"));
    let missing = db(&h, json!({"op":"query","conn":"nope","sql":"SELECT 1"})).await;
    assert!(
        missing
            .unwrap_err()
            .contains("no database connection `nope`")
    );
    h.close_all().await;
}

#[tokio::test]
async fn db_writes_obey_read_only_and_production() {
    let dir = tempfile::tempdir().unwrap();
    let root = example(dir.path());
    let h = hub(&root, false, false);
    create_users(&h).await;
    h.close_all().await;

    // A connection without `allow_writes` is read-only.
    std::fs::write(
        root.join("connections/databases/ro.toml"),
        format!(
            "kind = \"sqlite\"\ndatabase = '{}'\n",
            dir.path().join("app.db").display()
        ),
    )
    .unwrap();
    let h = hub(&root, false, false);
    let w = db(
        &h,
        json!({"op":"exec","conn":"ro","sql":"DELETE FROM users"}),
    )
    .await;
    assert!(w.unwrap_err().contains("read-only"));
    let w = db(
        &h,
        json!({"op":"query","conn":"ro","sql":"DELETE FROM users"}),
    )
    .await;
    assert!(
        w.unwrap_err().contains("read-only"),
        "writes are refused through query too"
    );
    assert!(
        db(
            &h,
            json!({"op":"query","conn":"ro","sql":"SELECT 1 AS one"})
        )
        .await
        .is_ok()
    );
    h.close_all().await;

    // Production refuses writes even on a writable connection...
    let prod = hub(&root, true, false);
    let w = db(
        &prod,
        json!({"op":"exec","conn":"app","sql":"DELETE FROM users"}),
    )
    .await;
    assert!(
        w.unwrap_err().contains("production"),
        "refused in production"
    );
    // ...reads still work...
    assert!(
        db(
            &prod,
            json!({"op":"query","conn":"app","sql":"SELECT * FROM users"})
        )
        .await
        .is_ok()
    );
    prod.close_all().await;
    // ...unless the run has --allow-prod-writes.
    let allowed = hub(&root, true, true);
    let n = db(
        &allowed,
        json!({"op":"exec","conn":"app","sql":"DELETE FROM users"}),
    )
    .await
    .unwrap();
    assert_eq!(n, json!(0));
    allowed.close_all().await;
}

#[tokio::test]
async fn db_query_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = example(dir.path());
    let h = hub(&root, false, false);
    create_users(&h).await;
    let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x < 30000000) SELECT count(*) FROM c";
    let t = db(
        &h,
        json!({"op":"query","conn":"app","sql":sql,"timeout_ms":50}),
    )
    .await;
    assert!(t.unwrap_err().contains("timed out"));
}

#[tokio::test]
async fn pm_db_is_denied_without_a_host_and_in_restricted_mode() {
    let h = harness().await;
    // No services configured: a clear error, recorded as a failed step.
    let mut opts = h.options();
    opts.db = None;
    opts.messages = None;
    let s = h.run(&opts).await;
    assert!(!s.success());
    let st = s.results[0]
        .steps
        .iter()
        .find(|x| x.kind == "messages")
        .unwrap();
    assert!(!st.ok);
    assert!(st.outcome.contains("not available"), "{st:?}");

    // Restricted trust runs no scripts, so nothing reaches the database.
    db(&h.db, json!({"op":"exec","conn":"app","sql":"INSERT INTO users (email) VALUES (?)","params":[EMAIL]}))
        .await
        .unwrap();
    let before = h.users().await;
    let mut opts = h.options();
    opts.trust = Trust::Restricted;
    let s = h.run(&opts).await;
    assert!(s.results.iter().all(|r| r.steps.is_empty()));
    assert!(s.hooks.iter().all(|x| x.steps.is_empty()));
    // The requests still ran (the app added a row); no teardown script deleted anything.
    assert_eq!(h.users().await, before + 1, "no script ran");
}

#[tokio::test]
async fn messages_wait_matches_times_out_and_keeps_the_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let root = example(dir.path());
    let msgs = MessageHub::new(root);
    let (tx, rx) = mpsc::channel::<Message>(16);
    msgs.register_memory("q", Box::new(rx));
    let mk = |key: &str, body: Value| {
        let mut m = Message::new("q", body.to_string());
        m.key = Some(key.into());
        m.headers.push(("kind".into(), "evt".into()));
        m
    };
    tx.send(mk("a", json!({"type": "other"}))).await.unwrap();
    tx.send(mk("b", json!({"type": "user.verified", "n": {"id": 9}})))
        .await
        .unwrap();
    let wait = |m: Value, t: u64| json!({"op":"wait","source":"mem:q","match":m,"timeout_ms":t});
    // Matches on json path + key + header + bodyContains.
    let r = msgs
        .run(
            wait(json!({"key":"b","json":{"path":"$.n.id","value":9},"header":{"name":"kind","value":"evt"},"bodyContains":"verified"}), 2000),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(r["json"]["type"], "user.verified");
    assert_eq!(r["key"], "b");
    assert_eq!(r["headers"]["kind"], "evt");
    // Nothing else is queued: a timeout, reported with the source.
    let e = msgs
        .run(wait(json!({"key":"zzz"}), 100), Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("timed out"), "{e:#}");
    // The source is still open and keeps working after a timeout.
    tx.send(mk("c", json!({"late": true}))).await.unwrap();
    let r = msgs
        .run(wait(json!({"key":"c"}), 2000), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(r["json"]["late"], true);
}

#[tokio::test]
async fn message_sources_and_profiles_fail_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    rigel_model::project::create_project(&root, "msgs").unwrap();
    let msgs = MessageHub::new(root.clone());
    let run = |arg: Value| {
        let msgs = msgs.clone();
        async move {
            msgs.run(arg, Duration::from_secs(2))
                .await
                .map_err(|e| format!("{e:#}"))
        }
    };
    let e = run(json!({"op":"wait","source":"nonsense"}))
        .await
        .unwrap_err();
    assert!(e.contains("kind:target"), "{e}");
    let e = run(json!({"op":"wait","source":"kafka:orders"}))
        .await
        .unwrap_err();
    assert!(e.contains("no messaging profile `kafka`"), "{e}");
    let e = run(json!({"op":"wait","source":"mem:none"}))
        .await
        .unwrap_err();
    assert!(e.contains("no in-process source"), "{e}");
    std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
    std::fs::write(
        root.join("connections/messaging/mqtt.toml"),
        "host = \"h\"\npassword = \"hunter2\"\n",
    )
    .unwrap();
    let e = run(json!({"op":"wait","source":"mqtt:t"}))
        .await
        .unwrap_err();
    assert!(e.contains("secrets are never stored"), "{e}");
    assert!(!e.contains("hunter2"));
    std::fs::write(
        root.join("connections/messaging/mqtt.toml"),
        "host = \"h\"\npassword_env = \"RIGEL_E2E_UNSET_VAR\"\n",
    )
    .unwrap();
    let e = run(json!({"op":"wait","source":"mqtt:t"}))
        .await
        .unwrap_err();
    assert!(e.contains("RIGEL_E2E_UNSET_VAR"), "{e}");
}
