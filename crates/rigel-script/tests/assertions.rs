//! Chai/Postman assertion forms, legacy aliases, and finish-step hardening.

use std::time::{Duration, Instant};

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Header, Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
    ScriptResponse, TestStatus, VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://localhost/".into(),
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
            body: r#"{"id": 7, "name": "Ada", "tags": ["a","b","c"], "a": {"b": [{"c": 5}]}}"#
                .into(),
            response_time_ms: 5,
            timings: Default::default(),
            size: 24,
        }),
        info: ScriptInfo::default(),
    }
}

fn run(code: &str) -> ScriptOutput {
    QuickJsEngine
        .run(code, &input(), &Limits::default())
        .unwrap()
}

fn status_of<'a>(out: &'a ScriptOutput, name: &str) -> &'a TestStatus {
    &out.tests.iter().find(|t| t.name == name).unwrap().status
}

fn all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
    assert!(!out.tests.is_empty());
}

#[test]
fn include_contain_chain_forms() {
    all_pass(&run(r#"
        const j = pm.response.json();
        pm.test("include.keys", () => pm.expect(j).to.include.keys("id"));
        pm.test("contain.keys", () => pm.expect(j).to.contain.keys("id", "name"));
        pm.test("include.members", () => pm.expect(j.tags).to.include.members(["a", "c"]));
        pm.test("plain include still works", () => pm.expect(j.tags).to.include("b"));
        pm.test("contain string", () => pm.expect("hello").to.contain("ell"));
        pm.test("exact keys still strict", () => pm.expect(() => pm.expect(j).to.have.keys("id")).to.throw());
        pm.test("exact members still strict", () => pm.expect(() => pm.expect(j.tags).to.have.members(["a"])).to.throw());
        pm.test("not include.keys", () => pm.expect(j).to.not.include.keys("zzz"));
    "#));
}

#[test]
fn length_forms() {
    all_pass(&run(r#"
        const j = pm.response.json();
        pm.test("length()", () => pm.expect(j.tags).to.have.length(3));
        pm.test("lengthOf()", () => pm.expect(j.tags).to.have.lengthOf(3));
        pm.test("length.above", () => pm.expect(j.tags).to.have.length.above(1));
        pm.test("length.within", () => pm.expect(j.tags).to.have.length.within(1, 5));
        pm.test("string length", () => pm.expect("abc").to.have.length(3));
        pm.test("length mismatch throws", () => pm.expect(() => pm.expect(j.tags).to.have.length(2)).to.throw());
    "#));
}

#[test]
fn nested_property() {
    all_pass(&run(r#"
        const j = pm.response.json();
        pm.test("nested value", () => pm.expect(j).to.have.nested.property("a.b[0].c", 5));
        pm.test("nested exists", () => pm.expect(j).to.have.nested.property("a.b[0]"));
        pm.test("nested chain", () => pm.expect(j).to.have.nested.property("a.b[0].c").that.equals(5));
        pm.test("nested missing", () => pm.expect(j).to.not.have.nested.property("a.x.y"));
        pm.test("nested wrong value throws", () => pm.expect(() => pm.expect(j).to.have.nested.property("a.b[0].c", 6)).to.throw());
    "#));
}

#[test]
fn response_negation() {
    all_pass(&run(r#"
        pm.test("not status", () => pm.response.to.not.have.status(404));
        pm.test("not status text", () => pm.response.to.not.have.status("Not Found"));
        pm.test("not ok on 404-ish", () => pm.response.to.not.be.notFound);
        pm.test("not clientError", () => pm.response.to.not.be.clientError);
        pm.test("not header", () => pm.response.to.not.have.header("X-Missing"));
        pm.test("not.have.status fails when equal", () => pm.expect(() => pm.response.to.not.have.status(200)).to.throw());
        pm.test("not.be.ok fails on 200", () => pm.expect(() => pm.response.to.not.be.ok).to.throw());
        pm.test("positive still works", () => { pm.response.to.have.status(200); pm.response.to.be.ok; });
    "#));
    let mut i = input();
    i.response.as_mut().unwrap().code = 500;
    i.response.as_mut().unwrap().status = "Error".into();
    let out = QuickJsEngine
        .run(
            r#"pm.test("not ok", () => pm.response.to.not.be.ok);
               pm.test("not 200", () => pm.response.to.not.have.status(200));"#,
            &i,
            &Limits::default(),
        )
        .unwrap();
    all_pass(&out);
}

#[test]
fn legacy_aliases_survive_clear() {
    let out = run(
        r#"pm.environment.set("old", "1"); pm.environment.clear(); environment.a = '1';
                     pm.globals.set("g", "1"); pm.globals.clear(); globals.b = "2";"#,
    );
    assert_eq!(out.error, None);
    assert_eq!(out.variables.environment.len(), 1);
    assert_eq!(out.variables.environment["a"], "1");
    assert_eq!(out.variables.globals["b"], "2");
}

#[test]
fn environment_collection_and_globals_write_run_values_and_read_the_normal_lookup() {
    let mut i = input();
    i.variables.environment.insert("host".into(), "env".into());
    i.variables
        .collection
        .insert("legacy".into(), "coll".into());
    i.variables.data.insert("row".into(), "1".into());
    let out = QuickJsEngine
        .run(
            r#"
            pm.test("get uses the lookup", () => {
              pm.expect(pm.collectionVariables.get("host")).to.equal("env");
              pm.expect(pm.environment.get("legacy")).to.equal("coll");
              pm.expect(pm.globals.get("row")).to.equal("1");
              pm.expect(pm.environment.has("legacy")).to.equal(true);
            });
            pm.collectionVariables.set("token", "t1");
            pm.globals.set("row", "run");
            pm.environment.set("gone", "x");
            pm.environment.unset("gone");
            pm.test("set wins over data and environment", () => {
              pm.expect(pm.variables.get("token")).to.equal("t1");
              pm.expect(pm.environment.get("token")).to.equal("t1");
              pm.expect(pm.variables.get("row")).to.equal("run");
              pm.expect(pm.environment.get("gone")).to.equal(undefined);
            });
            postman.setGlobalVariable("legacy_api", "l");
            "#,
            &i,
            &Limits::default(),
        )
        .unwrap();
    all_pass(&out);
    let local = &out.variables.local;
    assert_eq!(local["token"], "t1");
    assert_eq!(local["row"], "run");
    assert_eq!(local["legacy_api"], "l");
    assert!(!local.contains_key("gone"));
    // Mirrored, so hosts that diff the named scopes still see the change.
    assert_eq!(out.variables.collection["token"], "t1");
    assert_eq!(out.variables.globals["legacy_api"], "l");
}

#[test]
fn custom_message_survives_chain() {
    let out = run(r#"
        const j = pm.response.json();
        pm.test("chain", () => pm.expect(j, "MSG").to.have.property("id").that.equals(2));
        pm.test("nested chain", () => pm.expect(j, "NMSG").to.have.nested.property("a.b[0].c").that.equals(2));
    "#);
    assert_eq!(status_of(&out, "chain"), &TestStatus::Failed);
    let err = |n: &str| {
        out.tests
            .iter()
            .find(|t| t.name == n)
            .unwrap()
            .error
            .clone()
            .unwrap()
    };
    assert_eq!(err("chain"), "MSG: expected 7 to equal 2");
    assert!(err("nested chain").starts_with("NMSG: "));
}

fn expect_returns_quickly(code: &str, expect_error: bool) {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let start = Instant::now();
    let out = QuickJsEngine.run(code, &input(), &limits).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "{code}");
    assert_eq!(out.error.is_some(), expect_error, "{code}");

    // The next run on this thread still works.
    let out = run(r#"pm.test("ok", () => {}); pm.environment.set("k", "v");"#);
    assert_eq!(out.error, None);
    assert_eq!(out.variables.environment["k"], "v");
}

#[test]
fn replaced_finish_cannot_hang() {
    expect_returns_quickly(
        "globalThis.__rigel_finish = () => { while (true) {} };",
        false,
    );
}

#[test]
fn hostile_tojson_in_variables_cannot_hang() {
    expect_returns_quickly("environment.x = { toJSON() { while (true) {} } };", true);
}

#[test]
fn hostile_getter_and_patched_builtins_cannot_hang() {
    expect_returns_quickly(
        "Object.defineProperty(environment, 'y', { enumerable: true, get() { while (true) {} } });",
        true,
    );
    // Patched built-ins must not break or hijack result collection.
    let out = run(r#"
        pm.environment.set("k", "v");
        pm.test("t", () => {});
        Array.prototype.push = () => { while (true) {} };
        Array.prototype.map = () => { while (true) {} };
        Object.keys = () => { while (true) {} };
        JSON.stringify = () => "hacked";
    "#);
    assert_eq!(out.error, None);
    assert_eq!(out.variables.environment["k"], "v");
    assert_eq!(out.tests.len(), 1);
}

#[test]
fn object_values_are_serialized_not_called() {
    let out = run(
        r#"environment.o = { a: 1, toString() { throw new Error("no"); } }; environment.n = 5;"#,
    );
    assert_eq!(out.error, None);
    assert_eq!(out.variables.environment["n"], "5");
    assert!(out.variables.environment["o"].contains("\"a\":1"));
}
