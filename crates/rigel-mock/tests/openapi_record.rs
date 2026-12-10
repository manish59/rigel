//! Mock from an OpenAPI spec (examples, `Prefer`, request validation) and
//! record mode (wiremock upstream -> saved examples -> mock serves them).

use std::path::Path;
use std::sync::Arc;

use rigel_import::Importer;
use rigel_import::openapi::OpenApiImporter;
use rigel_mock::{Mock, RequestValidator};
use rigel_model::{Auth, Collection, Environment, Variable};
use serde_json::{Value, json};

const SPEC: &str = r##"
openapi: 3.0.3
info: {title: Pets, version: "1"}
servers: [{url: "http://localhost/v1"}]
paths:
  /pets:
    get:
      operationId: listPets
      parameters:
        - {name: limit, in: query, required: true, schema: {type: integer, minimum: 1}}
      responses:
        "404":
          description: none
          content:
            application/json:
              example: {error: no pets}
        "200":
          description: ok
          content:
            application/json:
              examples:
                two: {$ref: "#/components/examples/Two"}
                none: {value: []}
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: "#/components/schemas/Pet"}
      responses:
        "201":
          description: created
          content:
            application/json:
              schema: {$ref: "#/components/schemas/Pet"}
components:
  examples:
    Two: {value: [{id: 1, name: Rex}, {id: 2, name: Tom}]}
  schemas:
    Pet:
      type: object
      required: [name]
      properties:
        id: {type: integer, readOnly: true}
        name: {type: string, minLength: 1}
"##;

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

async fn js(r: reqwest::Response) -> Value {
    serde_json::from_str(&r.text().await.unwrap()).unwrap()
}

fn spec_mock() -> Mock {
    let c = OpenApiImporter.import(SPEC).unwrap().collection;
    Mock::new(&c, Path::new("."))
}

fn validator() -> RequestValidator {
    let spec = rigel_spec::Spec::from_text(SPEC, None).unwrap();
    RequestValidator::new(Arc::new(rigel_spec::contract::SpecContract::new(spec)))
}

#[tokio::test]
async fn serves_spec_examples_with_prefer() {
    let base = serve(spec_mock()).await;
    let c = reqwest::Client::new();
    // The first success example wins over the 404 declared before it.
    let r = c.get(format!("{base}/pets?limit=1")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = js(r).await;
    assert_eq!(v[1]["name"], "Tom");
    // Prefer picks a named example or a status.
    let r = c
        .get(format!("{base}/pets"))
        .header("Prefer", "example=200 none")
        .send()
        .await
        .unwrap();
    assert_eq!(js(r).await, json!([]));
    // The bare key works when only one example has it.
    let r = c
        .get(format!("{base}/pets"))
        .header("Prefer", "example=none")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(js(r).await, json!([]));
    let r = c
        .get(format!("{base}/pets"))
        .header("Prefer", "example=nothing")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "unknown names match nothing");
    let r = c
        .get(format!("{base}/pets"))
        .header("Prefer", "code=404")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(js(r).await["error"], "no pets");
    // Schema-generated body for the POST (readOnly id kept in responses).
    let r = c.post(format!("{base}/pets")).send().await.unwrap();
    assert_eq!(r.status(), 201);
    assert_eq!(js(r).await, json!({"name": "string", "id": 0}));
}

