#![cfg(feature = "python")]
//! `rigel test` with Python code-first files (`*_test.py`, `test_*.py`).

use std::process::Output;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn rigel(args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(args)
            .output()
            .unwrap()
    })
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
