//! Contract checks and generated tests against a local mock server (no network).

use std::path::Path;
use std::sync::Arc;

use rigel_engine::{HttpClient, RunOptions, Runner, SendOptions, send_one};
use rigel_model::Request;
use rigel_script::{Engines, TestStatus};
use rigel_spec::Spec;
use rigel_spec::contract::SpecContract;
use rigel_spec::testgen::{self, GenOptions};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SPEC: &str = r##"
openapi: 3.0.3
info: {title: Pets, version: '1'}
paths:
  /pets/{id}:
    get:
      operationId: getPet
      parameters:
        - {name: id, in: path, required: true, schema: {type: integer}}
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Pet'}
components:
  schemas:
    Pet:
      type: object
      required: [id, name]
      properties:
        id: {type: integer}
        name: {type: string}
        tags: {type: array, items: {type: string}}
"##;

fn collection(root: &Path) -> rigel_model::Collection {
    rigel_model::project::create_project(root, "c").unwrap();
    std::fs::write(root.join("rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
    rigel_model::fs::load_collection(root).unwrap()
}

fn contract() -> Option<Arc<dyn rigel_engine::contract::ContractChecker>> {
    Some(Arc::new(SpecContract::new(
        Spec::from_text(SPEC, None).unwrap(),
    )))
}

async fn send(server: &MockServer, url_path: &str) -> rigel_engine::SendOutcome {
    let dir = tempfile::tempdir().unwrap();
    let c = collection(dir.path());
    let req = Request::new("Get", "GET", format!("{}{url_path}", server.uri()));
    send_one(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        "get.req.toml",
        &req,
        &SendOptions {
            contract: contract(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn serve(server: &MockServer, body: serde_json::Value, status: u16) {
    Mock::given(method("GET"))
        .and(path("/pets/7"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn conforming_response_passes_the_contract_test() {
    let server = MockServer::start().await;
    serve(
        &server,
        serde_json::json!({"id": 7, "name": "Rex", "tags": ["a"]}),
        200,
    )
    .await;
    let out = send(&server, "/pets/7").await;
    let t = out
        .result
        .tests
        .iter()
        .find(|t| t.name.starts_with("contract:"))
        .unwrap();
    assert_eq!(t.name, "contract: GET /pets/{id}");
    assert_eq!(t.status, TestStatus::Passed, "{t:?}");
}

#[tokio::test]
async fn violating_response_fails_with_the_json_path() {
    let server = MockServer::start().await;
    serve(
        &server,
        serde_json::json!({"id": 7, "name": "Rex", "tags": ["a", 3]}),
        200,
    )
    .await;
    let out = send(&server, "/pets/7").await;
    let t = out
        .result
        .tests
        .iter()
        .find(|t| t.name.starts_with("contract:"))
        .unwrap();
    assert_eq!(t.status, TestStatus::Failed);
    assert!(t.error.as_deref().unwrap().contains("$.tags[1]"), "{t:?}");
}

#[tokio::test]
async fn undocumented_status_fails_and_unknown_routes_are_skipped() {
    let server = MockServer::start().await;
    serve(&server, serde_json::json!({"error": "boom"}), 500).await;
    let out = send(&server, "/pets/7").await;
    let t = out
        .result
        .tests
        .iter()
        .find(|t| t.name.starts_with("contract:"))
        .unwrap();
    assert_eq!(t.status, TestStatus::Failed);
    assert!(
        t.error
            .as_deref()
            .unwrap()
            .contains("status 500 is not documented")
    );

    Mock::given(method("GET"))
        .and(path("/other"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let out = send(&server, "/other").await;
    assert!(out.result.tests.is_empty());
}

const API: &str = r##"
openapi: 3.0.3
info: {title: Pets, version: '1'}
servers: [{url: 'http://localhost/v1'}]
security: [{key: []}]
paths:
  /pets:
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewPet'}
      responses:
        '201':
          description: created
          content:
            application/json:
              schema: {$ref: '#/components/schemas/NewPet'}
components:
  securitySchemes:
    key: {type: apiKey, in: header, name: X-Key}
  schemas:
    NewPet:
      type: object
      required: [name, age]
      properties:
        name: {type: string, minLength: 2, maxLength: 10}
        age: {type: integer, minimum: 0, maximum: 30}
        kind: {type: string, enum: [dog, cat]}
"##;

/// A tiny server that implements `API` correctly.
fn pet_server_response(req: &wiremock::Request) -> ResponseTemplate {
    if req.headers.get("x-key").is_none() {
        return ResponseTemplate::new(401);
    }
    let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
    let ok = v["name"]
        .as_str()
        .is_some_and(|n| (2..=10).contains(&n.len()))
        && v["age"].as_i64().is_some_and(|a| (0..=30).contains(&a))
        && v.get("kind")
            .is_none_or(|k| matches!(k.as_str(), Some("dog" | "cat")));
    if ok {
        ResponseTemplate::new(201).set_body_json(v)
    } else {
        ResponseTemplate::new(422)
    }
}

async fn run_generated(server: &MockServer, strict: bool) -> rigel_engine::RunSummary {
    let spec = Spec::from_text(API, None).unwrap();
    let opts = GenOptions::default();
    let tests = testgen::generate(&spec, &opts);
    assert!(tests.len() >= 8, "{}", tests.len());
    let dir = tempfile::tempdir().unwrap();
    testgen::write(&spec, &tests, &opts, dir.path()).unwrap();
    let c = rigel_model::fs::load_collection(dir.path()).unwrap();
    let mut run = RunOptions {
        base_dir: dir.path().to_owned(),
        ..RunOptions::default()
    };
    run.environment_overrides
        .insert("base_url".into(), server.uri());
    run.environment_overrides
        .insert("api_key".into(), "secret".into());
    if strict {
        run.contract = Some(Arc::new(SpecContract::new(spec)));
    }
    Runner::default().run(&c, &run, |_| {}).await
}

#[tokio::test]
async fn generated_tests_pass_against_a_correct_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/pets"))
        .respond_with(|r: &wiremock::Request| pet_server_response(r))
        .mount(&server)
        .await;
    // Negative cases break the request contract on purpose, so no contract here.
    let sum = run_generated(&server, false).await;
    let failed: Vec<_> = sum
        .results
        .iter()
        .flat_map(|r| {
            r.tests
                .iter()
                .filter(|t| t.status == TestStatus::Failed)
                .map(move |t| (&r.name, t))
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(sum.stats.tests_passed >= 8, "{:?}", sum.stats);
}

#[tokio::test]
async fn generated_tests_fail_against_a_lax_server() {
    // Accepts anything: the validation cases (4xx expected) must fail.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/pets"))
        .respond_with(|r: &wiremock::Request| {
            let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
            ResponseTemplate::new(201).set_body_json(v)
        })
        .mount(&server)
        .await;
    let sum = run_generated(&server, false).await;
    assert!(sum.stats.tests_failed >= 4, "{:?}", sum.stats);
    assert!(sum.stats.tests_passed >= 1);
}
