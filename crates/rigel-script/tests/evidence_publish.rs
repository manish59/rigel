//! `rigel.evidence.publish(key, value)` (ADR 0045) in JavaScript and Python: values reach the
//! output, keys and size are checked.

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
    VariableScopes,
};
use serde_json::json;

fn input() -> ScriptInput {
    ScriptInput {
        phase: Phase::Test,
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

fn js(code: &str) -> ScriptOutput {
    QuickJsEngine
        .run(code, &input(), &Limits::default())
        .unwrap()
}

#[test]
fn js_publish_reaches_the_output() {
    let out = js("rigel.evidence.publish('count', 3);\n\
         pm.evidence.publish('rule.outcome', {rule: 'R-7', ok: true, rows: [1, 2]});\n\
         rigel.evidence.publish('count', 4);");
    assert_eq!(out.error, None);
    assert_eq!(out.published["count"], json!(4));
    assert_eq!(
        out.published["rule.outcome"],
        json!({"rule": "R-7", "ok": true, "rows": [1, 2]})
    );
    // Nothing published: the key is absent from the output.
    assert!(js("1;").published.is_empty());
}

#[test]
fn js_publish_checks_keys_values_and_size() {
    for (code, want) in [
        ("rigel.evidence.publish('bad key', 1)", "invalid key"),
        ("rigel.evidence.publish('', 1)", "invalid key"),
        ("rigel.evidence.publish('f', () => 1)", "not JSON"),
        (
            "rigel.evidence.publish('a', 'x'.repeat(200 * 1024)); rigel.evidence.publish('b', 'y'.repeat(100 * 1024))",
            "256 KiB",
        ),
    ] {
        let out = js(code);
        let e = out.error.unwrap_or_default();
        assert!(e.contains(want), "{code}: {e}");
    }
    // A caught error leaves the earlier value in place.
    let out = js(
        "rigel.evidence.publish('a', 1); try { rigel.evidence.publish('b', 'x'.repeat(300 * 1024)); } catch (e) {}",
    );
    assert_eq!(out.error, None);
    assert_eq!(out.published.len(), 1);
}

#[cfg(feature = "python")]
#[test]
fn python_publish_reaches_the_output_and_is_checked() {
    let py = |code: &str| {
        rigel_script::python::PythonEngine
            .run(code, &input(), &Limits::default())
            .unwrap()
    };
    let out = py("rigel.evidence.publish('table', [{'id': 1}, {'id': 2}])\n\
         pm.evidence.publish('ok', True)\n");
    assert_eq!(out.error, None);
    assert_eq!(out.published["table"], json!([{"id": 1}, {"id": 2}]));
    assert_eq!(out.published["ok"], json!(true));
    for (code, want) in [
        ("rigel.evidence.publish('bad key', 1)", "invalid key"),
        ("rigel.evidence.publish('x', 'y' * (300 * 1024))", "256 KiB"),
    ] {
        let e = py(code).error.unwrap_or_default();
        assert!(e.contains(want), "{code}: {e}");
    }
}

#[test]
fn engine_side_merge_enforces_the_same_rules() {
    let mut into = std::collections::BTreeMap::new();
    let e = rigel_script::publish::merge(
        &mut into,
        std::collections::BTreeMap::from([("../x".to_owned(), json!(1))]),
    )
    .unwrap_err();
    assert!(e.contains("invalid key"), "{e}");
    assert!(into.is_empty());
}
