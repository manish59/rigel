//! Micro-benchmark: `cargo test -p rigel-script --release --test perf -- --ignored --nocapture`.

use std::time::Instant;

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Header, Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptRequest, ScriptResponse,
    VariableScopes,
};

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://localhost/users".into(),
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
            size: 24,
        }),
        info: ScriptInfo::default(),
    }
}

#[test]
#[ignore]
fn per_script_time() {
    let code = r#"
        pm.test("status", () => pm.response.to.have.status(200));
        pm.test("body", () => pm.expect(pm.response.json().id).to.equal(7));
    "#;
    let input = input();
    let limits = Limits::default();
    for _ in 0..100 {
        QuickJsEngine.run(code, &input, &limits).unwrap();
    }
    let n = 2000;
    let start = Instant::now();
    for _ in 0..n {
        let out = QuickJsEngine.run(code, &input, &limits).unwrap();
        assert_eq!(out.error, None);
    }
    let per = start.elapsed() / n;
    println!("per-script: {per:?} ({n} runs)");
}