#[tokio::test]
async fn validation_rejects_bad_requests_with_problem_details() {
    let mock = spec_mock().with_validator(validator());
    assert!(mock.validates());
    let base = serve(mock).await;
    let c = reqwest::Client::new();

    // Valid requests pass through to the examples.
    let ok = c.get(format!("{base}/pets?limit=3")).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    let ok = c
        .post(format!("{base}/pets"))
        .header("content-type", "application/json")
        .body(json!({"name": "Rex"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 201);

    // Missing required query parameter.
    let bad = c.get(format!("{base}/pets")).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    assert_eq!(bad.headers()["content-type"], "application/problem+json");
    let p: Value = js(bad).await;
    assert_eq!(p["status"], 400);
    assert_eq!(p["operation"], "GET /pets");
    assert_eq!(p["errors"][0]["name"], "limit");

    // Wrong parameter type and a body that breaks the schema.
    let bad = c.get(format!("{base}/pets?limit=0")).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    let bad = c
        .post(format!("{base}/pets"))
        .header("content-type", "application/json")
        .body(json!({"name": 7}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let p: Value = js(bad).await;
    assert_eq!(p["errors"][0]["in"], "body");
    // Required body missing.
    let bad = c.post(format!("{base}/pets")).send().await.unwrap();
    assert_eq!(bad.status(), 400);

    // Operations the spec does not describe fall through to the normal 404 hint.
    let r = c.get(format!("{base}/nope")).send().await.unwrap();
    assert_eq!(r.status(), 404);
    assert!(js(r).await["near_matches"].is_array());
}

const TOKEN: &str = "tok_live_9f8e7d6c5b4a";

fn upstream_collection(base: &str) -> Collection {
    let mut c = rigel_import::empty_collection("Shop");
    let mut list = rigel_model::Request::new("List users", "GET", "{{base}}/users");
    list.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    let mut create = rigel_model::Request::new("Create user", "POST", "{{base}}/users");
    create.body = rigel_model::Body::Json {
        text: "{\"name\":\"Ann\"}".into(),
    };
    for r in [list, create] {
        c.root
            .items
            .push(rigel_model::Item::Request(rigel_model::RequestItem {
                path: String::new(),
                request: r,
            }));
    }
    c.environments.push(Environment {
        name: "dev".into(),
        color: None,
        variables: vec![
            Variable {
                key: "base".into(),
                value: base.into(),
                enabled: true,
                ..Default::default()
            },
            Variable {
                key: "token".into(),
                value: TOKEN.into(),
                secret: true,
                enabled: true,
                ..Default::default()
            },
        ],
        hosts: Default::default(),
    });
    c
}

#[tokio::test]
async fn record_round_trip_redacts_and_serves_offline() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock as WMock, MockServer, ResponseTemplate};

    let upstream = MockServer::start().await;
    WMock::given(method("GET"))
        .and(path("/users"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .insert_header("set-cookie", "sid=very-secret-session; HttpOnly")
                .insert_header("x-session-token", "abc123abc123")
                .insert_header("x-request-id", "r-1")
                // An echo endpoint leaking the caller's token into the body.
                .set_body_string(format!(
                    "{{\"users\":[{{\"id\":1}}],\"echo\":\"Bearer {TOKEN}\"}}"
                )),
        )
        .mount(&upstream)
        .await;
    WMock::given(method("POST"))
        .and(path("/users"))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("content-type", "application/json")
                .set_body_string("{\"id\":2,\"name\":\"Ann\"}"),
        )
        .mount(&upstream)
        .await;

    // On disk, so request paths are set (as `rigel mock record` loads it).
    let dir = tempfile::tempdir().unwrap();
    let c = upstream_collection(&upstream.uri());
    rigel_model::project::save_collection_in_project(dir.path(), &c).unwrap();
    let mut c = rigel_model::fs::load_collection(dir.path()).unwrap();
    let env = rigel_model::fs::load_environment(&dir.path().join("environments/dev.toml"))
        .map(|mut e| {
            // Secret values are blanked on save; supply it like a secret store would.
            for v in &mut e.variables {
                if v.key == "token" {
                    v.value = TOKEN.into();
                }
            }
            e
        })
        .unwrap();
    let opts = rigel_engine::RunOptions {
        environment: Some(env),
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let out = rigel_mock::record::record(&rigel_engine::Runner::default(), &c, opts).await;
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    assert_eq!(out.recorded.len(), 2);
    let changed = rigel_mock::record::apply(&mut c, &out.recorded);
    assert_eq!(changed.len(), 2);
    for (_, item) in c.flatten() {
        rigel_model::fs::save_request(&dir.path().join(&item.path), &item.request).unwrap();
    }

    // Nothing secret reached the files.
    let mut all = String::new();
    for (_, item) in c.flatten() {
        all.push_str(&std::fs::read_to_string(dir.path().join(&item.path)).unwrap());
    }
    assert!(!all.contains(TOKEN), "{all}");
    assert!(!all.contains("very-secret-session"), "{all}");
    assert!(!all.contains("abc123abc123"), "{all}");
    assert!(!all.to_ascii_lowercase().contains("set-cookie"), "{all}");
    // Volatile headers (`date`, request ids) would replay stale values.
    assert!(!all.contains("x-request-id"), "{all}");
    assert!(!all.to_ascii_lowercase().contains("\"date\""), "{all}");
    assert!(all.contains("content-type"), "{all}");

    // Re-recording replaces, not appends.
    let again = rigel_mock::record::apply(&mut c, &out.recorded);
    assert_eq!(again.len(), 2);
    let list = c
        .flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == "List users")
        .unwrap()
        .1
        .request
        .clone();
    assert_eq!(list.examples.len(), 1);
    assert_eq!(list.examples[0].name, "Recorded 200");

    // Offline: stop the upstream, serve the reloaded collection.
    drop(upstream);
    let reloaded = rigel_model::fs::load_collection(dir.path()).unwrap();
    let base = serve(Mock::new(&reloaded, dir.path())).await;
    let r = reqwest::get(format!("{base}/users")).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("set-cookie").is_none());
    let v: Value = js(r).await;
    assert_eq!(v["users"][0]["id"], 1);
    assert_eq!(v["echo"], "[REDACTED]");
    let r = reqwest::Client::new()
        .post(format!("{base}/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    assert_eq!(js(r).await["name"], "Ann");
}

#[tokio::test]
async fn record_warns_when_upstream_is_down() {
    let dir = tempfile::tempdir().unwrap();
    // Port 9 (discard) on loopback: connection refused, no network.
    let c = upstream_collection("http://127.0.0.1:9");
    rigel_model::project::save_collection_in_project(dir.path(), &c).unwrap();
    let c = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = rigel_engine::RunOptions {
        environment: c.environments.first().cloned(),
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let out = rigel_mock::record::record(&rigel_engine::Runner::default(), &c, opts).await;
    assert!(out.recorded.is_empty());
    assert_eq!(out.warnings.len(), 2, "{:?}", out.warnings);
}
