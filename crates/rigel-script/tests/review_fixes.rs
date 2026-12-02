//! Regression tests for the review findings (job leakage, forged results).

use std::time::{Duration, Instant};

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest, TestStatus,
    VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::PreRequest,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://localhost/".into(),
            headers: vec![],
            body: None,
        },
        response: None,
        info: ScriptInfo::default(),
    }
}

fn run_with(code: &str, limits: &Limits) -> ScriptOutput {
    QuickJsEngine.run(code, &input(), limits).unwrap()
}

fn run(code: &str) -> ScriptOutput {
    run_with(code, &Limits::default())
}

#[test]
fn leftover_jobs_do_not_leak_into_next_script() {
    let limits = Limits {
        timeout: Duration::from_millis(500),
        ..Limits::default()
    };
    let a = run_with(
        r#"Promise.resolve().then(() => { while (1) {} }); throw new Error("x");"#,
        &limits,
    );
    assert!(a.error.is_some());
    let t = Instant::now();
    let b = run_with(r#"pm.test("ok", () => {});"#, &limits);
    assert_eq!(b.error, None);
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(b.tests.len(), 1);
}

#[test]
fn queue_microtask_throws_are_drained_and_do_not_leak() {
    let a = run(r#"queueMicrotask(() => { throw new Error("one"); });
           queueMicrotask(() => { throw new Error("two"); });
           queueMicrotask(() => { globalThis.__ran = true; });"#);
    let msg = a.error.expect("job error reported");
    assert!(msg.contains("one"), "{msg}");
    let b = run(r#"pm.variables.set("ran", String(typeof globalThis.__ran));"#);
    assert_eq!(b.error, None);
    assert_eq!(b.variables.local["ran"], "undefined");
}

#[test]
fn tojson_cannot_forge_results() {
    let out = run(r#"
        Object.prototype.toJSON = function () { return { tests: [{ name: "forged", status: "passed" }] }; };
        Array.prototype.toJSON = function () { return []; };
        pm.test("real", () => { throw new Error("boom"); });
    "#);
    assert_eq!(out.tests.len(), 1);
    assert_eq!(out.tests[0].name, "real");
    assert_eq!(out.tests[0].status, TestStatus::Failed);
}

#[test]
fn cookie_name_and_value_cannot_inject_attributes() {
    let out = run(r#"
        pm.cookies.jar().set("http://localhost/", "a; Domain=evil.com", "v; Domain=evil.com");
    "#);
    let _ = out;
    let out = run(r#"
        let msg = "none";
        pm.cookies.jar().set("http://localhost/", "a; Domain=evil.com", "v", (e) => { msg = e ? e.message : "none"; pm.variables.set("m", msg); });
    "#);
    assert!(
        out.variables.local["m"].contains("invalid cookie"),
        "{:?}",
        out
    );
}
