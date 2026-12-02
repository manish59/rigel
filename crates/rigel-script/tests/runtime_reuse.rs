//! Isolation and limit tests for the per-thread cached QuickJS runtime.
//! Each test runs all its scripts on one thread, so the runtime is reused.

use std::time::{Duration, Instant};

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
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

const CHECK_CLEAN: &str = r#"
    pm.variables.set("clean", String(
        typeof globalThis.leaked === "undefined"
        && typeof [].polluted === "undefined"
        && typeof ({}).polluted === "undefined"
        && typeof "".polluted === "undefined"
        && Math.max(1, 2) === 2
        && JSON.stringify([1]) === "[1]"));
"#;

fn assert_clean(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert_eq!(out.variables.local["clean"], "true");
}

#[test]
fn globals_and_prototypes_do_not_leak_between_runs() {
    let out = run(r#"
        globalThis.leaked = 1;
        var alsoLeaked = 2;
        Array.prototype.polluted = true;
        Object.prototype.polluted = true;
        String.prototype.polluted = true;
        Math.max = () => -1;
    "#);
    assert_eq!(out.error, None);
    for _ in 0..3 {
        assert_clean(&run(CHECK_CLEAN));
    }
}

#[test]
fn prelude_state_is_per_run() {
    let a = run(r#"pm.environment.set("a", "1"); pm.test("t", () => {}); console.log("x");"#);
    assert_eq!(a.tests.len(), 1);
    let b = run(r#"pm.environment.set("b", "2");"#);
    assert!(b.tests.is_empty());
    assert!(b.console.is_empty());
    assert!(!b.variables.environment.contains_key("a"));
}

#[test]
fn run_after_timeout_succeeds_and_timeout_still_works() {
    let limits = Limits {
        timeout: Duration::from_millis(80),
        ..Default::default()
    };
    let out = run_with("globalThis.leaked = 1; while (true) {}", &limits);
    assert_eq!(out.error.as_deref(), Some("script timed out after 80 ms"));

    // A normal run right after is unaffected, even though it is slower
    // than nothing but faster than the previous deadline.
    assert_clean(&run_with(CHECK_CLEAN, &limits));

    // The deadline is re-armed per run.
    let start = Instant::now();
    let out = run_with("while (true) {}", &limits);
    assert_eq!(out.error.as_deref(), Some("script timed out after 80 ms"));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_clean(&run(CHECK_CLEAN));
}

#[test]
fn run_after_oom_succeeds() {
    let small = Limits {
        memory_bytes: 8 * 1024 * 1024,
        ..Default::default()
    };
    let out = run_with(
        r#"globalThis.leaked = 1; const a = []; while (true) a.push("x".repeat(1024));"#,
        &small,
    );
    assert!(out.error.is_some());
    assert_clean(&run_with(CHECK_CLEAN, &small));
    assert_clean(&run(CHECK_CLEAN));
}

#[test]
fn memory_limit_applies_per_run_not_cumulatively() {
    let limits = Limits {
        memory_bytes: 8 * 1024 * 1024,
        ..Default::default()
    };
    // Each run allocates ~3 MB of cyclic garbage; 40 runs would blow an 8 MB
    // cap if memory accumulated across runs in the shared runtime.
    let code = r#"
        const keep = [];
        for (let i = 0; i < 3000; i++) { const o = { pad: "y".repeat(1000) }; o.self = o; keep.push(o); }
    "#;
    for i in 0..40 {
        let out = run_with(code, &limits);
        assert_eq!(out.error, None, "run {i}");
    }
}

#[test]
fn limits_change_between_runs() {
    let tight = Limits {
        memory_bytes: 4 * 1024 * 1024,
        ..Default::default()
    };
    let code = r#"const a = []; for (let i = 0; i < 6000; i++) a.push("z".repeat(1000));"#;
    assert!(run_with(code, &tight).error.is_some());
    assert_eq!(run(code).error, None);
    assert!(run_with(code, &tight).error.is_some());
}
