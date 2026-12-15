#![cfg(feature = "python")]
//! `rigel test` with Python code-first files (`*_test.py`, `test_*.py`).

use std::process::Output;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn rigel(args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || rigel_isolated().args(args).output().unwrap())
        .await
        .unwrap()
}

fn v(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn python_test_files_run_with_fixtures_params_and_failures() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "pong": true })))
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let tests = dir.path().join("tests");
    std::fs::create_dir_all(&tests).unwrap();
    std::fs::write(
        tests.join("ping_test.py"),
        format!(
            r#"
BASE = "{}"

@fixture
def api():
    return BASE

def test_pongs(api):
    r = rigel.request(api + "/ping")
    assert r.status == 200
    expect(r.json()["pong"]).to.be.true

@parametrize("a,b", [(1, 2), (3, 4)])
def test_pairs(a, b):
    assert b == a + 1

def test_fails_on_purpose():
    expect("a").to.equal("b")
"#,
            s.uri()
        ),
    )
    .unwrap();
    std::fs::write(
        tests.join("helper.py"),
        "raise Exception('not a test file')",
    )
    .unwrap();
    let xml = dir.path().join("out.xml");
    let o = rigel(v(&[
        "test",
        tests.to_str().unwrap(),
        "--trust",
        "-r",
        "junit",
        "--report-junit",
        xml.to_str().unwrap(),
    ]))
    .await;
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let xml = std::fs::read_to_string(xml).unwrap();
    for name in [
        "test_pongs",
        "test_pairs[1-2]",
        "test_pairs[3-4]",
        "test_fails_on_purpose",
    ] {
        assert!(xml.contains(name), "{name} missing: {xml}");
    }
    assert!(
        xml.contains("expected &quot;a&quot; to equal &quot;b&quot;")
            || xml.contains("expected \"a\" to equal \"b\""),
        "{xml}"
    );
    assert!(xml.contains("(line "), "{xml}");
    assert!(!xml.contains("helper.py"));
}

/// `test` is a global helper (and `from rigel import test` binds it again): it is not a
/// test. It used to show up as a failing one ("fixture 'name' not found"), so a file whose
/// tests all passed made `rigel test` exit 1.
#[tokio::test]
async fn the_test_helper_is_not_collected_as_a_test() {
    let dir = tempfile::tempdir().unwrap();
    let tests = dir.path().join("tests");
    std::fs::create_dir_all(&tests).unwrap();
    std::fs::write(
        tests.join("test_helpers.py"),
        r#"
from rigel import test, expect, fixture, parametrize

@test("adds")
def _():
    assert 1 + 1 == 2

def test_plain():
    expect(2).to.equal(2)
"#,
    )
    .unwrap();
    let xml = dir.path().join("out.xml");
    let o = rigel(v(&[
        "test",
        tests.to_str().unwrap(),
        "--trust",
        "-r",
        "junit",
        "--report-junit",
        xml.to_str().unwrap(),
    ]))
    .await;
    let xml = std::fs::read_to_string(xml).unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}{}\n{xml}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(xml.contains("test_plain") && xml.contains("adds"), "{xml}");
    assert!(!xml.contains("fixture 'name'"), "{xml}");
    assert!(xml.contains("tests=\"2\""), "{xml}");
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> std::process::Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
