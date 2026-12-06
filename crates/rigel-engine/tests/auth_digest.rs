//! End-to-end: Digest challenge/response through the runner.

use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, DigestAuth, Request, Scripts};
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn digest_retry_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/secret"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/secret"))
        .respond_with(ResponseTemplate::new(401).insert_header(
            "WWW-Authenticate",
            r#"Digest realm="rigel", nonce="abc123", qop="auth", opaque="op", algorithm=SHA-256"#,
        ))
        .with_priority(2)
        .mount(&server)
        .await;

    let dir = project_dir();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Digest".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let mut r = Request::new("Secret", "GET", format!("{}/secret", server.uri()));
    r.seq = 1;
    r.auth = Auth::Digest(DigestAuth {
        username: "ada".into(),
        password: "pw".into(),
    });
    save_request(&dir.path().join("secret.req.toml"), &r).unwrap();

    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;
    assert_eq!(summary.results.len(), 1);
    assert_eq!(
        summary.results[0].status,
        Some(200),
        "{:#?}",
        summary.results
    );
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}
