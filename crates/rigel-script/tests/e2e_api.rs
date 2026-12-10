//! `pm.db` and `pm.messages`: the argument contract and denial behavior.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
    TestStatus, VariableScopes,
};
use serde_json::{Value, json};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest::default(),
        response: None,
        info: ScriptInfo::default(),
    }
}

#[derive(Default)]
struct Host {
    db: Mutex<Vec<Value>>,
    messages: Mutex<Vec<Value>>,
}

impl ScriptHost for Host {
    fn db(&self, arg: Value, _t: Duration) -> Result<Value, String> {
        self.db.lock().unwrap().push(arg.clone());
        match arg["op"].as_str() {
            Some("query") => Ok(json!([{"id": 1}, {"id": 2}])),
            Some("one") => Ok(json!({"id": 1})),
            Some("exec") => Ok(json!(3)),
            Some("nosql") => Ok(json!([{"_id": "a"}])),
            Some("redis") => match arg["cmd"].as_str() {
                Some("get") => Ok(json!("v1")),
                Some("exists") => Ok(json!(1)),
                Some("ttl") => Ok(json!(120)),
                Some("hgetall") => Ok(json!({"user": "42"})),
                Some("xrange") => Ok(json!([["1-0", {"a": "b"}]])),
                _ => Ok(json!("OK")),
            },
            _ => Err("nope".into()),
        }
    }
    fn messages(&self, arg: Value, _t: Duration) -> Result<Value, String> {
        self.messages.lock().unwrap().push(arg.clone());
        match arg["op"].as_str() {
            Some("wait") if arg["timeout_ms"] == 1 => Err("timed out after 1ms".into()),
            Some("wait") => Ok(json!({"key": "k", "json": {"type": "user.verified"}})),
            Some("listen") => Ok(Value::Null),
            Some("expect_none") => Ok(json!({"absent": true})),
            Some("mail") => Ok(json!({"accepted": ["a@x.test"], "messageId": "m1@x.test"})),
            _ => Err("nope".into()),
        }
    }
}

fn run(code: &str, host: Option<Arc<Host>>) -> ScriptOutput {
    QuickJsEngine
        .run_with_host(
            code,
            &input(),
            &Limits::default(),
            host.map(|h| h as Arc<dyn ScriptHost>),
        )
        .unwrap()
}

fn assert_all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert!(!out.tests.is_empty());
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

