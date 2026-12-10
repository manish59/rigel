//! End-to-end: collection on disk → runner → local mock server.

use std::path::Path;

use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_folder_meta, save_request};
use rigel_model::{
    Auth, Body, CollectionMeta, Environment, FolderMeta, KeyValue, Request, Script, ScriptLang,
    Scripts, Variable,
};
use rigel_script::{TestStatus, VarMap};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn write_collection(root: &Path) {
    save_collection_meta(
        root,
        &CollectionMeta { network: Default::default(),
            git: Default::default(),
            name: "E2E".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer { token: "{{token}}".into() },
            scripts: Scripts {
                pre_request: js("pm.collectionVariables.set('calls', Number(pm.collectionVariables.get('calls') || 0) + 1);"),
                tests: js("pm.test('no server error', () => pm.expect(pm.response.code).to.be.below(500));"),
                ..Default::default()
            },
        },
    )
    .unwrap();

    let mut login = Request::new("Login", "POST", "{{api}}/login");
    login.seq = 1;
    login.auth = Auth::None;
    login.body = Body::Json {
        text: r#"{"user": "{{user}}"}"#.into(),
    };
    login.scripts.tests = js(r#"
        pm.test("logged in", () => pm.response.to.have.status(200));
        pm.environment.set("token", pm.response.json().token);
    "#);
    save_request(&root.join("auth/login.req.toml"), &login).unwrap();
    save_folder_meta(
        &root.join("auth"),
        &FolderMeta {
            name: Some("Auth".into()),
            seq: 1,
            ..Default::default()
        },
    )
    .unwrap();

    let mut me = Request::new("Get me", "GET", "{{api}}/me");
    me.seq = 1;
    me.params = vec![KeyValue::new("verbose", "1")];
    me.scripts.pre_request = js(
        r#"pm.request.headers.add({ key: "X-Request-Id", value: "req-" + pm.info.iteration });"#,
    );
    me.scripts.tests = js(r#"
        pm.test("is user", () => pm.expect(pm.response.json()).to.have.property("name", pm.iterationData.get("user")));
        pm.test("deliberately fails on iteration 1", () => pm.expect(pm.info.iteration).to.equal(0));
    "#);
    save_request(&root.join("users/me.req.toml"), &me).unwrap();
    save_folder_meta(
        &root.join("users"),
        &FolderMeta {
            name: Some("Users".into()),
            seq: 2,
            ..Default::default()
        },
    )
    .unwrap();

    let mut skipped = Request::new("Skipped", "GET", "{{api}}/never");
    skipped.seq = 2;
    skipped.scripts.pre_request = js("pm.execution.skipRequest();");
    save_request(&root.join("users/skipped.req.toml"), &skipped).unwrap();
}

#[tokio::test]
async fn runs_collection_end_to_end() {
    let server = MockServer::start().await;
    for user in ["ada", "grace"] {
        Mock::given(method("POST"))
            .and(path("/api/login"))
            .and(body_json(serde_json::json!({ "user": user })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "token": format!("tok-{user}") })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/me"))
            .and(query_param("verbose", "1"))
            .and(header(
                "authorization",
                format!("Bearer tok-{user}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "name": user })),
            )
            .mount(&server)
            .await;
    }

    let dir = project_dir();
    write_collection(dir.path());
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();

    let row = |u: &str| VarMap::from_iter([("user".to_string(), u.to_string())]);
    let opts = RunOptions {
        environment: Some(Environment {
            color: Default::default(),
            name: "test".into(),
            variables: vec![
                Variable {
                    key: "base".into(),
                    value: server.uri(),
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    key: "api".into(),
                    value: "{{base}}/api".into(),
                    enabled: true,
                    ..Default::default()
                },
            ],
            hosts: Default::default(),
        }),
        data: vec![row("ada"), row("grace")],
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };

    let mut streamed = 0;
    let summary = Runner::default()
        .run(&collection, &opts, |_| streamed += 1)
        .await;

    assert_eq!(streamed, 6);
    assert_eq!(summary.stats.iterations, 2);
    assert_eq!(summary.stats.requests, 6);
    assert_eq!(summary.stats.requests_skipped, 2);
    assert_eq!(summary.stats.requests_failed, 0, "{:#?}", summary.results);
    // per iteration: login (2 tests) + me (3 tests); one deliberate failure in iteration 1
    assert_eq!(summary.stats.tests_passed, 9, "{:#?}", summary.results);
    assert_eq!(summary.stats.tests_failed, 1);
    assert!(!summary.success());

    let me = &summary.results[1];
    assert_eq!(me.folders, vec!["Users"]);
    assert_eq!(me.status, Some(200));
    assert!(me.url.ends_with("/api/me?verbose=1"));
    // `pm.collectionVariables.set` writes a run value; the collection pre-request runs for
    // all 3 requests × 2 iterations.
    assert_eq!(summary.variables.local["calls"], "6");
    assert_eq!(summary.variables.environment["token"], "tok-grace");

    let failing = summary
        .results
        .iter()
        .flat_map(|r| &r.tests)
        .find(|t| t.status == TestStatus::Failed)
        .unwrap();
    assert_eq!(failing.error.as_deref(), Some("expected 1 to equal 0"));
}

#[tokio::test]
async fn set_next_request_and_transport_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let dir = project_dir();
    let root = dir.path();
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Flow".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let mut a = Request::new("A", "GET", format!("{}/a", server.uri()));
    a.seq = 1;
    a.scripts.tests = js("postman.setNextRequest('C');");
    let mut b = Request::new("B", "GET", format!("{}/b", server.uri()));
    b.seq = 2;
    let mut c = Request::new("C", "GET", "http://127.0.0.1:1/unreachable");
    c.seq = 3;
    save_request(&root.join("a.req.toml"), &a).unwrap();
    save_request(&root.join("b.req.toml"), &b).unwrap();
    save_request(&root.join("c.req.toml"), &c).unwrap();

    let collection = rigel_model::fs::load_collection(root).unwrap();
    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                base_dir: root.to_owned(),
                ..Default::default()
            },
            |_| {},
        )
        .await;
    let names: Vec<_> = summary.results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["A", "C"]);
    assert!(summary.results[1].error.is_some());
    assert_eq!(summary.stats.requests_failed, 1);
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
