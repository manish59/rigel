//! Python engine: a script that swallows interrupts is abandoned. Lives in its own
//! test binary because RustPython's interrupt flag is process-global and the
//! abandoned thread keeps consuming it, which would starve sibling tests' timeouts.
#![cfg(feature = "python")]

use std::time::{Duration, Instant};

use rigel_script::python::PythonEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptRequest, VariableScopes,
};

fn run_with(code: &str, limits: &Limits) -> rigel_script::ScriptOutput {
    let input = ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://x".into(),
            headers: vec![],
            body: None,
        },
        response: None,
        info: ScriptInfo::default(),
    };
    PythonEngine.run(code, &input, limits).unwrap()
}

#[test]
fn infinite_loop_that_swallows_the_interrupt_is_abandoned() {
    let limits = Limits {
        timeout: Duration::from_millis(1500),
        ..Limits::default()
    };
    let start = Instant::now();
    let out = run_with(
        "while True:\n    try:\n        while True:\n            pass\n    except BaseException:\n        pass\n",
        &limits,
    );
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "{:?}",
        start.elapsed()
    );
    assert!(
        out.error.clone().unwrap().contains("timed out"),
        "{:?}",
        out.error
    );
}
