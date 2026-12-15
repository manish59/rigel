//! Real-service end-to-end tests: Kafka, Postgres, MySQL, SQL Server, Redis, NATS, RabbitMQ
//! (AMQP) and MQTT in Docker. Opt-in: every test is `#[ignore]`d and needs `RIGEL_TEST_SERVICES=1`.
//! Start the stack and run the suite with `scripts/test-services.sh test`.
//!
//! Each behaviour is a `_passes` / `_fails_correctly` pair like `e2e_negative.rs`: the failing
//! variant must exit 1 and put the failed test and its message in the JSON result, the JUnit
//! `<failure>` and the HTML report.
//!
//! Ports and credentials come from the compose file (`testenv/docker-compose.yml`); the
//! existing opt-in variables `RIGEL_TEST_KAFKA` (bootstrap servers), `RIGEL_TEST_PG_URL` and
//! `RIGEL_TEST_MYSQL_URL` override the defaults.

mod common;

use std::sync::atomic::{AtomicU32, Ordering};

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;

/// The tests here are `#[ignore]`d, so `cargo test` lists them as ignored. Asked for
/// (`--ignored`) without the stack, they fail rather than pass unrun (RIGEL-AUDIT-021).
fn enabled() -> bool {
    assert!(
        std::env::var("RIGEL_TEST_SERVICES").as_deref() == Ok("1"),
        "set RIGEL_TEST_SERVICES=1 with the testenv stack running (scripts/test-services.sh test)"
    );
    true
}

/// A name that is unique per test run, so topics, queues and tables never collide.
fn uniq(prefix: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() % 1_000_000);
    format!(
        "{prefix}_{}_{t}_{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn kafka_brokers() -> String {
    std::env::var("RIGEL_TEST_KAFKA").unwrap_or_else(|_| "127.0.0.1:19092".into())
}

const AMQP_URL: &str = "amqp://rigel:rigel@127.0.0.1:15672";

fn profiles(c: &Coll) {
    c.file(
        "messaging/redis.toml",
        "url = \"redis://127.0.0.1:16379\"\n",
    );
    c.file("messaging/nats.toml", "url = \"127.0.0.1:14222\"\n");
    c.file(
        "messaging/mqtt.toml",
        "host = \"127.0.0.1\"\nport = 11883\n",
    );
    c.file(
        "messaging/amqp.toml",
        format!("url = \"{AMQP_URL}\"\ndeclare = true\n"),
    );
    c.file(
        "messaging/kafka.toml",
        format!("brokers = \"{}\"\n", kafka_brokers()),
    );
}

/// Run one `pm.test('check', ...)` script against the fixture server with all profiles present.
fn run_js(js: &str, fails: Option<&str>) {
    let app = Fixture::start();
    let c = Coll::new();
    profiles(&c);
    c.req("t", &request("GET", "/echo", "", js));
    match fails {
        None => c.run_at(&app.url(), &[]).assert_green(),
        Some(msg) => {
            c.assert_fails_correctly(&app.url(), &[], "check", msg);
        }
    }
}

/// A listen + publish + waitFor script. `want` is what the wait filters on.
fn pubsub_js(source: &str, value: &str, want: &str, timeout_ms: u32) -> String {
    format!(
        "pm.test('check', async () => {{
  await pm.messages.listen('{source}');
  await pm.messages.publish({{source: '{source}', value: '{value}'}});
  const m = await pm.messages.waitFor({{source: '{source}', match: {{bodyContains: '{want}'}}}}, {{timeout: {timeout_ms}}});
  pm.expect(m.body).to.include('{value}');
}});"
    )
}

