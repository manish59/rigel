//! The full testenv stack through the real `rigel` binary: the demo collection
//! (`testenv/collection`) against every service, SQL parameters and schema browsing on
//! Postgres / MySQL / SQL Server, and the failing variant of each new check (MongoDB, Redis,
//! DynamoDB, S3, Loki, Jaeger) reported as a failure.
//!
//! Opt-in: every test returns unless `RIGEL_TEST_SERVICES=1`. Start the stack and run every
//! live suite with `scripts/test-services.sh test`; ports are those of
//! `testenv/docker-compose.yml` (the collection's `testenv` environment).

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Once;

use common::Coll;
use serde_json::Value;

/// The tests here are `#[ignore]`d, so `cargo test` lists them as ignored. Asked for
/// (`--ignored`) without the stack, they fail rather than pass unrun (RIGEL-AUDIT-021).
fn enabled() -> bool {
    assert!(
        std::env::var("RIGEL_TEST_SERVICES").as_deref() == Ok("1"),
        "set RIGEL_TEST_SERVICES=1 with the testenv stack running (scripts/test-services.sh test)"
    );
    true
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn collection() -> String {
    root()
        .join("testenv/collection")
        .to_string_lossy()
        .into_owned()
}

/// Write the demo fixtures once per test binary (`scripts/test-services.sh seed`).
fn seed() {
    static SEED: Once = Once::new();
    SEED.call_once(|| {
        let o = Command::new("bash")
            .arg(root().join("scripts/test-services.sh"))
            .arg("seed")
            .env("RIGEL_BIN", env!("CARGO_BIN_EXE_rigel"))
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "seed failed:\n{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    });
}

fn rigel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(args)
        .env("RIGEL_TRUST", "1")
        .env("AWS_ACCESS_KEY_ID", "testenv")
        .env("AWS_SECRET_ACCESS_KEY", "testenv")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// `rigel run testenv/collection -e testenv --trust`, JSON report parsed.
fn run_demo(extra: &[&str]) -> (Output, Value) {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("demo.json");
    let report_s = report.to_string_lossy().into_owned();
    let coll = collection();
    let trust = dir.path().join("trust.toml");
    let mut args = vec![
        "run",
        coll.as_str(),
        "-e",
        "testenv",
        "--trust",
        "--no-interactive",
        "-r",
        "json",
        "--report-json",
        report_s.as_str(),
    ];
    args.extend_from_slice(extra);
    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(&args)
        .env("AWS_ACCESS_KEY_ID", "testenv")
        .env("AWS_SECRET_ACCESS_KEY", "testenv")
        .env("RIGEL_TRUST_FILE", &trust)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .output()
        .unwrap();
    let v = std::fs::read_to_string(&report)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    (o, v)
}

/// `(request name, test name, passed, error)` for every test in a report.
fn tests_of(report: &Value) -> Vec<(String, String, bool, String)> {
    let mut out = Vec::new();
    for r in report["results"].as_array().into_iter().flatten() {
        let req = r["name"].as_str().unwrap_or_default().to_owned();
        for t in r["tests"].as_array().into_iter().flatten() {
            out.push((
                req.clone(),
                t["name"].as_str().unwrap_or_default().to_owned(),
                t["status"] == "passed",
                t["error"].as_str().unwrap_or_default().to_owned(),
            ));
        }
    }
    out
}

// ------------------------------------------------------------------ demo collection

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn demo_collection_passes_against_every_service() {
    if !enabled() {
        return;
    }
    seed();
    let (o, report) = run_demo(&["--correlate"]);
    let tests = tests_of(&report);
    let failed: Vec<_> = tests.iter().filter(|t| !t.2).collect();
    assert!(
        o.status.success() && failed.is_empty(),
        "failed: {failed:#?}\n{}",
        text(&o)
    );
    // One item per service; each must have run its tests.
    for svc in [
        "Postgres",
        "MySQL",
        "SQL Server",
        "MongoDB",
        "Redis:",
        "DynamoDB",
        "Redis pub/sub",
        "NATS",
        "MQTT",
        "RabbitMQ",
        "Kafka: produce",
        "Kafka: consume",
        "S3",
        "Loki",
        "Jaeger",
    ] {
        assert!(
            tests.iter().any(|t| t.0.starts_with(svc) && t.2),
            "no passing test for {svc}: {tests:#?}"
        );
    }
    assert_eq!(report["stats"]["requests_failed"], 0, "{report}");
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn demo_trace_check_without_correlate_fails_correctly() {
    if !enabled() {
        return;
    }
    let (o, report) = run_demo(&["--folder", "06-traces"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let tests = tests_of(&report);
    assert!(
        tests
            .iter()
            .any(|t| t.1.contains("sent a traceparent") && !t.2),
        "{tests:#?}"
    );
}

// ------------------------------------------------------------------ SQL: params + schema

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn sql_params_and_schema_browse_on_postgres_mysql_and_mssql() {
    if !enabled() {
        return;
    }
    seed();
    let coll = collection();
    for (conn, ph) in [("pg", "$1"), ("mysql", "?"), ("mssql", "@P1")] {
        let sql = format!(
            "SELECT name FROM demo_products WHERE id = {ph} AND sku = {}",
            {
                match conn {
                    "pg" => "$2",
                    "mysql" => "?",
                    _ => "@P2",
                }
            }
        );
        let o = rigel(&[
            "--json", "db", "query", &coll, conn, "-e", "testenv", "--sql", &sql, "--param", "3",
            "--param", "s:C-3",
        ]);
        assert!(o.status.success(), "{conn}: {}", text(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["data"]["rows"][0]["name"], "Cherry", "{conn}: {v}");

        // A write is refused on the read-only connection, with a clear message.
        let o = rigel(&[
            "db",
            "query",
            &coll,
            conn,
            "-e",
            "testenv",
            "--sql",
            "DELETE FROM demo_products",
        ]);
        assert!(!o.status.success(), "{conn}: write must be refused");
        assert!(
            text(&o).to_lowercase().contains("read-only"),
            "{}",
            text(&o)
        );

        let o = rigel(&["--json", "db", "schema", &coll, conn, "-e", "testenv"]);
        assert!(o.status.success(), "{conn} schema: {}", text(&o));
        let s = String::from_utf8_lossy(&o.stdout).to_lowercase();
        assert!(
            s.contains("demo_products"),
            "{conn} schema lacks the table: {s}"
        );
        assert!(s.contains("price"), "{conn} schema lacks the columns: {s}");
    }
}

// ------------------------------------------------------------------ failing variants

/// A collection with one connection file and one carrier request whose test is `js`.
fn single(dir_file: &str, conn: &str, js: &str) -> Coll {
    let c = Coll::new();
    c.file(dir_file, conn);
    c.req(
        "check",
        &format!(
            "method = \"GET\"\nurl = \"http://127.0.0.1:16686/api/services\"\n[scripts.tests]\ncode = '''\n{js}\n'''\n"
        ),
    );
    c
}

fn assert_fails(c: &Coll, extra: &[&str], envs: &[(&str, &str)], msg: &str) {
    let x = c.path().join("neg.xml").to_string_lossy().into_owned();
    let mut args = vec!["-r", "junit", "--report-junit", x.as_str()];
    args.extend_from_slice(extra);
    let r = c.run_with(&args, envs);
    assert_eq!(r.code(), 1, "a failing check must exit 1:\n{}", r.text());
    let t = r
        .results()
        .iter()
        .flat_map(|r| r["tests"].as_array().cloned().unwrap_or_default())
        .find(|t| t["name"] == "check" && t["status"] == "failed")
        .unwrap_or_else(|| panic!("no failed test `check`: {:?}", r.tests()));
    let err = t["error"].as_str().unwrap_or_default();
    assert!(
        err.to_lowercase().contains(&msg.to_lowercase()),
        "error {err:?} should contain {msg:?}"
    );
    let xml = std::fs::read_to_string(&x).unwrap_or_default();
    assert!(xml.contains("<failure"), "JUnit lacks a <failure>: {xml}");
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mongo_find_mismatch_fails_correctly() {
    if !enabled() {
        return;
    }
    seed();
    let c = single(
        "databases/mongo.toml",
        "kind = \"mongodb\"\nhost = \"127.0.0.1\"\nport = 17017\ndatabase = \"rigel\"\n",
        "pm.test('check', async () => { const rows = await pm.db.find('mongo', 'products', {sku: 'B-2'}); pm.expect(rows[0].name).to.equal('Durian'); });",
    );
    assert_fails(&c, &[], &[], "durian");
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn mongo_write_on_read_only_connection_fails_correctly() {
    if !enabled() {
        return;
    }
    let c = Coll::new();
    c.file(
        "databases/mongo.toml",
        "kind = \"mongodb\"\nhost = \"127.0.0.1\"\nport = 17017\ndatabase = \"rigel\"\n",
    );
    c.req(
        "drop",
        "kind = \"db\"\n[db]\nconnection = \"mongo\"\nsql = 'UPDATE {\"op\": \"delete\", \"target\": \"products\", \"args\": {\"filter\": {}, \"many\": true}}'\n[scripts.tests]\ncode = '''\npm.test('check', () => pm.expect(pm.response.json().count).to.equal(0));\n'''\n",
    );
    let r = c.run(&[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    let report = r.report.to_string().to_lowercase();
    assert!(report.contains("read-only"), "{report}");
    // The seeded documents are still there.
    let o = rigel(&[
        "--json",
        "db",
        "query",
        &collection(),
        "mongo",
        "-e",
        "testenv",
        "--op",
        "count",
        "--target",
        "products",
    ]);
    assert!(o.status.success(), "{}", text(&o));
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn redis_and_dynamo_wrong_values_fail_correctly() {
    if !enabled() {
        return;
    }
    seed();
    let c = single(
        "databases/redis.toml",
        "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = 16379\n",
        "pm.test('check', async () => { const r = await pm.db.get('redis', 'rigel:demo:greeting'); pm.expect(JSON.stringify(r)).to.include('goodbye'); });",
    );
    assert_fails(&c, &[], &[], "goodbye");

    let c = single(
        "databases/dynamo.toml",
        "kind = \"dynamodb\"\n[options]\nregion = \"us-east-1\"\nendpoint = \"http://127.0.0.1:18000\"\n",
        "pm.test('check', async () => { const r = await pm.db.get('dynamo', 'demo_products', {sku: 'B-2'}); pm.expect(r.price).to.equal(99); });",
    );
    assert_fails(
        &c,
        &[],
        &[
            ("AWS_ACCESS_KEY_ID", "testenv"),
            ("AWS_SECRET_ACCESS_KEY", "testenv"),
        ],
        "99",
    );
}

const S3_READ_ONLY: &str = "kind = \"minio\"\nendpoint = \"http://127.0.0.1:19000\"\nregion = \"us-east-1\"\naccess_key = \"rigelminio\"\nsecret_key_var = \"S3_SECRET_KEY\"\n";

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn s3_missing_object_and_read_only_put_fail_correctly() {
    if !enabled() {
        return;
    }
    let envs = [("RIGEL_SECRET_S3_SECRET_KEY", "rigelminio-secret")];
    let c = single(
        "storage/s3.toml",
        S3_READ_ONLY,
        "pm.test('check', async () => { await pm.storage.waitFor('s3', 'rigel-test', 'never/written.json', {timeout: 1500}); });",
    );
    assert_fails(&c, &[], &envs, "");

    let c = single(
        "storage/s3.toml",
        S3_READ_ONLY,
        "pm.test('check', async () => { await pm.storage.put('s3', 'rigel-test', 'x.txt', 'nope'); });",
    );
    assert_fails(&c, &[], &envs, "write");

    // A wrong secret is rejected by the server (the signature is really checked).
    let c = single(
        "storage/s3.toml",
        S3_READ_ONLY,
        "pm.test('check', async () => { await pm.storage.list('s3', 'rigel-test'); });",
    );
    assert_fails(
        &c,
        &[],
        &[("RIGEL_SECRET_S3_SECRET_KEY", "wrong-secret")],
        "",
    );
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn loki_missing_line_and_error_lines_fail_correctly() {
    if !enabled() {
        return;
    }
    let conn = "kind = \"loki\"\nurl = \"http://127.0.0.1:13100\"\n";
    let c = single(
        "observability/loki.toml",
        conn,
        "pm.test('check', async () => { await pm.logs.expectLine('loki', {query: '{app=\"rigel-demo\"}', contains: 'never-logged-' + Date.now(), since: '5m'}, {timeout: 2000}); });",
    );
    assert_fails(&c, &[], &[], "no matching log line");

    // An error line pushed for a separate app makes expectNoErrors fail.
    let app = format!("rigel-neg-{}", std::process::id());
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let js = format!(
        "pm.test('check', async () => {{
  const res = await pm.sendRequest({{method: 'POST', url: 'http://127.0.0.1:13100/loki/api/v1/push', header: {{'Content-Type': 'application/json'}},
    body: {{mode: 'raw', raw: JSON.stringify({{streams: [{{stream: {{app: '{app}'}}, values: [['{ts}', 'level=error msg=\"payment failed\"']]}}]}})}}}});
  pm.expect(res.code).to.equal(204);
  await pm.eventually(async () => {{ const l = await pm.logs.query('loki', {{query: '{{app=\"{app}\"}}', since: '5m'}}); if (!l.length) throw new Error('not yet'); }}, {{timeout: 10000}});
  await pm.logs.expectNoErrors('loki', {{query: '{{app=\"{app}\"}}', since: '5m'}});
}});"
    );
    let c = single("observability/loki.toml", conn, &js);
    assert_fails(&c, &[], &[], "error log line");
}

#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
fn jaeger_span_for_another_service_fails_correctly() {
    if !enabled() {
        return;
    }
    let c = single(
        "observability/jaeger.toml",
        "kind = \"jaeger\"\nurl = \"http://127.0.0.1:16686\"\n",
        "pm.test('check', async () => { await pm.traces.expectSpan('jaeger', {traceId: 'current', service: 'no-such-service'}, {timeout: 2000}); });",
    );
    assert_fails(&c, &["--correlate"], &[], "no matching span");
}
