//! `pm.vault`, the script library (`require("./lib/x")`, `import lib.x`) and
//! host calls from Python, against a mock host.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Header, HostRequest, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput,
    ScriptOutput, ScriptRequest, ScriptResponse, TestStatus, VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::PreRequest,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://x/".into(),
            ..Default::default()
        },
        response: None,
        info: ScriptInfo::default(),
    }
}

#[derive(Default)]
struct Host {
    sent: Mutex<Vec<HostRequest>>,
    library_reads: Mutex<Vec<String>>,
    mail_sent: Mutex<Vec<serde_json::Value>>,
}

impl ScriptHost for Host {
    fn send(&self, req: HostRequest, _t: Duration) -> Result<ScriptResponse, String> {
        self.sent.lock().unwrap().push(req.clone());
        Ok(ScriptResponse {
            code: 201,
            status: "Created".into(),
            headers: vec![Header {
                key: "X-Method".into(),
                value: req.method.clone(),
            }],
            body: serde_json::json!({"url": req.url, "body": req.body}).to_string(),
            response_time_ms: 3,
            timings: Default::default(),
            size: 10,
        })
    }
    fn vault(&self, name: &str) -> Result<String, String> {
        if name == "vault://kv/app#token" {
            Ok("s3cr3t-token".into())
        } else {
            Err(format!("unknown secret {name}"))
        }
    }
    fn library(&self, path: &str) -> Result<String, String> {
        self.library_reads.lock().unwrap().push(path.to_owned());
        match path {
            "lib/math.js" => Ok("exports.double = (n) => n * 2; exports.loaded = (globalThis.__n = (globalThis.__n || 0) + 1);".into()),
            "lib/uses.js" => Ok("const m = require('./math'); module.exports = (n) => m.double(n) + 1;".into()),
            "lib/helpers.py" => Ok("def triple(n):\n    return n * 3\n\nCOUNT = 7\n".into()),
            "lib/nested/deep.py" => Ok("def name():\n    return 'deep'\n".into()),
            _ => Err(format!("library module `{path}` not found in scripts/")),
        }
    }
    fn messages(&self, arg: serde_json::Value, _t: Duration) -> Result<serde_json::Value, String> {
        self.mail_sent.lock().unwrap().push(arg);
        Ok(serde_json::json!({"accepted": ["a@b.c"], "messageId": "id1@b.c"}))
    }
    fn capture(&self, arg: serde_json::Value, _t: Duration) -> Result<serde_json::Value, String> {
        assert_eq!(arg["channel"], "mail");
        Ok(serde_json::json!({"subject": "Welcome", "text": "Your code is 482913, thanks"}))
    }
}

fn js(code: &str, host: &Arc<Host>) -> ScriptOutput {
    let h: Arc<dyn ScriptHost> = host.clone();
    QuickJsEngine
        .run_with_host(code, &input(), &Limits::default(), Some(h))
        .unwrap()
}

#[cfg(feature = "python")]
fn py(code: &str, host: &Arc<Host>) -> ScriptOutput {
    let h: Arc<dyn ScriptHost> = host.clone();
    rigel_script::python::PythonEngine
        .run_with_host(code, &input(), &Limits::default(), Some(h))
        .unwrap()
}

fn all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert!(!out.tests.is_empty());
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

#[test]
fn js_vault_get() {
    let host = Arc::new(Host::default());
    let out = js(
        r#"
        pm.test("get", () => pm.expect(pm.vault.get("vault://kv/app#token")).to.equal("s3cr3t-token"));
        pm.test("unknown", () => pm.expect(() => pm.vault.get("vault://nope")).to.throw("unknown secret"));
        "#,
        &host,
    );
    all_pass(&out);
    // Without a host the call is refused.
    let out = QuickJsEngine
        .run("pm.vault.get('x')", &input(), &Limits::default())
        .unwrap();
    assert!(out.error.unwrap().contains("not available"));
}

