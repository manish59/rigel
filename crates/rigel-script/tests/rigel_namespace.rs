//! `rigel` is Rigel's own name for the scripting API and the same object as the
//! Postman-compatible `pm`, in JavaScript and Python, in request scripts and in
//! code-first (`rigel test`) files. `pm.rigel.*` (the code-first client) still works.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Header, HostRequest, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput,
    ScriptOutput, ScriptRequest, ScriptResponse, TestStatus, VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://api.test/users/7".into(),
            headers: vec![],
            body: None,
        },
        response: Some(ScriptResponse {
            code: 200,
            status: "OK".into(),
            headers: vec![Header {
                key: "Content-Type".into(),
                value: "application/json".into(),
            }],
            body: r#"{"id": 7, "name": "Ada"}"#.into(),
            response_time_ms: 5,
            timings: Default::default(),
            size: 24,
        }),
        info: ScriptInfo::default(),
    }
}

/// Answers `sendRequest` and the code-first `rigel` op (`send`, `request`,
/// `set_var`, `get_var`), recording what was called.
#[derive(Default)]
struct Host {
    sent: Mutex<Vec<HostRequest>>,
    rigel: Mutex<Vec<serde_json::Value>>,
    vars: Mutex<std::collections::HashMap<String, String>>,
}

impl ScriptHost for Host {
    fn send(&self, req: HostRequest, _t: Duration) -> Result<ScriptResponse, String> {
        self.sent.lock().unwrap().push(req.clone());
        Ok(ScriptResponse {
            code: 201,
            status: "Created".into(),
            headers: vec![],
            body: serde_json::json!({"url": req.url}).to_string(),
            response_time_ms: 1,
            timings: Default::default(),
            size: 2,
        })
    }

    fn rigel(&self, arg: serde_json::Value, _t: Duration) -> Result<serde_json::Value, String> {
        self.rigel.lock().unwrap().push(arg.clone());
        let op = arg["op"].as_str().unwrap_or_default();
        match op {
            "send" | "request" => {
                let what = arg["path"]
                    .as_str()
                    .or(arg["url"].as_str())
                    .unwrap_or_default();
                Ok(serde_json::json!({
                    "status": 200,
                    "status_text": "OK",
                    "headers": [{"key": "X-Op", "value": op}],
                    "body": serde_json::json!({"op": op, "what": what}).to_string(),
                    "time_ms": 1,
                    "size": 2,
                    "final_url": what,
                }))
            }
            "set_var" => {
                self.vars.lock().unwrap().insert(
                    arg["key"].as_str().unwrap_or_default().into(),
                    arg["value"].as_str().unwrap_or_default().into(),
                );
                Ok(serde_json::Value::Null)
            }
            "get_var" => Ok(self
                .vars
                .lock()
                .unwrap()
                .get(arg["key"].as_str().unwrap_or_default())
                .map(|v| serde_json::Value::String(v.clone()))
                .unwrap_or(serde_json::Value::Null)),
            other => Err(format!("unknown op {other}")),
        }
    }
}

fn js(code: &str, host: Option<Arc<Host>>) -> ScriptOutput {
    QuickJsEngine
        .run_with_host(
            code,
            &input(),
            &Limits::default(),
            host.map(|h| h as Arc<dyn ScriptHost>),
        )
        .unwrap()
}

fn all_pass(out: &ScriptOutput, expected: usize) {
    assert_eq!(out.error, None, "{:?}", out.tests);
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
    assert_eq!(out.tests.len(), expected, "{:?}", out.tests);
}

#[test]
fn js_rigel_is_pm() {
    let out = js(
        r#"
        pm.test("same object", () => pm.expect(rigel === pm).to.equal(true));
        rigel.test("same via rigel", () => rigel.expect(globalThis.rigel).to.equal(globalThis.pm));
        "#,
        None,
    );
    all_pass(&out, 2);
}

