//! `rigel run --har`: every exchange of the run as HAR 1.2, secrets masked.

use std::process::Command;

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Scripts, Variable};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn run_writes_a_masked_har() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let secret = Variable {
        key: "token".into(),
        value: "har-secret-123456".into(),
        secret: true,
        ..Variable::default()
    };
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Har".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "Test".into(),
            environment: Some("test".into()),
            ..Default::default()
        },
    )
    .unwrap();
    rigel_model::fs::save_environment(
        dir.path(),
        &rigel_model::Environment {
            name: "test".into(),
            color: None,
            variables: vec![Variable {
                value: String::new(),
                ..secret.clone()
            }],
            hosts: Default::default(),
        },
    )
    .unwrap();
    let req = Request::new("A", "GET", format!("{}/a?k={{{{token}}}}", server.uri()));
    save_request(&dir.path().join("a.req.toml"), &req).unwrap();
    let har = dir.path().join("out.har");
    let d = dir.path().to_path_buf();
    let h = har.clone();
    let out = tokio::task::spawn_blocking(move || {
        rigel_isolated()
            .current_dir(&d)
            .env("RIGEL_TRUST", "1")
            .args(["run", ".", "--env-var", &format!("token={}", secret.value)])
            .arg("--har")
            .arg(&h)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&har).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["log"]["version"], "1.2");
    let e = &doc["log"]["entries"][0];
    assert_eq!(e["request"]["method"], "GET");
    assert_eq!(e["response"]["status"], 200);
    assert_eq!(e["response"]["content"]["text"], r#"{"ok":true}"#);
    // The secret is masked everywhere: the Authorization header and the query.
    assert!(!text.contains("har-secret-123456"), "{text}");
    assert_eq!(e["request"]["queryString"][0]["value"], "***");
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