// ------------------------------------------------------------------ Redis

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn redis_real_publish_and_wait_passes() {
    if !enabled() {
        return;
    }
    let src = format!("redis:channel:{}", uniq("news"));
    run_js(&pubsub_js(&src, "hello redis", "hello", 5000), None);
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn redis_real_wait_for_a_missing_message_fails_correctly() {
    if !enabled() {
        return;
    }
    let src = format!("redis:channel:{}", uniq("news"));
    run_js(
        &pubsub_js(&src, "hello redis", "never-sent", 1500),
        Some(""),
    );
}

// ------------------------------------------------------------------ NATS

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn nats_real_publish_and_wait_passes() {
    if !enabled() {
        return;
    }
    let src = format!("nats:{}.>", uniq("orders"));
    let subject = src.replace(".>", ".new");
    let js = format!(
        "pm.test('check', async () => {{
  await pm.messages.listen('{src}');
  await pm.messages.publish({{source: '{subject}', value: {{id: 7}}}});
  const m = await pm.messages.waitFor({{source: '{src}', match: {{json: {{path: '$.id', value: 7}}}}}}, {{timeout: 5000}});
  pm.expect(m.json.id).to.equal(7);
}});"
    );
    run_js(&js, None);
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn nats_real_wait_for_a_wrong_value_fails_correctly() {
    if !enabled() {
        return;
    }
    let src = format!("nats:{}.>", uniq("orders"));
    let subject = src.replace(".>", ".new");
    let js = format!(
        "pm.test('check', async () => {{
  await pm.messages.listen('{src}');
  await pm.messages.publish({{source: '{subject}', value: {{id: 7}}}});
  await pm.messages.waitFor({{source: '{src}', match: {{json: {{path: '$.id', value: 8}}}}}}, {{timeout: 1500}});
}});"
    );
    run_js(&js, Some(""));
}

// ------------------------------------------------------------------ MQTT

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mqtt_real_publish_and_wait_passes() {
    if !enabled() {
        return;
    }
    let src = format!("mqtt:{}/room", uniq("rigel"));
    run_js(&pubsub_js(&src, "hello mqtt", "hello", 5000), None);
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mqtt_real_wait_for_a_missing_message_fails_correctly() {
    if !enabled() {
        return;
    }
    let src = format!("mqtt:{}/room", uniq("rigel"));
    run_js(&pubsub_js(&src, "hello mqtt", "never-sent", 1500), Some(""));
}

// ------------------------------------------------------------------ RabbitMQ (AMQP)

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn amqp_real_publish_and_wait_passes() {
    if !enabled() {
        return;
    }
    let src = format!("amqp:{}", uniq("rigel_q"));
    run_js(&pubsub_js(&src, "hello amqp", "hello", 5000), None);
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn amqp_real_wait_for_a_missing_message_fails_correctly() {
    if !enabled() {
        return;
    }
    let src = format!("amqp:{}", uniq("rigel_q"));
    run_js(&pubsub_js(&src, "hello amqp", "never-sent", 1500), Some(""));
}

// ------------------------------------------------------------------ Kafka

fn kafka_cli(args: &[&str]) -> std::process::Output {
    let brokers = kafka_brokers();
    let mut a = vec!["kafka", "--brokers", brokers.as_str()];
    a.extend_from_slice(args);
    common::rigel(&a)
}

fn kafka_topic() -> String {
    let t = uniq("rigel-e2e").replace('_', "-");
    let o = kafka_cli(&["create-topic", &t]);
    assert!(
        o.status.success(),
        "create-topic: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    t
}

fn kafka_js(topic: &str, want: &str, timeout_ms: u32) -> String {
    format!(
        "pm.test('check', async () => {{
  await pm.messages.publish({{source: 'kafka:{topic}', key: 'k1', value: '{{\"order\": 42}}'}});
  const m = await pm.messages.waitFor({{source: 'kafka:{topic}', from: 'earliest', match: {{bodyContains: '{want}'}}}}, {{timeout: {timeout_ms}}});
  pm.expect(m.json.order).to.equal(42);
  pm.expect(m.key).to.equal('k1');
}});"
    )
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn kafka_real_produce_and_wait_passes() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    run_js(&kafka_js(&topic, "order", 15000), None);
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn kafka_real_wait_for_a_missing_message_fails_correctly() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    run_js(&kafka_js(&topic, "never-sent", 3000), Some(""));
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn kafka_real_cli_produce_then_consume_passes() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    let o = kafka_cli(&["produce", &topic, "-k", "key-1", "-v", "{\"n\": 1}"]);
    assert!(
        o.status.success(),
        "produce: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let o = kafka_cli(&[
        "consume",
        &topic,
        "--from",
        "earliest",
        "-n",
        "1",
        "--duration",
        "15",
    ]);
    assert!(
        o.status.success(),
        "consume: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        text.contains("key-1") && text.contains("\\\"n\\\"") || text.contains("\"n\""),
        "consumed output: {text}"
    );
}

