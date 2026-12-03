//! `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`: the argument contract, the helpers
//! (`expectLine`, `expectSpan`, `waitFor`) and the failure messages.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Header, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput, ScriptOutput,
    ScriptRequest, TestStatus, VariableScopes,
};
use serde_json::{Value, json};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            headers: vec![Header {
                key: "traceparent".into(),
                value: "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".into(),
            }],
            ..Default::default()
        },
        response: None,
        info: ScriptInfo::default(),
    }
}

#[derive(Default)]
struct Host {
    calls: Mutex<Vec<(String, Value)>>,
    log_polls: Mutex<u32>,
}

impl ScriptHost for Host {
    fn integration(&self, kind: &str, arg: Value, _t: Duration) -> Result<Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((kind.to_owned(), arg.clone()));
        let op = arg["op"].as_str().unwrap_or("");
        match (kind, op) {
            ("storage", "get") if arg["key"] == "missing" => {
                Err("pm.storage.get: s3://b/missing not found (404)".into())
            }
            ("storage", "get") => Ok(
                json!({"key": arg["key"], "size": 11, "contentType": "application/json",
                "etag": "abc", "metadata": {"order": "7"}, "text": "{\"id\":7,\"ok\":true}", "base64": "aGk=", "truncated": false}),
            ),
            ("storage", "head") => {
                Ok(json!({"size": 11, "contentType": "text/plain", "metadata": {}}))
            }
            ("storage", "exists") => Ok(json!(arg["key"] != "missing")),
            ("storage", "list") => {
                Ok(json!([{"key": "a/1", "size": 1}, {"key": "a/2", "size": 2}]))
            }
            ("storage", "put") | ("storage", "delete") => Ok(json!({"summary": "ok"})),
            ("logs", "query") => {
                let mut n = self.log_polls.lock().unwrap();
                *n += 1;
                // The line shows up on the third poll (eventual consistency).
                if *n < 3 {
                    Ok(json!([]))
                } else {
                    Ok(
                        json!([{"ts": 1, "line": "order 7 created", "fields": {"level": "info", "order": "7"}}]),
                    )
                }
            }
            ("logs", "errors") => Ok(json!(if arg["conn"] == "dirty" {
                vec![json!({"line": "ERROR db down", "fields": {}})]
            } else {
                vec![]
            })),
            ("traces", "find") => Ok(
                json!([{"traceId": "0af7651916cd43dd8448eb211c80319c", "spans": [
                {"spanId": "1", "service": "api", "operation": "POST /orders", "durationMs": 12.0,
                 "tags": {"http.status_code": "201"}, "error": false},
                {"spanId": "2", "service": "db", "operation": "INSERT", "durationMs": 3.0, "tags": {}, "error": false}]}]),
            ),
            ("browser", "text") => Ok(json!("Welcome")),
            ("browser", _) => Ok(json!({"summary": "ok"})),
            _ => Err(format!("unexpected {kind}.{op}")),
        }
    }
}

fn run(code: &str) -> (ScriptOutput, Arc<Host>) {
    let host = Arc::new(Host::default());
    let out = QuickJsEngine
        .run_with_host(
            code,
            &input(),
            &Limits::default(),
            Some(host.clone() as Arc<dyn ScriptHost>),
        )
        .unwrap();
    (out, host)
}

fn assert_all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert!(!out.tests.is_empty());
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

