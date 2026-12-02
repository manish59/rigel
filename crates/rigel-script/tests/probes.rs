//! `pm.dns`, `pm.tcp`, `pm.tls` and `pm.jwt`.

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
struct Probes {
    seen: Mutex<Vec<Value>>,
}

impl ScriptHost for Probes {
    fn probe(&self, arg: Value, _t: Duration) -> Result<Value, String> {
        self.seen.lock().unwrap().push(arg.clone());
        match arg["op"].as_str() {
            Some("dns") => Ok(json!({"status": "ok", "found": true, "min_ttl": 300,
                "records": [{"type": "A", "ttl": 300, "data": "192.0.2.1"}]})),
            Some("tcp") => {
                Ok(json!({"open": arg["port"] == 80, "status": "open", "connect_ms": 1.5}))
            }
            Some("tls") => Ok(json!({"trusted": true, "days_left": 40,
                "chain": [{"subject": "CN=x", "days_left": 40, "sans": ["x.test"]}]})),
            _ => Err("denied by policy".into()),
        }
    }
}

fn run(code: &str, host: Option<Arc<Probes>>) -> ScriptOutput {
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
fn probes_are_chai_friendly_and_pass_options() {
    let host = Arc::new(Probes::default());
    let out = run(
        r#"
        pm.test("dns", async () => {
            const r = await pm.dns.resolve("example.test", "A", { resolver: "127.0.0.1:5353" });
            pm.expect(r.records[0].data).to.equal("192.0.2.1");
            pm.expect(r.min_ttl).to.be.above(60);
        });
        pm.test("tcp", async () => {
            const r = await pm.tcp.check("db.test", 80, { timeout: 500 });
            pm.expect(r.open).to.be.true;
        });
        pm.test("tls", async () => {
            const cert = (await pm.tls.inspect("x.test", 443)).leaf;
            pm.expect(cert.days_left).to.be.above(14);
        });
        "#,
        Some(host.clone()),
    );
    assert_all_pass(&out);
    let seen = host.seen.lock().unwrap();
    assert_eq!(seen[0]["resolver"], "127.0.0.1:5353");
    assert_eq!(seen[1]["timeout_ms"], 500);
    assert_eq!(seen[2]["port"], 443);
}

#[test]
fn denied_probe_rejects() {
    let out = run(
        r#"pm.test("no host", async () => {
            let msg = "";
            try { await pm.tcp.check("a", 1); } catch (e) { msg = e.message; }
            pm.expect(msg).to.include("not available");
        });"#,
        None,
    );
    assert_all_pass(&out);
}

#[test]
fn jwt_decode_and_helpers() {
    let out = run(
        r#"
        const t = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        pm.test("decode", () => {
            const d = pm.jwt.decode(t);
            pm.expect(d.header.alg).to.equal("HS256");
            pm.expect(d.payload.name).to.equal("John Doe");
            pm.expect(pm.jwt.claims("Bearer " + t).sub).to.equal("1234567890");
        });
        pm.test("expiry", () => {
            pm.expect(pm.jwt.isExpired(t)).to.be.false; // no exp claim
            const exp = Math.floor(Date.now() / 1000) + 3600;
            const p = btoa(JSON.stringify({ exp })).replace(/=+$/, "").replace(/\+/g, "-").replace(/\//g, "_");
            const tok = "e30." + p + ".sig";
            pm.expect(pm.jwt.isExpired(tok)).to.be.false;
            pm.expect(pm.jwt.expiresIn(tok)).to.be.within(3590, 3600);
        });
        pm.test("rejects junk", () => pm.expect(() => pm.jwt.decode("a.b")).to.throw("not a JWT"));
        "#,
        None,
    );
    assert_all_pass(&out);
}
