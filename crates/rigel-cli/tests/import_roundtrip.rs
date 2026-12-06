//! Import → save → load → run: what an importer produces must be exactly
//! what the engine sends. Guards the wire-form-params / decoded-form-fields
//! contract documented on `rigel_model::Request::params`.

use rigel_engine::{RunOptions, Runner};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Import `input`, write it to disk, load it back, run it against a mock
/// server and return the (query, body) of each received request.
async fn import_and_send(input: &str, server: &MockServer) -> Vec<(Option<String>, String)> {
    let imported = rigel_import::import(input, None).expect("import");
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_collection_in_project(dir.path(), &imported.collection).unwrap();
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();

    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                base_dir: dir.path().to_owned(),
                ..Default::default()
            },
            |_| {},
        )
        .await;
    assert_eq!(summary.stats.requests_failed, 0, "{:#?}", summary.results);

    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|r| {
            (
                r.url.query().map(str::to_owned),
                String::from_utf8_lossy(&r.body).into_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn curl_query_and_form_body_survive_round_trip() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let base = server.uri();

    let input = format!(
        "curl '{base}/cb?redirect=https%3A%2F%2Fa%2F%3Fx%3D1%26y%3D2&q=a%23b'\n\
         curl -d 'q=hello+world&sum=1%2B1' {base}/form\n\
         curl -G --data-urlencode 'q=a&b c' {base}/search\n"
    );
    let got = import_and_send(&input, &server).await;

    assert_eq!(
        got[0].0.as_deref(),
        Some("redirect=https%3A%2F%2Fa%2F%3Fx%3D1%26y%3D2&q=a%23b")
    );
    assert_eq!(got[1].1, "q=hello+world&sum=1%2B1");
    assert_eq!(got[2].0.as_deref(), Some("q=a%26b%20c"));
}

#[tokio::test]
async fn postman_query_fragment_and_urlencoded_body_survive_round_trip() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let base = server.uri();

    let input = serde_json::json!({
        "info": {
            "name": "RT",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
        },
        "item": [
            {
                "name": "Query with fragment",
                "request": { "method": "GET", "url": format!("{base}/p?a=1%262&b=x#section") }
            },
            {
                "name": "Form",
                "request": {
                    "method": "POST",
                    "url": format!("{base}/form"),
                    "body": {
                        "mode": "urlencoded",
                        "urlencoded": [
                            { "key": "q", "value": "hello world" },
                            { "key": "sum", "value": "1+1" }
                        ]
                    }
                }
            }
        ]
    })
    .to_string();
    let got = import_and_send(&input, &server).await;

    assert_eq!(got[0].0.as_deref(), Some("a=1%262&b=x"));
    assert_eq!(got[1].1, "q=hello+world&sum=1%2B1");
}
