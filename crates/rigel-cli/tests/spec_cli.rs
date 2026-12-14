//! `rigel lint` and `rigel docs` end to end.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rigel-spec/tests/fixtures")
        .join(name)
}

fn rigel(args: &[&str]) -> Output {
    rigel_isolated().args(args).output().unwrap()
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
    // Outside a project `rigel new` makes `coll` the project, the collection below it.
    let out = rigel(&["docs", &s(&coll.join("collections/coll")), "-o", &s(&site2)]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(site2.join("index.html").is_file());
}

// ---- rigel spec diff / gen-tests ---------------------------------------------

#[test]
fn diff_of_identical_specs_exits_zero() {
    let p = s(&fx("petstore30.yaml"));
    let out = rigel(&["spec", "diff", &p, &p]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("no differences"));
}

#[test]
fn diff_with_breaking_changes_exits_one() {
    let (a, b) = (s(&fx("petstore30.yaml")), s(&fx("petstore30-next.yaml")));
    let out = rigel(&["spec", "diff", &a, &b]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    for id in [
        "response-removed",
        "response-property-removed",
        "request-constraint-tightened",
        "operation-added",
    ] {
        assert!(text.contains(id), "{id} missing in {text}");
    }
    let out = rigel(&["spec", "diff", "--no-fail", &a, &b]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn additive_changes_pass_the_ci_gate() {
    let out = rigel(&[
        "spec",
        "diff",
        &s(&fx("petstore30.yaml")),
        &s(&fx("petstore30-additive.yaml")),
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("response-property-added"));
}

#[test]
fn diff_json_and_markdown_formats() {
    let (a, b) = (s(&fx("petstore30.yaml")), s(&fx("petstore30-next.yaml")));
    let out = rigel(&["spec", "diff", "--format", "json", &a, &b]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["summary"]["breaking"].as_u64().unwrap() >= 3);
    assert!(
        v["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "response-removed")
    );
    let out = rigel(&["--json", "spec", "diff", &a, &b]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false, "{v}");
    let dir = tempfile::tempdir().unwrap();
    let md = dir.path().join("changes.md");
    let out = rigel(&[
        "spec",
        "diff",
        "--format",
        "markdown",
        "-o",
        &s(&md),
        &a,
        &b,
    ]);
    assert_eq!(out.status.code(), Some(1));
    let text = std::fs::read_to_string(md).unwrap();
    assert!(text.contains("## Breaking changes") && text.contains("`GET /pets/{petId}`"));
}

#[test]
fn gen_tests_writes_a_collection() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("gen");
    let out = rigel(&[
        "spec",
        "gen-tests",
        &s(&fx("petstore30.yaml")),
        "-o",
        &s(&out_dir),
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out_dir.join("rigel.toml").is_file());
    let create = out_dir.join("createpet");
    let files: Vec<String> = std::fs::read_dir(&create)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        files.iter().any(|f| f.ends_with("positive.req.toml")),
        "{files:?}"
    );
    assert!(files.iter().any(|f| f.contains("missing-id")), "{files:?}");
    let text = std::fs::read_to_string(create.join("01-positive.req.toml")).unwrap();
    assert!(text.contains("{{base_url}}/pets") && text.contains("jsonSchema"));
}

#[test]
fn gen_tests_kind_filter_dry_run_and_errors() {
    let out = rigel(&[
        "spec",
        "gen-tests",
        "--dry-run",
        "--kinds",
        "positive",
        &s(&fx("petstore30.yaml")),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("would write 3 test request(s)"), "{text}");
    let bad = rigel(&[
        "spec",
        "gen-tests",
        "--kinds",
        "nope",
        &s(&fx("petstore30.yaml")),
    ]);
    assert_ne!(bad.status.code(), Some(0));
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}

/// RIGEL-AUDIT-053: `rigel new` from a test records trust in the test's own store, not the
/// developer's (or CI runner's) real one.
#[test]
fn tests_leave_the_real_trust_store_alone() {
    let real = rigel_workspace::default_trust_file();
    let before = real.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
    let dir = tempfile::tempdir().unwrap();
    let col = dir.path().join("isolated-new");
    // Its own config folder: the other tests share the per-process one and rewrite its
    // trusted.toml concurrently, which could drop this entry.
    let base = dir.path().join("dirs");
    let o = rigel_isolated()
        .env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"))
        .args(["new", col.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let after = real.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
    assert_eq!(before, after, "the real trust store changed");
    let own = std::fs::read_to_string(base.join("config/trusted.toml")).unwrap();
    assert!(own.contains("isolated-new"), "{own}");
}