/// The filter must hide a message that does not match.
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn kafka_real_cli_consume_filter_hides_non_matching_messages() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    let o = kafka_cli(&["produce", &topic, "-v", "something-else"]);
    assert!(o.status.success());
    let o = kafka_cli(&[
        "consume",
        &topic,
        "--from",
        "earliest",
        "--duration",
        "3",
        "--contains",
        "never-sent",
    ]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        !text.contains("something-else"),
        "filter must hide non-matching messages: {text}"
    );
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn kafka_real_cli_consume_a_missing_message_fails_correctly() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    let o = kafka_cli(&["produce", &topic, "-v", "something-else"]);
    assert!(o.status.success());
    let o = kafka_cli(&[
        "consume",
        &topic,
        "--from",
        "earliest",
        "-n",
        "1",
        "--duration",
        "3",
        "--contains",
        "never-sent",
    ]);
    assert_eq!(
        o.status.code(),
        Some(1),
        "expected exit 1 when -n messages were not matched; stderr={}",
        String::from_utf8_lossy(&o.stderr)
    );
}

// ------------------------------------------------------------------ databases

struct Sql {
    name: &'static str,
    /// `databases/<name>.toml` body.
    conn: &'static str,
    password_env: (&'static str, &'static str),
    create: &'static str,
}

const PG: Sql = Sql {
    name: "pg",
    conn: "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 15432\ndatabase = \"rigel\"\nuser = \"rigel\"\npassword_var = \"PG_PASSWORD\"\n",
    password_env: ("RIGEL_SECRET_PG_PASSWORD", "rigel"),
    create: "CREATE TABLE {t} (id INT PRIMARY KEY, n VARCHAR(50))",
};
const MSSQL: Sql = Sql {
    name: "ms",
    // `tempdb` exists on every server; the container's certificate is self-signed.
    conn: "kind = \"mssql\"\nhost = \"127.0.0.1\"\nport = 11433\ndatabase = \"tempdb\"\nuser = \"sa\"\npassword_var = \"MSSQL_PASSWORD\"\n[tls]\nverify = \"none\"\n",
    password_env: ("RIGEL_SECRET_MSSQL_PASSWORD", "Rigel_pass1"),
    create: "CREATE TABLE {t} (id INT PRIMARY KEY, n VARCHAR(50))",
};
const MYSQL: Sql = Sql {
    name: "my",
    conn: "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = 13306\ndatabase = \"rigel\"\nuser = \"rigel\"\npassword_var = \"MYSQL_PASSWORD\"\n",
    password_env: ("RIGEL_SECRET_MYSQL_PASSWORD", "rigel"),
    create: "CREATE TABLE {t} (id INT PRIMARY KEY, n VARCHAR(50))",
};

impl Sql {
    /// A collection with the connection and a seeded table; returns it and the table name.
    fn collection(&self) -> (Coll, String) {
        let c = Coll::new();
        c.file(&format!("databases/{}.toml", self.name), self.conn);
        let table = uniq("t");
        let (k, v) = self.password_env;
        let q = |sql: &str, writes: bool| {
            let mut args = vec![
                "db",
                "query",
                c.path().to_str().unwrap(),
                self.name,
                "--sql",
                sql,
            ];
            if writes {
                args.push("--allow-writes");
            }
            let o = rigel_isolated()
                .args(&args)
                .env("RIGEL_TRUST", "1")
                .env(k, v)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{sql}: {}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
        };
        q(&self.create.replace("{t}", &table), true);
        q(
            &format!("INSERT INTO {table} (id, n) VALUES (1, 'alpha'), (2, 'beta')"),
            true,
        );
        (c, table)
    }

