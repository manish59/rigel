//! `rigel lint` and `rigel docs` end to end.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rigel-spec/tests/fixtures")
        .join(name)
}

fn rigel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(args)
        .output()
        .unwrap()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn clean_spec_exits_zero() {
    let out = rigel(&["lint", &s(&fx("petstore30.yaml"))]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("no problems"));
}

#[test]
fn broken_spec_exits_one_with_positions() {
    let out = rigel(&["lint", &s(&fx("broken.yaml"))]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(":4:3  error"), "{text}");
    assert!(text.contains("duplicate-operation-id"));
}

#[test]
fn fail_on_controls_the_exit_code() {
    // The 3.0 petstore with its contact removed only has info-level findings.
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("a.yaml");
    std::fs::write(
        &spec,
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths:\n  /a:\n    get:\n      summary: s\n      description: d\n      operationId: a\n      tags: [x]\n      responses:\n        '200': {description: ok}\ntags:\n  - name: x\n",
    )
    .unwrap();
    let p = s(&spec);
    assert_eq!(rigel(&["lint", &p]).status.code(), Some(0));
    assert_eq!(
        rigel(&["lint", &p, "--fail-on", "info"]).status.code(),
        Some(1)
    );
    assert_eq!(
        rigel(&["lint", &p, "--fail-on", "never"]).status.code(),
        Some(0)
    );
}

#[test]
fn json_envelope_and_sarif() {
    let out = rigel(&["lint", &s(&fx("broken.yaml")), "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["command"], "lint");
    assert_eq!(v["ok"], false);
    assert!(v["data"]["summary"]["errors"].as_u64().unwrap() > 0);
    assert!(v["data"]["diagnostics"][0]["line"].as_u64().unwrap() >= 1);

    let out = rigel(&["lint", &s(&fx("broken.yaml")), "--format", "sarif"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["version"], "2.1.0");
    assert!(!v["runs"][0]["results"].as_array().unwrap().is_empty());
}

#[test]
fn config_file_is_discovered_and_validated() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("a.yaml");
    std::fs::write(
        &spec,
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".rigel-lint.toml"),
        "[rules]\ninfo-description = \"error\"\n",
    )
    .unwrap();
    let out = rigel(&["lint", &s(&spec)]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("info-description"));

    std::fs::write(
        dir.path().join(".rigel-lint.toml"),
        "[rules]\nnope = \"off\"\n",
    )
    .unwrap();
    assert_eq!(rigel(&["lint", &s(&spec)]).status.code(), Some(4));
}

#[test]
fn missing_file_exits_three() {
    assert_eq!(
        rigel(&["lint", "/no/such/spec.yaml"]).status.code(),
        Some(3)
    );
}

#[test]
fn docs_writes_a_site_from_a_spec_and_from_a_collection() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    let out = rigel(&["docs", &s(&fx("petstore30.yaml")), "-o", &s(&site)]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let html = std::fs::read_to_string(site.join("index.html")).unwrap();
    assert!(html.contains("Petstore") && html.contains("curl"));

    let coll = dir.path().join("coll");
    let out = rigel(&["new", &s(&coll)]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let site2 = dir.path().join("site2");
    let out = rigel(&["docs", &s(&coll), "-o", &s(&site2)]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(site2.join("index.html").is_file());
}
