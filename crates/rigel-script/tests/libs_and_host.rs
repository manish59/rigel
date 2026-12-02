//! `require()` libraries, `pm.sendRequest`, cookies, visualizer and URL helpers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    CookieEntry, Header, HostRequest, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo,
    ScriptInput, ScriptOutput, ScriptRequest, ScriptResponse, TestStatus, VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://api.test:8080/users?a=1".into(),
            headers: vec![],
            body: None,
        },
        response: Some(ScriptResponse {
            code: 200,
            status: "OK".into(),
            headers: vec![],
            body: r#"{"id": 7, "name": "Ada"}"#.into(),
            response_time_ms: 5,
            timings: Default::default(),
            size: 24,
        }),
        info: ScriptInfo::default(),
    }
}

#[derive(Default)]
struct MockHost {
    sent: Mutex<Vec<HostRequest>>,
    cookies: Mutex<Vec<CookieEntry>>,
}

impl ScriptHost for MockHost {
    fn send(&self, req: HostRequest, _t: Duration) -> Result<ScriptResponse, String> {
        self.sent.lock().unwrap().push(req.clone());
        if req.url.contains("fail") {
            return Err("connection refused".into());
        }
        Ok(ScriptResponse {
            code: 201,
            status: "Created".into(),
            headers: vec![Header {
                key: "X-Echo".into(),
                value: req.method.clone(),
            }],
            body: serde_json::json!({"url": req.url, "body": req.body}).to_string(),
            response_time_ms: 3,
            timings: Default::default(),
            size: 10,
        })
    }
    fn cookies(&self, _url: &str) -> Result<Vec<CookieEntry>, String> {
        Ok(self.cookies.lock().unwrap().clone())
    }
    fn set_cookie(&self, _url: &str, c: &str) -> Result<(), String> {
        let (nv, _) = c.split_once(';').unwrap_or((c, ""));
        let (n, v) = nv.split_once('=').unwrap();
        self.cookies.lock().unwrap().push(CookieEntry {
            name: n.into(),
            value: v.into(),
        });
        Ok(())
    }
    fn remove_cookie(&self, _url: &str, name: &str) -> Result<(), String> {
        self.cookies.lock().unwrap().retain(|c| c.name != name);
        Ok(())
    }
}

fn run_host(code: &str, host: Option<Arc<MockHost>>, limits: &Limits) -> ScriptOutput {
    let host = host.map(|h| h as Arc<dyn ScriptHost>);
    QuickJsEngine
        .run_with_host(code, &input(), limits, host)
        .unwrap()
}

fn run(code: &str) -> ScriptOutput {
    run_host(code, None, &Limits::default())
}

fn assert_all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert!(!out.tests.is_empty());
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