#[test]
fn js_script_using_only_rigel() {
    let host = Arc::new(Host::default());
    let out = js(
        r#"
        rigel.test("status", () => rigel.response.to.have.status(200));
        rigel.test("body", () => rigel.expect(rigel.response.json().name).to.eql("Ada"));
        rigel.test("request", () => rigel.expect(rigel.request.method).to.eql("GET"));
        rigel.environment.set("user_id", rigel.response.json().id);
        rigel.sendRequest("http://x.test/a", (err, res) => {
            rigel.test("sendRequest", () => rigel.expect(res.code).to.equal(201));
        });
        "#,
        Some(host.clone()),
    );
    all_pass(&out, 4);
    assert_eq!(out.variables.environment["user_id"], "7");
    assert_eq!(host.sent.lock().unwrap()[0].url, "http://x.test/a");
}

#[test]
fn js_script_mixing_rigel_and_pm() {
    let out = js(
        r#"
        rigel.environment.set("a", "1");
        pm.test("pm reads what rigel wrote", () => pm.expect(pm.environment.get("a")).to.eql("1"));
        pm.variables.set("b", "2");
        rigel.test("rigel reads what pm wrote", () => rigel.expect(rigel.variables.get("b")).to.eql("2"));
        pm.test("pm.expect inside", () => rigel.expect(pm.response.code).to.equal(200));
        "#,
        None,
    );
    all_pass(&out, 3);
}

#[test]
fn js_rigel_extensions_and_pm_rigel() {
    let host = Arc::new(Host::default());
    let out = js(
        r#"
        const a = rigel.send("users/get", { vars: { id: 1 } });
        rigel.test("rigel.send", () => rigel.expect(a.json.what).to.eql("users/get"));
        const b = pm.rigel.send("users/list");
        pm.test("pm.rigel.send", () => pm.expect(b.status).to.equal(200));
        const c = rigel.rigel.request({ url: "http://x.test/raw" });
        rigel.test("rigel.rigel.request", () => rigel.expect(c.json.op).to.eql("request"));
        rigel.setVar("k", "v");
        pm.test("getVar", () => pm.expect(pm.rigel.getVar("k")).to.eql("v"));
        "#,
        Some(host.clone()),
    );
    all_pass(&out, 4);
    let calls = host.rigel.lock().unwrap();
    assert_eq!(calls[0]["op"], "send");
    assert_eq!(calls[0]["path"], "users/get");
    assert_eq!(calls[2]["op"], "request");
}

#[test]
fn js_code_first_file_uses_rigel() {
    let host = Arc::new(Host::default());
    let code = rigel_script::codefirst::wrap(
        r#"
        import { test, expect } from "rigel";
        test("same object", () => { expect(rigel).toBe(pm); });
        test("send", async () => {
          const r = await rigel.send("users/get", { vars: { id: 1 } });
          expect(r.status).toBe(200);
          expect(r.json.what).toBe("users/get");
        });
        test("ad-hoc request", async () => {
          const r = await rigel.request({ method: "POST", url: "http://x.test/echo", json: { a: 1 } });
          expect(r.json.op).toBe("request");
          const s = await rigel.request("http://x.test/ping");
          expect(s.json.what).toBe("http://x.test/ping");
        });
        test("vars", () => { rigel.setVar("x", "1"); expect(rigel.getVar("x")).toBe("1"); });
        test("pm.rigel", async () => { expect((await pm.rigel.send("a/b")).ok).toBe(true); });
        test("rigel.test still records", () => { rigel.expect(rigel.request.method).to.be.a("string"); });
        "#,
        "users.test.js",
        None,
    );
    let out = js(&code, Some(host.clone()));
    all_pass(&out, 6);
    let calls = host.rigel.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|c| c["op"] == "request" && c["method"] == "POST" && c["json"] == "{\"a\":1}"),
        "{calls:?}"
    );
}

#[cfg(feature = "python")]
mod python {
    use super::*;
    use rigel_script::python::PythonEngine;