#[test]
fn db_calls_carry_connection_sql_params_and_timeout() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("db", async () => {
            const rows = await pm.db.query("app", "SELECT id FROM t WHERE id > $1", [0], { timeout: 250 });
            pm.expect(rows.length).to.equal(2);
            pm.expect((await pm.db.one("app", "SELECT 1")).id).to.equal(1);
            pm.expect(await pm.db.exec("app", "DELETE FROM t")).to.equal(3);
            await pm.db.find("mongo", "users", { name: "a" }, { limit: 1 });
            await pm.db.aggregate("mongo", "users", [{ $match: {} }]);
            await pm.db.get("dyn", "Users", { id: "u1" });
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.db.lock().unwrap();
    assert_eq!(seen[0]["conn"], "app");
    assert_eq!(seen[0]["sql"], "SELECT id FROM t WHERE id > $1");
    assert_eq!(seen[0]["params"], json!([0]));
    assert_eq!(seen[0]["timeout_ms"], 250);
    assert_eq!(seen[1]["params"], json!([]));
    assert_eq!(seen[3]["op"], "nosql");
    assert_eq!(seen[3]["nosql_op"], "find");
    assert_eq!(
        seen[3]["args"],
        json!({"filter": {"name": "a"}, "limit": 1})
    );
    assert_eq!(seen[4]["args"], json!({"pipeline": [{"$match": {}}]}));
    assert_eq!(seen[5]["args"], json!({"key": {"id": "u1"}}));
}

#[test]
fn messages_wait_listen_and_timeout() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("messages", async () => {
            await pm.messages.listen("kafka:orders");
            const m = await pm.messages.waitFor(
                { source: "kafka:orders", match: { key: "k" } }, { timeout: 2000 });
            pm.expect(m.json.type).to.equal("user.verified");
            let err = null;
            try { await pm.messages.waitFor({ source: "kafka:orders" }, { timeout: 1 }); }
            catch (e) { err = e.message; }
            pm.expect(err).to.contain("timed out");
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.messages.lock().unwrap();
    assert_eq!(seen[0]["op"], "listen");
    assert_eq!(seen[1]["match"], json!({"key": "k"}));
    assert_eq!(seen[1]["timeout_ms"], 2000);
}

#[test]
fn mail_send_passes_the_message_to_the_host() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("send", async () => {
            const r = await pm.mail.send({ to: "a@x.test, b@x.test", subject: "Hi", text: "body",
                                           headers: { "X-Run": "1" }, connection: "smtp" });
            pm.expect(r.accepted[0]).to.equal("a@x.test");
            pm.expect(r.messageId).to.equal("m1@x.test");
            let err = null;
            try { await pm.mail.send({ subject: "no recipient" }); } catch (e) { err = e.message; }
            pm.expect(err).to.contain("needs `to`");
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.messages.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "the call without a recipient never reaches the host"
    );
    assert_eq!(seen[0]["op"], "mail");
    assert_eq!(seen[0]["to"], "a@x.test, b@x.test");
    assert_eq!(seen[0]["headers"], json!({"X-Run": "1"}));
    assert_eq!(seen[0]["connection"], "smtp");
}

#[test]
fn redis_helpers_send_commands_and_expect_key_asserts() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("redis", async () => {
            pm.expect(await pm.redis.get("cache", "k")).to.equal("v1");
            await pm.redis.set("cache", "k", "v", { ex: 30 });
            await pm.redis.del("cache", "a", "b");
            pm.expect(await pm.redis.exists("cache", "k")).to.equal(true);
            pm.expect(await pm.redis.ttl("cache", "k")).to.equal(120);
            pm.expect((await pm.redis.hgetall("cache", "h")).user).to.equal("42");
            const e = await pm.redis.xrange("cache", "s");
            pm.expect(e[0].id).to.equal("1-0");
            pm.expect(e[0].fields.a).to.equal("b");
            await pm.redis.expectKey("cache", "h", { field: "user", fieldEquals: 42, ttlBetween: [60, 200] });
            let err = null;
            try { await pm.redis.expectKey("cache", "h", { ttlBetween: [1, 10] }); } catch (x) { err = x.message; }
            pm.expect(err).to.contain("ttl 120");
            err = null;
            try { await pm.redis.expectKey("cache", "k", { exists: false }); } catch (x) { err = x.message; }
            pm.expect(err).to.contain("expected to be absent");
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.db.lock().unwrap();
    assert_eq!(seen[0]["op"], "redis");
    assert_eq!(seen[0]["conn"], "cache");
    assert_eq!(seen[0]["cmd"], "get");
    assert_eq!(seen[1]["args"], json!(["k", "v", "EX", 30]));
    assert_eq!(seen[2]["args"], json!(["a", "b"]));
    assert_eq!(seen[5]["shape"], "one");
    let x = seen.iter().find(|a| a["cmd"] == "xrange").unwrap();
    assert_eq!(x["args"], json!(["s", "-", "+"]));
    assert_eq!(x["shape"], "many");
}

#[test]
fn expect_none_and_new_match_fields_reach_the_host() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("none", async () => {
            const r = await pm.messages.expectNone(
                { source: "kafka:orders", match: { bodyRegex: /fail(ed)?/i, header: { name: "type", contains: "x" } } },
                { within: 750 });
            pm.expect(r.absent).to.equal(true);
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.messages.lock().unwrap();
    assert_eq!(seen[0]["op"], "expect_none");
    assert_eq!(seen[0]["timeout_ms"], 750);
    assert_eq!(seen[0]["match"]["bodyRegex"], "(?i)fail(ed)?");
    assert_eq!(seen[0]["match"]["header"]["contains"], "x");
}

#[test]
fn unsupported_regexp_flags_are_refused() {
    let host = Arc::new(Host::default());
    let out = run(
        r#"
        pm.test("flags", async () => {
            let err = null;
            const odd = /a/; Object.defineProperty(odd, "flags", { value: "x" });
            await pm.messages.expectNone({ source: "kafka:o", match: { keyRegex: /b/gi } });
            try { await pm.messages.expectNone({ source: "kafka:o", match: { keyRegex: odd } }); }
            catch (e) { err = e.message; }
            pm.expect(err).to.contain("flag `x`");
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    // `g` is ignored, `i` kept; the unsupported one never reached the host.
    let seen = host.messages.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["match"]["keyRegex"], "(?i)b");
}

#[test]
fn db_and_messages_are_denied_without_a_host_or_by_default() {
    for code in [
        r#"pm.test("a", async () => { await pm.db.query("app", "SELECT 1"); });"#,
        r#"pm.test("a", async () => { await pm.messages.waitFor({ source: "kafka:t" }); });"#,
    ] {
        // No host at all.
        let out = run(code, None);
        assert_eq!(out.tests[0].status, TestStatus::Failed);
        assert!(
            out.tests[0]
                .error
                .as_deref()
                .unwrap()
                .contains("not available"),
            "{:?}",
            out.tests[0]
        );
        // A host that implements neither: the trait defaults deny.
        struct Bare;
        impl ScriptHost for Bare {}
        let out = QuickJsEngine
            .run_with_host(code, &input(), &Limits::default(), Some(Arc::new(Bare)))
            .unwrap();
        assert_eq!(out.tests[0].status, TestStatus::Failed);
        assert!(
            out.tests[0]
                .error
                .as_deref()
                .unwrap()
                .contains("not available")
        );
    }
}

/// A host whose message wait blocks past the script's own time limit.
#[derive(Default)]
struct SlowHost {
    given: Mutex<Vec<Duration>>,
}

impl ScriptHost for SlowHost {
    fn messages(&self, arg: Value, t: Duration) -> Result<Value, String> {
        self.given.lock().unwrap().push(t);
        if arg["op"] == "wait" {
            std::thread::sleep(Duration::from_millis(400));
        }
        Ok(json!({"key": "k"}))
    }
}

/// `waitFor(…, {timeout})` longer than the script limit gets its full time,
/// and the blocked time does not use up the script's budget.
#[test]
fn explicit_wait_timeout_is_honored_past_the_script_limit() {
    let host = Arc::new(SlowHost::default());
    let limits = Limits {
        timeout: Duration::from_millis(250),
        ..Limits::default()
    };
    let out = QuickJsEngine
        .run_with_host(
            r#"
            pm.messages.listen("orders");
            pm.messages.waitFor({ source: "orders" }, { timeout: 15000 }).then((m) => {
                pm.test("after wait", () => pm.expect(m.key).to.equal("k"));
            });
            "#,
            &input(),
            &limits,
            Some(host.clone() as Arc<dyn ScriptHost>),
        )
        .unwrap();
    assert_eq!(out.error, None);
    assert_eq!(out.tests.len(), 1, "{:?}", out.tests);
    assert_eq!(out.tests[0].status, TestStatus::Passed);
    let given = host.given.lock().unwrap();
    // `listen` has no timeout: it gets the remaining script time.
    assert!(given[0] <= Duration::from_millis(250), "{given:?}");
    assert_eq!(given[1], Duration::from_millis(15000), "{given:?}");
}