#[test]
fn lodash_moment_uuid_smoke() {
    let out = run(r#"
        const _ = require('lodash'), moment = require('moment'), uuid = require('uuid');
        pm.test("lodash", () => pm.expect(_.chunk([1,2,3,4], 2)).to.eql([[1,2],[3,4]]));
        pm.test("moment", () => pm.expect(moment.utc("2020-01-02T03:04:05Z").add(1, "day").format("YYYY-MM-DD")).to.equal("2020-01-03"));
        pm.test("uuid", () => {
            const id = uuid.v4();
            pm.expect(uuid.validate(id)).to.be.true;
            pm.expect(id).to.not.equal(uuid.v4());
        });
        pm.test("globals", () => pm.expect(_.VERSION).to.equal("4.17.21"));
    "#);
    assert_all_pass(&out);
}

#[test]
fn crypto_chai_ajv_tv4_smoke() {
    let out = run(r#"
        const CryptoJS = require('crypto-js'), chai = require('chai'), Ajv = require('ajv'), tv4 = require('tv4');
        pm.test("md5", () => pm.expect(CryptoJS.MD5("abc").toString()).to.equal("900150983cd24fb0d6963f7d28e17f72"));
        pm.test("sha256", () => pm.expect(CryptoJS.SHA256("abc").toString()).to.equal("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        pm.test("hmac", () => pm.expect(CryptoJS.HmacSHA256("what do ya want for nothing?", "Jefe").toString()).to.equal("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
        pm.test("aes", () => {
            const enc = CryptoJS.AES.encrypt("secret", "pass").toString();
            pm.expect(CryptoJS.AES.decrypt(enc, "pass").toString(CryptoJS.enc.Utf8)).to.equal("secret");
        });
        pm.test("base64", () => pm.expect(CryptoJS.enc.Base64.stringify(CryptoJS.enc.Utf8.parse("hi"))).to.equal("aGk="));
        pm.test("chai", () => { chai.expect([1, 2]).to.have.lengthOf(2); chai.assert.equal(1, 1); });
        pm.test("ajv", () => {
            const v = new Ajv({ allErrors: true }).compile({ type: "object", required: ["id"], properties: { id: { type: "integer" } } });
            pm.expect(v({ id: 1 })).to.be.true;
            pm.expect(v({ id: "x" })).to.be.false;
        });
        pm.test("tv4", () => {
            pm.expect(tv4.validate({ a: 1 }, { type: "object", properties: { a: { type: "number" } } })).to.be.true;
            pm.expect(tv4.validate({ a: "s" }, { type: "object", properties: { a: { type: "number" } } })).to.be.false;
        });
    "#);
    assert_all_pass(&out);
}

#[test]
fn xml_csv_cheerio_smoke() {
    let out = run(r#"
        const xml2js = require('xml2js'), parse = require('csv-parse/lib/sync'), cheerio = require('cheerio');
        pm.test("xml2js", () => {
            let res;
            xml2js.parseString("<a><b id='1'>hi</b></a>", (e, r) => { res = r; });
            pm.expect(res.a.b[0]._).to.equal("hi");
            pm.expect(res.a.b[0].$.id).to.equal("1");
        });
        pm.test("xml2Json legacy", () => pm.expect(xml2Json("<a><b>x</b></a>").a.b).to.equal("x"));
        pm.test("csv", () => {
            const rows = parse("a,b\n1,2\n3,4\n", { columns: true });
            pm.expect(rows).to.eql([{ a: "1", b: "2" }, { a: "3", b: "4" }]);
        });
        pm.test("cheerio", () => {
            const $ = cheerio.load("<ul><li class='x'>one</li><li>two</li></ul>");
            pm.expect($("li").length).to.equal(2);
            pm.expect($("li.x").text()).to.equal("one");
        });
        pm.test("atob/btoa", () => pm.expect(require('atob')(require('btoa')("hey"))).to.equal("hey"));
    "#);
    assert_all_pass(&out);
}

#[test]
fn legacy_lazy_globals_and_redeclaration() {
    let out = run(r#"
        pm.test("_ global", () => pm.expect(_.isArray([])).to.be.true);
        pm.test("CryptoJS global", () => pm.expect(CryptoJS.MD5("").toString()).to.have.lengthOf(32));
        var tv4 = require('tv4');
        pm.test("var redeclare", () => pm.expect(typeof tv4.validate).to.equal("function"));
    "#);
    assert_all_pass(&out);
}

#[test]
fn unknown_module_throws() {
    let out = run(r#"
        pm.test("unknown", () => pm.expect(() => require("left-pad")).to.throw("module 'left-pad' is not available"));
        pm.test("fs", () => pm.expect(() => require("fs")).to.throw("not available"));
    "#);
    assert_all_pass(&out);
}

#[test]
fn library_mutations_do_not_leak_between_runs() {
    let out = run(r#"
        const _ = require('lodash');
        _.leaked = 1;
        Array.prototype.rigelLeak = 1;
        globalThis.leakedGlobal = 1;
        pm.test("set", () => {});
    "#);
    assert_eq!(out.error, None);
    let out = run(r#"
        const _ = require('lodash');
        pm.test("lodash fresh", () => pm.expect(_.leaked).to.equal(undefined));
        pm.test("proto fresh", () => pm.expect([].rigelLeak).to.equal(undefined));
        pm.test("global fresh", () => pm.expect(typeof leakedGlobal).to.equal("undefined"));
    "#);
    assert_all_pass(&out);
}

#[test]
fn send_request_callback_promise_and_async_test() {
    let host = Arc::new(MockHost::default());
    let out = run_host(
        r#"
        let order = [];
        pm.sendRequest("http://x.test/a", (err, res) => {
            order.push("cb");
            pm.test("callback", () => {
                pm.expect(err).to.equal(null);
                pm.expect(res.code).to.equal(201);
                pm.expect(res.json().url).to.equal("http://x.test/a");
                pm.expect(res.headers.get("x-echo")).to.equal("GET");
            });
            pm.variables.set("order", order.join(","));
        });
        order.push("sync");
        pm.sendRequest({ url: "http://x.test/b", method: "POST", header: { "X-A": "1" },
                         body: { mode: "raw", raw: "payload" } }).then((res) => {
            pm.test("promise", () => pm.expect(res.json().body).to.equal("payload"));
        });
        pm.sendRequest({ url: "http://x.test/c", method: "POST",
                         body: { mode: "urlencoded", urlencoded: [{ key: "k", value: "a b" }] } }, () => {});
        pm.test("await", async () => {
            const res = await new Promise((resolve, reject) =>
                pm.sendRequest("http://x.test/d", (e, r) => (e ? reject(e) : resolve(r))));
            pm.expect(res.code).to.equal(201);
        });
        pm.sendRequest("http://x.test/fail", (err) => {
            pm.test("error arrives", () => pm.expect(err.message).to.equal("connection refused"));
        });
        "#,
        Some(host.clone()),
        &Limits::default(),
    );
    assert_all_pass(&out);
    assert_eq!(out.variables.local["order"], "sync,cb");
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent[1].method, "POST");
    assert_eq!(sent[1].headers[0].key, "X-A");
    assert_eq!(sent[2].body.as_deref(), Some("k=a%20b"));
    assert!(
        sent[2]
            .headers
            .iter()
            .any(|h| h.value == "application/x-www-form-urlencoded")
    );
}

#[test]
fn send_request_limit_and_no_host() {
    let host = Arc::new(MockHost::default());
    let limits = Limits {
        max_sends: 2,
        ..Default::default()
    };
    let out = run_host(
        r#"
        const errs = [];
        for (let i = 0; i < 4; i++) pm.sendRequest("http://x.test/" + i, (e) => { if (e) errs.push(e.message); });
        pm.test("limit", async () => {
            await Promise.resolve(); await Promise.resolve();
            pm.expect(errs).to.have.lengthOf(2);
            pm.expect(errs[0]).to.include("limit exceeded (2 per script)");
        });
        "#,
        Some(host.clone()),
        &limits,
    );
    assert_all_pass(&out);
    assert_eq!(host.sent.lock().unwrap().len(), 2);

    let out = run(
        r#"pm.sendRequest("http://x.test", (e) => pm.test("denied", () => pm.expect(e.message).to.include("not available")));"#,
    );
    assert_all_pass(&out);
}

#[test]
fn cookies_read_and_jar() {
    let host = Arc::new(MockHost::default());
    host.cookies.lock().unwrap().push(CookieEntry {
        name: "sid".into(),
        value: "abc".into(),
    });
    let out = run_host(
        r#"
        pm.test("get/has/toObject", () => {
            pm.expect(pm.cookies.get("sid")).to.equal("abc");
            pm.expect(pm.cookies.has("nope")).to.be.false;
            pm.expect(pm.cookies.toObject()).to.eql({ sid: "abc" });
        });
        const jar = pm.cookies.jar();
        jar.set("http://api.test/", "theme", "dark", (err) => {
            pm.test("set", () => pm.expect(pm.cookies.get("theme")).to.equal("dark"));
            jar.getAll("http://api.test/", (e, all) => pm.test("getAll", () => pm.expect(all.map((c) => c.name)).to.eql(["sid", "theme"])));
            jar.unset("http://api.test/", "sid").then(() =>
                pm.test("unset", () => pm.expect(pm.cookies.has("sid")).to.be.false));
        });
        "#,
        Some(host),
        &Limits::default(),
    );
    assert_all_pass(&out);
}

#[test]
fn visualizer_is_carried_in_output() {
    let out = run(r#"pm.visualizer.set("<p>{{name}}</p>", { name: "Ada", rows: [1, 2] });"#);
    let viz = out.visualizer.unwrap();
    assert_eq!(viz.template, "<p>{{name}}</p>");
    assert_eq!(viz.data["rows"][1], 2);
}

#[test]
fn url_helpers_info_and_execution() {
    let out = run(r#"
        pm.test("url parts", () => {
            const u = pm.request.url;
            pm.expect(u.getQueryString()).to.equal("a=1");
            pm.expect(u.getHost()).to.equal("api.test");
            pm.expect(u.getPath()).to.equal("/users");
            pm.expect(u.getPathWithQuery()).to.equal("/users?a=1");
            pm.expect(u.port).to.equal("8080");
            pm.expect(u.query.get("a")).to.equal("1");
        });
        pm.request.url.addQueryParams("b=2&c=x y");
        pm.request.url.addQueryParams([{ key: "d", value: "4" }]);
        pm.request.url.removeQueryParams("a");
        pm.test("mutated", () => pm.expect(pm.request.url.toString()).to.equal("http://api.test:8080/users?b=2&c=x y&d=4"));
        pm.test("info", () => {
            pm.expect(pm.info).to.have.property("requestId");
            pm.expect(pm.info.iterationCount).to.equal(0);
            pm.expect(pm.iterationData.toObject()).to.eql({});
        });
        pm.test("json cache", () => pm.expect(pm.response.json()).to.equal(pm.response.json()));
        pm.execution.skipRequest();
    "#);
    assert_all_pass(&out);
    assert!(out.skip_request);
}

#[test]
fn json_schema_assertions() {
    let out = run(r#"
        const schema = { type: "object", required: ["id", "name"], properties: { id: { type: "integer" }, name: { type: "string" } } };
        pm.test("response ok", () => pm.response.to.have.jsonSchema(schema));
        pm.test("expect ok", () => pm.expect(pm.response.json()).to.have.jsonSchema(schema));
        pm.test("response bad", () => pm.response.to.have.jsonSchema({ type: "object", required: ["zzz"] }));
        pm.test("not bad", () => pm.response.to.not.have.jsonSchema({ type: "object", required: ["zzz"] }));
    "#);
    let by = |n: &str| out.tests.iter().find(|t| t.name == n).unwrap();
    assert_eq!(by("response ok").status, TestStatus::Passed);
    assert_eq!(by("expect ok").status, TestStatus::Passed);
    assert_eq!(by("response bad").status, TestStatus::Failed);
    assert_eq!(by("not bad").status, TestStatus::Passed);
}

#[test]
fn deadline_covers_library_loading_and_hung_scripts() {
    let limits = Limits {
        timeout: Duration::from_millis(150),
        ..Default::default()
    };
    let out = run_host(
        "const _ = require('lodash'); while (true) { _.noop(); }",
        None,
        &limits,
    );
    assert_eq!(out.error.as_deref(), Some("script timed out after 150 ms"));
}