#[test]
fn js_library_require_is_cached_and_relative() {
    let host = Arc::new(Host::default());
    let out = js(
        r#"
        const m = require("./lib/math");
        const again = require("./lib/math.js");
        const uses = require("./lib/uses");
        pm.test("exports", () => pm.expect(m.double(4)).to.equal(8));
        pm.test("cached", () => { pm.expect(m).to.equal(again); pm.expect(m.loaded).to.equal(1); });
        pm.test("relative inside lib", () => pm.expect(uses(4)).to.equal(9));
        pm.test("escape refused", () => pm.expect(() => require("../secret")).to.throw("outside"));
        pm.test("missing", () => pm.expect(() => require("./lib/none")).to.throw("not found"));
        "#,
        &host,
    );
    all_pass(&out);
    let reads = host.library_reads.lock().unwrap().clone();
    assert_eq!(
        reads.iter().filter(|r| *r == "lib/math.js").count(),
        1,
        "{reads:?}"
    );
}

#[cfg(feature = "python")]
#[test]
fn python_vault_and_library() {
    let host = Arc::new(Host::default());
    let out = py(
        r#"
import lib.helpers
from lib.helpers import triple, COUNT
from lib import helpers as h2
import lib.nested.deep

pm.test("import lib", lambda: pm.expect(lib.helpers.triple(2)).to.equal(6))
pm.test("from import", lambda: pm.expect(triple(3)).to.equal(9) and pm.expect(COUNT).to.equal(7))
pm.test("from lib import", lambda: pm.expect(h2.triple(1)).to.equal(3))
pm.test("nested", lambda: pm.expect(lib.nested.deep.name()).to.equal("deep"))

def vault():
    secret = pm.vault.get("vault://kv/app#token")
    assert secret == "s3cr3t-token"
    print("token is", secret)
    pm.expect(lambda: pm.vault.get("vault://nope")).to.throw("unknown secret")
pm.test("vault", vault)
"#,
        &host,
    );
    all_pass(&out);
    // The secret is masked in console output.
    assert_eq!(out.console[0].message, "token is ***");
    // A library import of a missing module is an error, not a crash.
    let out = py("import lib.nothing\n", &host);
    assert!(out.error.unwrap().contains("not found"));
}

#[cfg(feature = "python")]
#[test]
fn python_host_calls() {
    let host = Arc::new(Host::default());
    let out = py(
        r#"
def sending():
    r = pm.send_request({"method": "post", "url": "http://x/y", "json": {"a": 1}, "headers": {"X-A": "b"}})
    assert r.status == 201
    pm.expect(r.json()["url"]).to.equal("http://x/y")
    pm.expect(r.headers.get("x-method")).to.equal("POST")
    r2 = pm.send_request("http://x/z")
    pm.expect(r2.code).to.equal(201)
pm.test("send_request", sending)

def mail():
    m = pm.mail.wait_for({"to": "a@b.c"}, timeout=1000)
    pm.expect(m["subject"]).to.equal("Welcome")
    pm.expect(m.code()).to.equal("482913")
pm.test("mail", mail)

def sending():
    r = pm.mail.send(to="a@b.c", subject="Hello", text="hi", from_="t@b.c", headers={"X-A": "1"})
    pm.expect(r["messageId"]).to.equal("id1@b.c")
    r = pm.mail.send({"to": ["a@b.c"], "subject": "Dict", "html": "<b>x</b>", "from": "t@b.c"})
    pm.expect(r["accepted"][0]).to.equal("a@b.c")
pm.test("mail send", sending)
"#,
        &host,
    );
    all_pass(&out);
    let mails = host.mail_sent.lock().unwrap();
    assert_eq!(mails[0]["op"], "mail");
    assert_eq!(mails[0]["from"], "t@b.c");
    assert_eq!(mails[0]["subject"], "Hello");
    assert_eq!(mails[1]["html"], "<b>x</b>");
    drop(mails);
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].body.as_deref(), Some("{\"a\":1}"));
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|h| h.key == "Content-Type" && h.value == "application/json")
    );
}
