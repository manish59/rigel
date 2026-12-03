//! Python parity for `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
#![cfg(feature = "python")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::python::PythonEngine;
use rigel_script::{
    Header, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput, ScriptRequest,
    TestStatus, VariableScopes,
};
use serde_json::{Value, json};

#[derive(Default)]
struct Host {
    calls: Mutex<Vec<(String, Value)>>,
    polls: Mutex<u32>,
}

impl ScriptHost for Host {
    fn integration(&self, kind: &str, arg: Value, _t: Duration) -> Result<Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((kind.to_owned(), arg.clone()));
        let op = arg["op"].as_str().unwrap_or("");
        match (kind, op) {
            ("storage", "get") => Ok(
                json!({"key": arg["key"], "size": 11, "contentType": "application/json",
                "metadata": {"order": "7"}, "text": "{\"id\": 7}", "base64": "aGk=", "truncated": false}),
            ),
            ("storage", "exists") => Ok(json!(true)),
            ("storage", _) => Ok(json!({"summary": "ok"})),
            ("logs", "query") => {
                let mut n = self.polls.lock().unwrap();
                *n += 1;
                if *n < 2 {
                    Ok(json!([]))
                } else {
                    Ok(json!([{"line": "order 7 created", "fields": {"order": "7"}}]))
                }
            }
            ("logs", "errors") => Ok(json!([{"line": "ERROR boom", "fields": {}}])),
            ("traces", "find") => Ok(
                json!([{"traceId": "0af7651916cd43dd8448eb211c80319c", "spans": [
                {"service": "api", "operation": "POST /orders", "durationMs": 12.0, "tags": {"http.status_code": "201"}, "error": false}]}]),
            ),
            ("browser", "text") => Ok(json!("Welcome")),
            ("browser", _) => Ok(json!({"summary": "ok"})),
            _ => Err("unexpected".into()),
        }
    }
}

#[test]
fn python_scripts_use_the_same_integrations() {
    let host = Arc::new(Host::default());
    let input = ScriptInput {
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
    };
    let code = r##"
def test_storage():
    o = pm.storage.get("minio", "uploads", "orders/7.json")
    assert o["size"] == 11
    assert o.json()["id"] == 7
    assert list(o.bytes()) == [104, 105]
    assert pm.storage.exists("minio", "uploads", "x") is True
    pm.storage.put("minio", "uploads", "k", {"a": 1})
    pm.storage.put("minio", "uploads", "bin", b"\x01\x02\x03")
    pm.storage.delete("minio", "uploads", "k")

def test_logs():
    l = pm.logs.expect_line("loki", {"query": "{app=\"api\"}", "contains": "created", "matches": "order \\d+"}, timeout=2000, interval=1)
    assert l["line"] == "order 7 created"
    try:
        pm.logs.expect_no_errors("dirty", "{}")
        raise Exception("should have failed")
    except AssertionError as e:
        assert "ERROR boom" in str(e)

def test_traces():
    assert pm.traces.current_id() == "0af7651916cd43dd8448eb211c80319c"
    sp = pm.traces.expect_span("jaeger", {"traceId": "current", "operation": "POST /orders", "attributes": {"http.status_code": 201}})
    assert sp["service"] == "api"

def test_browser():
    pm.browser.open("http://localhost:3000")
    pm.browser.fill("#email", "a@b.c")
    pm.browser.click("button")
    pm.browser.wait_for("/dashboard")
    assert pm.browser.text("#welcome") == "Welcome"
    pm.browser.screenshot(name="x")
    pm.browser.close()

pm.test("storage", test_storage)
pm.test("logs", test_logs)
pm.test("traces", test_traces)
pm.test("browser", test_browser)
"##;
    let out = PythonEngine
        .run_with_host(
            code,
            &input,
            &Limits::default(),
            Some(host.clone() as Arc<dyn ScriptHost>),
        )
        .unwrap();
    assert_eq!(out.error, None);
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
    assert_eq!(out.tests.len(), 4);
    let calls = host.calls.lock().unwrap();
    let bin = calls.iter().find(|c| c.1["key"] == "bin").unwrap();
    assert_eq!(bin.1["body"], "AQID");
    assert_eq!(bin.1["base64"], true);
    let trace = calls.iter().find(|c| c.0 == "traces").unwrap();
    assert_eq!(
        trace.1["spec"]["trace_id"],
        "0af7651916cd43dd8448eb211c80319c"
    );
}