#[test]
fn storage_reads_content_metadata_and_lists() {
    let (out, host) = run(r#"
        pm.test("storage", async () => {
            const o = await pm.storage.get("minio", "uploads", "orders/7.json");
            pm.expect(o.size).to.equal(11);
            pm.expect(o.contentType).to.equal("application/json");
            pm.expect(o.metadata.order).to.equal("7");
            pm.expect(o.json().id).to.equal(7);
            pm.expect(o.text).to.include("ok");
            pm.expect(Array.from(o.bytes())).to.eql([104, 105]);
            pm.expect((await pm.storage.head("minio", "uploads", "a")).contentType).to.equal("text/plain");
            pm.expect(await pm.storage.exists("minio", "uploads", "a")).to.equal(true);
            pm.expect(await pm.storage.exists("minio", "uploads", "missing")).to.equal(false);
            pm.expect((await pm.storage.list("minio", "uploads", { prefix: "a/", maxKeys: 5 })).length).to.equal(2);
            await pm.storage.put("minio", "uploads", "k", { a: 1 }, { contentType: "application/json", metadata: { v: "1" } });
            await pm.storage.put("minio", "uploads", "bin", new Uint8Array([1, 2, 3]));
            await pm.storage.delete("minio", "uploads", "k");
        });
        pm.test("missing objects reject", async () => {
            let msg = "";
            try { await pm.storage.get("minio", "uploads", "missing"); } catch (e) { msg = e.message; }
            pm.expect(msg).to.include("not found");
        });
        "#);
    assert_all_pass(&out);
    let calls = host.calls.lock().unwrap();
    let list = calls.iter().find(|c| c.1["op"] == "list").unwrap();
    assert_eq!(list.1["prefix"], "a/");
    assert_eq!(list.1["max_keys"], 5);
    let put = calls
        .iter()
        .find(|c| c.1["op"] == "put" && c.1["key"] == "k")
        .unwrap();
    assert_eq!(put.1["body"], "{\"a\":1}");
    assert_eq!(put.1["metadata"]["v"], "1");
    let bin = calls.iter().find(|c| c.1["key"] == "bin").unwrap();
    assert_eq!(bin.1["base64"], true);
    assert_eq!(bin.1["body"], "AQID");
}

#[test]
fn storage_wait_for_polls_through_pm_eventually() {
    let (out, _) = run(r#"
        pm.test("wait", async () => {
            const o = await pm.storage.waitFor("minio", "uploads", "orders/7.json", { until: (x) => x.size > 5, interval: 1 });
            pm.expect(o.key).to.equal("orders/7.json");
        });
        "#);
    assert_all_pass(&out);
}

#[test]
fn logs_expect_line_retries_until_the_line_arrives() {
    let (out, host) = run(r#"
        pm.test("expectLine", async () => {
            const l = await pm.logs.expectLine("loki", { query: '{app="api"}', contains: "created", fields: { order: "7" }, since: "5m" }, { timeout: 2000, interval: 1 });
            pm.expect(l.line).to.equal("order 7 created");
            await pm.logs.expectNoErrors("clean", { query: '{app="api"}' });
        });
        pm.test("expectNoErrors fails with the first error line", async () => {
            let msg = "";
            try { await pm.logs.expectNoErrors("dirty", { query: "{}" }); } catch (e) { msg = e.message; }
            pm.expect(msg).to.include("1 error log line");
            pm.expect(msg).to.include("ERROR db down");
        });
        "#);
    assert_all_pass(&out);
    assert_eq!(*host.log_polls.lock().unwrap(), 3);
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[0].1["spec"]["since"], "5m");
    assert_eq!(calls[0].1["spec"]["query"], "{app=\"api\"}");
}

#[test]
fn logs_expect_line_gives_up_with_a_useful_message() {
    let (out, _) = run(r#"
        pm.test("never", async () => {
            let msg = "";
            try { await pm.logs.expectLine("loki", { query: "{}", matches: "^never$" }, { timeout: 30, interval: 1 }); } catch (e) { msg = e.message; }
            pm.expect(msg).to.include("gave up");
            pm.expect(msg).to.include("no matching log line");
        });
        "#);
    assert_all_pass(&out);
}

#[test]
fn traces_find_and_expect_span_with_attributes_and_the_current_trace_id() {
    let (out, host) = run(r#"
        pm.test("traces", async () => {
            pm.expect(pm.traces.currentId()).to.equal("0af7651916cd43dd8448eb211c80319c");
            const found = await pm.traces.find("jaeger", { service: "api", traceId: "current" });
            pm.expect(found[0].spans.length).to.equal(2);
            const sp = await pm.traces.expectSpan("jaeger", { traceId: "current", operation: "POST /orders", attributes: { "http.status_code": 201 } });
            pm.expect(sp.service).to.equal("api");
            pm.expect(sp.traceId).to.equal("0af7651916cd43dd8448eb211c80319c");
            let msg = "";
            try { await pm.traces.expectSpan("jaeger", { service: "api", error: true }, { timeout: 20, interval: 1 }); } catch (e) { msg = e.message; }
            pm.expect(msg).to.include("no matching span");
        });
        "#);
    assert_all_pass(&out);
    let calls = host.calls.lock().unwrap();
    assert_eq!(
        calls[0].1["spec"]["trace_id"],
        "0af7651916cd43dd8448eb211c80319c"
    );
}

#[test]
fn browser_calls_carry_their_arguments() {
    let (out, host) = run(r##"
        pm.test("browser", async () => {
            await pm.browser.open("http://localhost:3000/login");
            await pm.browser.fill("#email", "a@b.c");
            await pm.browser.click("button[type=submit]");
            await pm.browser.waitFor("/dashboard");
            await pm.browser.waitFor("#welcome", { timeout: 500 });
            pm.expect(await pm.browser.text("#welcome")).to.equal("Welcome");
            await pm.browser.screenshot({ name: "after" });
            await pm.browser.cookies();
            await pm.browser.localStorage("token");
            await pm.browser.evaluate(() => document.title);
            await pm.browser.close();
        });
        "##);
    assert_all_pass(&out);
    let calls = host.calls.lock().unwrap();
    let ops: Vec<_> = calls
        .iter()
        .map(|c| c.1["op"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        ops,
        [
            "open",
            "fill",
            "click",
            "waitFor",
            "waitFor",
            "text",
            "screenshot",
            "cookies",
            "localStorage",
            "evaluate",
            "close"
        ]
    );
    assert_eq!(calls[3].1["url"], "/dashboard");
    assert_eq!(calls[4].1["selector"], "#welcome");
    assert_eq!(calls[4].1["timeout_ms"], 500);
    assert!(
        calls[9].1["js"]
            .as_str()
            .unwrap()
            .contains("document.title")
    );
}

#[test]
fn without_a_host_the_integrations_say_they_are_not_available() {
    let out = QuickJsEngine
        .run_with_host(
            r#"pm.test("x", async () => { try { await pm.storage.get("a","b","c"); } catch (e) { pm.expect(e.message).to.include("not available"); } });"#,
            &input(),
            &Limits::default(),
            None,
        )
        .unwrap();
    assert_all_pass(&out);
}