    fn py(code: &str, host: Option<Arc<Host>>) -> ScriptOutput {
        PythonEngine
            .run_with_host(
                code,
                &input(),
                &Limits::default(),
                host.map(|h| h as Arc<dyn ScriptHost>),
            )
            .unwrap()
    }

    #[test]
    fn rigel_is_pm() {
        let out = py(
            r#"
pm.test("same object", lambda: pm.expect(rigel is pm).to.equal(True))
rigel.test("rigel too", lambda: rigel.expect(rigel).to.equal(pm))
"#,
            None,
        );
        all_pass(&out, 2);
    }

    #[test]
    fn script_using_only_rigel() {
        let host = Arc::new(Host::default());
        let out = py(
            r#"
rigel.test("status", lambda: rigel.response.to.have.status(200))
rigel.test("body", lambda: rigel.expect(rigel.response.json()["name"]).to.eql("Ada"))
rigel.test("request", lambda: rigel.expect(rigel.request.method).to.eql("GET"))
rigel.environment.set("user_id", rigel.response.json()["id"])
res = rigel.send_request("http://x.test/a")
rigel.test("sendRequest", lambda: rigel.expect(res.code).to.equal(201))
"#,
            Some(host.clone()),
        );
        all_pass(&out, 4);
        assert_eq!(out.variables.environment["user_id"], "7");
        assert_eq!(host.sent.lock().unwrap()[0].url, "http://x.test/a");
    }

    #[test]
    fn script_mixing_rigel_and_pm() {
        let out = py(
            r#"
rigel.environment.set("a", "1")
pm.test("pm reads what rigel wrote", lambda: pm.expect(pm.environment.get("a")).to.eql("1"))
pm.variables.set("b", "2")
rigel.test("rigel reads what pm wrote", lambda: rigel.expect(rigel.variables.get("b")).to.eql("2"))
"#,
            None,
        );
        all_pass(&out, 2);
    }

    #[test]
    fn rigel_extensions_and_pm_rigel() {
        let host = Arc::new(Host::default());
        let out = py(
            r#"
a = rigel.send("users/get", vars={"id": 1})
rigel.test("rigel.send", lambda: rigel.expect(a.json()["what"]).to.eql("users/get"))
b = pm.rigel.send("users/list")
pm.test("pm.rigel.send", lambda: pm.expect(b.status).to.equal(200))
c = rigel.rigel.request({"url": "http://x.test/raw"})
rigel.test("rigel.rigel.request", lambda: rigel.expect(c.json()["op"]).to.eql("request"))
rigel.setVar("k", "v")
pm.test("get_var", lambda: pm.expect(pm.rigel.get_var("k")).to.eql("v"))
"#,
            Some(host.clone()),
        );
        all_pass(&out, 4);
        assert_eq!(host.rigel.lock().unwrap()[0]["path"], "users/get");
    }

    #[test]
    fn code_first_file_uses_rigel() {
        let host = Arc::new(Host::default());
        let code = rigel_script::codefirst::wrap_python(
            r#"
import rigel as r
from rigel import send, request

def test_same_object(rigel):
    expect(rigel is pm).to.equal(True)

def test_send():
    res = rigel.send("users/get", vars={"id": 1})
    expect(res.status).to.equal(200)
    expect(send("x/y").json()["what"]).to.equal("x/y")

def test_request():
    res = rigel.request(url="http://x.test/ping")
    expect(res.json()["op"]).to.equal("request")
    expect(request("http://x.test/a").json()["what"]).to.equal("http://x.test/a")

def test_module():
    expect(r.environment is pm.environment).to.equal(True)
    expect(r.send("a/b").ok).to.equal(True)
"#,
            "users_test.py",
            None,
        );
        let mut out = py(&code, Some(host.clone()));
        // Discovery also picks up the global `test` helper itself (a failing "test"
        // entry); that happens without `rigel` too and is not what this checks.
        out.tests.retain(|t| t.name != "test");
        all_pass(&out, 4);
    }
}
