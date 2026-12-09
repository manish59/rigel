//! BUG-011: a file outside the collection is sent only when this user allowed that exact
//! file (or the CLI's blanket opt-in is on); a copy inside the collection always works.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_engine::http::refused_outside_file;
use rigel_engine::single::{SendOptions, send_one};
use rigel_engine::{AllowedFiles, HttpClient, RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, Body, Collection, CollectionMeta, Request};
use rigel_script::Engines;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, r: Request) -> Collection {
    let meta = CollectionMeta {
        git: Default::default(),
        network: Default::default(),
        name: "Outside".into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Default::default(),
    };
    save_collection_meta(dir, &meta).unwrap();
    let mut r = r;
    r.seq = 1;
    save_request(&dir.join("r.req.toml"), &r).unwrap();
    rigel_model::fs::load_collection(dir).unwrap()
}

fn binary(path: &str) -> Body {
    Body::Binary {
        path: path.to_owned(),
        content_type: Some("application/octet-stream".into()),
    }
}

async fn server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

/// Run the collection's one request with `allowed`; the error, or the body received.
async fn run(dir: &Path, body: Body, allowed: AllowedFiles) -> Result<Vec<u8>, String> {
    let server = server().await;
    let mut r = Request::new("a", "POST", format!("{}/x", server.uri()));
    r.body = body;
    let c = collection(dir, r);
    let opts = RunOptions {
        base_dir: dir.to_owned(),
        allowed_outside_files: allowed,
        ..Default::default()
    };
    let sum = Runner::default().run(&c, &opts, |_| {}).await;
    if let Some(e) = &sum.results[0].error {
        return Err(e.clone());
    }
    Ok(server.received_requests().await.unwrap().remove(0).body)
}

fn outside_file() -> (tempfile::TempDir, PathBuf) {
    let other = tempfile::tempdir().unwrap();
    let file = other.path().join("report.pdf");
    std::fs::write(&file, b"%PDF outside").unwrap();
    let canon = std::fs::canonicalize(&file).unwrap();
    (other, canon)
}

#[tokio::test]
async fn never_picked_path_is_refused_until_allowed() {
    let dir = project_dir();
    let (_other, file) = outside_file();
    let abs = file.to_string_lossy().into_owned();

    // A cloned collection pointing at an absolute path: refused, naming the file.
    let err = run(dir.path(), binary(&abs), AllowedFiles::default())
        .await
        .unwrap_err();
    assert_eq!(refused_outside_file(&err), Some(file.clone()), "{err}");

    // Another file allowed does not open this one.
    let (_o2, unrelated) = outside_file();
    let err = run(dir.path(), binary(&abs), AllowedFiles::new([unrelated]))
        .await
        .unwrap_err();
    assert!(refused_outside_file(&err).is_some(), "{err}");

    // "Use from where it is": exactly this file is allowed and sent.
    let got = run(dir.path(), binary(&abs), AllowedFiles::new([file.clone()]))
        .await
        .unwrap();
    assert_eq!(got, b"%PDF outside");
}

#[tokio::test]
async fn copied_file_sends_without_any_allowance() {
    let dir = project_dir();
    std::fs::create_dir(dir.path().join("files")).unwrap();
    std::fs::write(dir.path().join("files/report.pdf"), b"%PDF copy").unwrap();
    let got = run(
        dir.path(),
        binary("files/report.pdf"),
        AllowedFiles::default(),
    )
    .await
    .unwrap();
    assert_eq!(got, b"%PDF copy");
}

#[tokio::test]
async fn single_send_and_multipart_follow_the_allow_list() {
    let dir = project_dir();
    let (_other, file) = outside_file();
    let server = server().await;
    let mut r = Request::new("a", "POST", format!("{}/x", server.uri()));
    r.body = Body::Multipart {
        parts: vec![rigel_model::MultipartPart::file(
            "doc",
            file.to_string_lossy(),
        )],
    };
    let c = collection(dir.path(), r.clone());
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let mut opts = SendOptions {
        base_dir: dir.path().to_owned(),
        ..SendOptions::default()
    };
    let refused = send_one(&http, &engines, &c, "r.req.toml", &r, &opts).await;
    let err = match refused {
        Err(e) => e.to_string(),
        Ok(o) => o.result.error.unwrap_or_default(),
    };
    assert_eq!(refused_outside_file(&err), Some(file.clone()), "{err}");

    opts.allowed_outside_files = AllowedFiles::new([file]);
    let out = send_one(&http, &engines, &c, "r.req.toml", &r, &opts)
        .await
        .unwrap();
    assert_eq!(out.result.error, None);
    let got = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&got.last().unwrap().body).into_owned();
    assert!(body.contains("%PDF outside"), "{body}");
}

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

#[test]
fn refusal_text_round_trips_only_for_refusals() {
    assert_eq!(refused_outside_file("connection refused"), None);
}