    fn run(&self, c: &Coll, js: &str, fails: Option<&str>) -> Option<common::Run> {
        let app = Fixture::start();
        c.req("t", &request("GET", "/echo", "", js));
        let envs = [self.password_env];
        // `run_with` takes env pairs; the run base is passed as an env var.
        let base = format!("base={}", app.url());
        match fails {
            None => {
                let r = c.run_with(&["--env-var", &base], &envs);
                r.assert_green();
                None
            }
            Some(msg) => {
                let x = c.path().join("neg.xml").to_string_lossy().into_owned();
                let h = c.path().join("neg.html").to_string_lossy().into_owned();
                let r = c.run_with(
                    &[
                        "--env-var",
                        &base,
                        "-r",
                        "junit",
                        "-r",
                        "html",
                        "--report-junit",
                        &x,
                        "--report-html",
                        &h,
                    ],
                    &envs,
                );
                assert_eq!(r.code(), 1, "{}", r.text());
                let t = r
                    .results()
                    .iter()
                    .flat_map(|r| r["tests"].as_array().cloned().unwrap_or_default())
                    .find(|t| t["name"] == "check" && t["status"] == "failed")
                    .unwrap_or_else(|| panic!("no failed test `check`: {}", r.text()));
                let err = t["error"].as_str().unwrap_or_default();
                assert!(err.contains(msg), "error {err:?} should contain {msg:?}");
                assert!(r.report["stats"]["tests_failed"].as_u64().unwrap_or(0) >= 1);
                let xml = std::fs::read_to_string(&x).unwrap_or_default();
                assert!(xml.contains("<failure"), "JUnit lacks a <failure>: {xml}");
                assert!(
                    std::fs::read_to_string(&h)
                        .unwrap_or_default()
                        .contains("check")
                );
                Some(r)
            }
        }
    }

    fn query_js(&self, table: &str, expected: &str) -> String {
        let n = self.name;
        format!(
            "pm.test('check', async () => {{ const r = await pm.db.one('{n}', 'SELECT n FROM {table} WHERE id = 2'); pm.expect(r.n).to.equal('{expected}'); const all = await pm.db.query('{n}', 'SELECT * FROM {table} ORDER BY id'); pm.expect(all.length).to.equal(2); }});"
        )
    }

    fn drop_table(&self, c: &Coll, table: &str) {
        let (k, v) = self.password_env;
        let _ = rigel_isolated()
            .args([
                "db",
                "query",
                c.path().to_str().unwrap(),
                self.name,
                "--sql",
                &format!("DROP TABLE {table}"),
                "--allow-writes",
            ])
            .env("RIGEL_TRUST", "1")
            .env(k, v)
            .output();
    }

    fn query_passes(&self) {
        let (c, t) = self.collection();
        self.run(&c, &self.query_js(&t, "beta"), None);
        self.drop_table(&c, &t);
    }

    fn row_mismatch_fails(&self) {
        let (c, t) = self.collection();
        self.run(&c, &self.query_js(&t, "gamma"), Some("expected"));
        self.drop_table(&c, &t);
    }

    fn read_only_guard_passes(&self) {
        let (c, t) = self.collection();
        let n = self.name;
        let js = format!(
            "pm.test('check', async () => {{ let refused = false; try {{ await pm.db.exec('{n}', 'DELETE FROM {t}'); }} catch (e) {{ refused = true; }} pm.expect(refused).to.equal(true); const all = await pm.db.query('{n}', 'SELECT * FROM {t}'); pm.expect(all.length).to.equal(2); }});"
        );
        self.run(&c, &js, None);
        self.drop_table(&c, &t);
    }

