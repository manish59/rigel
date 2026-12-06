//! Mock straight from a file: Postman, HAR, OpenAPI and a collection directory.

use std::path::{Path, PathBuf};

use rigel_mock::Mock;
use rigel_mock::source::{GENERATED, Kind, load};
use serde_json::Value;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

async fn serve(mock: Mock) -> String {
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let addr = "127.0.0.1:0".parse().unwrap();
        let _ = rigel_mock::serve(mock, addr, |a| {
            let _ = tx.send(a);
        })
        .await;
    });
    format!("http://{}", rx.await.unwrap())
}

async fn get(url: &str, header: Option<(&str, &str)>) -> (u16, String) {
    let mut rb = reqwest::Client::new().get(url);
    if let Some((k, v)) = header {
        rb = rb.header(k, v);
    }
    let r = rb.send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test]
async fn postman_collection_becomes_a_mock() {
    let src = load(&fx("pets.postman.json")).unwrap();
    assert_eq!(src.kind, Kind::Postman);
    // The request without saved responses got a generated 200, and is listed.
    assert_eq!(src.generated, vec!["POST {{baseUrl}}/pets".to_owned()]);
    let mock = Mock::new(&src.collection, &src.root);
    let routes = mock.routes();
    assert!(
        routes
            .iter()
            .any(|r| r.example == GENERATED && r.method == "POST")
    );
    let base = serve(mock).await;

    // 2xx wins over the 404 declared first.
    let (s, body) = get(&format!("{base}/pets"), None).await;
    assert_eq!((s, body.as_str()), (200, "[{\"id\":1},{\"id\":2}]"));
    // Pick by name: x-rigel-example, or Prefer.
    let (s, _) = get(
        &format!("{base}/pets"),
        Some(("x-rigel-example", "none found")),
    )
    .await;
    assert_eq!(s, 404);
    let (s, _) = get(
        &format!("{base}/pets"),
        Some(("Prefer", "example=none found")),
    )
    .await;
    assert_eq!(s, 404);
    // `:id` matches any segment.
    let (s, body) = get(&format!("{base}/pets/7"), None).await;
    assert_eq!((s, body.as_str()), (200, "{\"id\":7}"));
    // Generated: echoes the JSON body of the request definition.
    let r = reqwest::Client::new()
        .post(format!("{base}/pets"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    assert_eq!(v["name"], "Rex");
}

#[tokio::test]
async fn har_capture_becomes_a_mock() {
    let src = load(&fx("shop.har")).unwrap();
    assert_eq!(src.kind, Kind::Har);
    // The failed entry (status 0) has no response to replay.
    assert_eq!(
        src.generated,
        vec!["GET https://shop.example.com/broken".to_owned()]
    );
    let base = serve(Mock::new(&src.collection, &src.root)).await;
    let r = reqwest::get(format!("{base}/orders?page=1")).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("set-cookie").is_none());
    assert_eq!(r.headers()["x-request-id"], "abc");
    assert_eq!(r.headers()["content-type"], "application/json");
    assert_eq!(r.text().await.unwrap(), "{\"orders\":[1,2]}");
    let r = reqwest::Client::new()
        .delete(format!("{base}/orders/9"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
}

#[tokio::test]
async fn openapi_braced_params_and_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("api.json");
    std::fs::write(
        &spec,
        r#"{"openapi":"3.0.0","info":{"title":"t","version":"1"},
            "paths":{"/items/{id}":{"get":{"responses":{"200":{"description":"ok",
            "content":{"application/json":{"example":{"ok":true}}}}}}}}}"#,
    )
    .unwrap();
    let src = load(&spec).unwrap();
    assert_eq!(src.kind, Kind::OpenApi);
    assert!(src.generated.is_empty());
    // A mock serves on its own address: missing `servers` is no concern.
    assert!(src.warnings.is_empty(), "{:?}", src.warnings);
    let base = serve(Mock::new(&src.collection, &src.root)).await;
    let (s, body) = get(&format!("{base}/items/42"), None).await;
    assert_eq!(s, 200, "{body}");

    // A Rigel collection directory.
    let coll = tempfile::tempdir().unwrap();
    rigel_model::project::save_collection_in_project(coll.path(), &src.collection).unwrap();
    let src = load(coll.path()).unwrap();
    assert_eq!(src.kind, Kind::Collection);
    assert_eq!(src.collection.flatten().len(), 1);
}

#[test]
fn unknown_files_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.txt");
    std::fs::write(&f, "just some text").unwrap();
    let err = load(&f).unwrap_err();
    assert!(err.contains("not an OpenAPI spec"), "{err}");
    assert!(load(&dir.path().join("missing.json")).is_err());
}