    fn read_only_guard_fails(&self) {
        let (c, t) = self.collection();
        let n = self.name;
        let js = format!(
            "pm.test('check', async () => {{ await pm.db.exec('{n}', 'DELETE FROM {t}'); }});"
        );
        let r = self.run(&c, &js, Some("")).expect("failing run");
        let msg = serde_json::to_string(&r.report).unwrap().to_lowercase();
        assert!(
            msg.contains("read-only") || msg.contains("read only") || msg.contains("allow_writes"),
            "{msg}"
        );
        self.drop_table(&c, &t);
    }
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn postgres_real_query_passes() {
    if enabled() {
        PG.query_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn postgres_real_row_mismatch_fails_correctly() {
    if enabled() {
        PG.row_mismatch_fails();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn postgres_real_read_only_guard_passes() {
    if enabled() {
        PG.read_only_guard_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn postgres_real_read_only_guard_fails_correctly() {
    if enabled() {
        PG.read_only_guard_fails();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mysql_real_query_passes() {
    if enabled() {
        MYSQL.query_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mysql_real_row_mismatch_fails_correctly() {
    if enabled() {
        MYSQL.row_mismatch_fails();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mysql_real_read_only_guard_passes() {
    if enabled() {
        MYSQL.read_only_guard_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mysql_real_read_only_guard_fails_correctly() {
    if enabled() {
        MYSQL.read_only_guard_fails();
    }
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mssql_real_query_passes() {
    if enabled() {
        MSSQL.query_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mssql_real_row_mismatch_fails_correctly() {
    if enabled() {
        MSSQL.row_mismatch_fails();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mssql_real_read_only_guard_passes() {
    if enabled() {
        MSSQL.read_only_guard_passes();
    }
}
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mssql_real_read_only_guard_fails_correctly() {
    if enabled() {
        MSSQL.read_only_guard_fails();
    }
}

// ------------------------------------------------------------------ saved protocol items

/// A saved item file body (`kind` plus its section) with a `check` test.
fn item(kind: &str, section: &str, tests: &str) -> String {
    format!("kind = \"{kind}\"\n{section}\n[scripts.tests]\ncode = '''\n{tests}\n'''\n")
}

fn items_collection(db: Option<&Sql>) -> Coll {
    let c = Coll::new();
    profiles(&c);
    if let Some(d) = db {
        c.file(&format!("databases/{}.toml", d.name), d.conn);
    }
    c
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_kafka_items_passes() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    let c = items_collection(None);
    c.req(
        "produce",
        &item(
            "kafka",
            &format!("[kafka]\ntopic = \"{topic}\"\nkey = \"k9\"\nvalue = '{{\"id\": 9}}'\n"),
            "pm.test('check', () => pm.expect(pm.response.json().count).to.equal(1));",
        ),
    );
    c.req(
        "consume",
        &item(
            "kafka",
            &format!(
                "[kafka]\ntopic = \"{topic}\"\n[kafka.consume]\nfrom = \"earliest\"\nlimit = 1\ntimeout_ms = 15000\n"
            ),
            "pm.test('check', () => { const m = pm.response.json().messages[0]; pm.expect(m.json.id).to.equal(9); pm.expect(m.key).to.equal('k9'); });",
        ),
    );
    c.run(&[]).assert_green();
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_kafka_item_consume_nothing_fails_correctly() {
    if !enabled() {
        return;
    }
    let topic = kafka_topic();
    let c = items_collection(None);
    c.req(
        "consume",
        &item(
            "kafka",
            &format!(
                "[kafka]\ntopic = \"{topic}\"\n[kafka.consume]\nfrom = \"earliest\"\nlimit = 1\ntimeout_ms = 2500\n"
            ),
            "pm.test('check', () => pm.expect(pm.response.json().count).to.equal(1));",
        ),
    );
    let (run, xml, _) = c.run_reports("http://unused", &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
    assert_eq!(run.report["stats"]["requests_failed"], 1, "{}", run.text());
    assert!(
        xml.contains("<failure") || xml.contains("<error"),
        "JUnit must record the failure: {xml}"
    );
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_message_items_passes() {
    if !enabled() {
        return;
    }
    // A durable source (a Kafka topic read from the start): the publish item runs before the
    // wait item opens its consumer, which an AMQP queue or a pub/sub channel would drop.
    let topic = kafka_topic();
    let c = items_collection(None);
    c.req(
        "publish",
        &item(
            "message",
            &format!(
                "[message]\nsource = \"kafka:{topic}\"\n[message.publish]\nvalue = \"item-hello\"\n"
            ),
            "pm.test('check', () => pm.expect(pm.response.json().count).to.equal(1));",
        ),
    );
    c.req(
        "wait",
        &item(
            "message",
            &format!(
                "[message]\nsource = \"kafka:{topic}\"\n[message.wait]\nfrom = \"earliest\"\ntimeout_ms = 15000\n[message.wait.filter]\nbody_contains = \"item-hello\"\n"
            ),
            "pm.test('check', () => pm.expect(pm.response.json().messages[0].body).to.equal('item-hello'));",
        ),
    );
    c.run(&[]).assert_green();
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_message_item_wait_timeout_fails_correctly() {
    if !enabled() {
        return;
    }
    let queue = uniq("rigel_items_empty");
    let c = items_collection(None);
    c.req(
        "wait",
        &item(
            "message",
            &format!(
                "[message]\nsource = \"amqp:{queue}\"\n[message.wait]\ntimeout_ms = 1500\n[message.wait.filter]\nbody_contains = \"never-sent\"\n"
            ),
            "pm.test('check', () => pm.expect(pm.response.json().count).to.equal(1));",
        ),
    );
    let (run, xml, _) = c.run_reports("http://unused", &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
    assert_eq!(run.report["stats"]["requests_failed"], 1);
    assert!(xml.contains("<failure") || xml.contains("<error"), "{xml}");
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_db_items_pass() {
    if !enabled() {
        return;
    }
    for d in [&PG, &MYSQL, &MSSQL] {
        let (seeded, table) = d.collection();
        let c = items_collection(Some(d));
        // Reuse the seeded table: same server, a fresh collection directory.
        c.req(
            "read",
            &item(
                "db",
                &format!(
                    "[db]\nconnection = \"{}\"\nsql = \"SELECT n FROM {table} WHERE id = 1\"\n",
                    d.name
                ),
                "pm.test('check', () => { const r = pm.response.json(); pm.expect(r.count).to.equal(1); pm.expect(r.rows[0].n).to.equal('alpha'); });",
            ),
        );
        let (k, v) = d.password_env;
        let r = c.run_with(&[], &[(k, v)]);
        r.assert_green();
        d.drop_table(&seeded, &table);
    }
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn saved_db_item_wrong_row_fails_correctly() {
    if !enabled() {
        return;
    }
    for d in [&PG, &MYSQL, &MSSQL] {
        let (seeded, table) = d.collection();
        let c = items_collection(Some(d));
        c.req(
            "read",
            &item(
                "db",
                &format!(
                    "[db]\nconnection = \"{}\"\nsql = \"SELECT n FROM {table} WHERE id = 1\"\n",
                    d.name
                ),
                "pm.test('check', () => pm.expect(pm.response.json().rows[0].n).to.equal('zeta'));",
            ),
        );
        let (k, v) = d.password_env;
        let x = c.path().join("neg.xml").to_string_lossy().into_owned();
        let r = c.run_with(&["-r", "junit", "--report-junit", &x], &[(k, v)]);
        assert_eq!(r.code(), 1, "{}", r.text());
        assert!(r.failed().iter().any(|n| n == "check"), "{:?}", r.failed());
        assert!(
            std::fs::read_to_string(&x)
                .unwrap_or_default()
                .contains("<failure")
        );
        d.drop_table(&seeded, &table);
    }
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> std::process::Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
