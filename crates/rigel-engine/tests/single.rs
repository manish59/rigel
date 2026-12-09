//! `send_one`: scripts, inherited auth, visualizer, and parity with the runner.

use std::path::Path;
use std::sync::Arc;

use rigel_engine::{HttpClient, RunOptions, Runner, SendOptions, send_one};
use rigel_model::fs::{save_collection_meta, save_folder_meta, save_request};
use rigel_model::{
    Auth, Collection, CollectionMeta, FolderMeta, Request, Script, ScriptLang, Scripts,
};
use rigel_script::{Engines, TestStatus};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REQ_PATH: &str = "api/get.req.toml";

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn request(base: &str) -> Request {
    let mut r = Request::new("Get", "GET", format!("{base}/thing"));
    r.scripts.pre_request = js(r#"pm.request.headers.add({ key: "X-Pre", value: "1" });"#);
    r.scripts.tests = js(r#"
        pm.test("ok", () => pm.response.to.have.status(200));
        pm.environment.set("seen", pm.response.json().name);
        pm.visualizer.set("<b>{{name}}</b>", { name: pm.response.json().name });
    "#);
    r
}

fn write_collection(root: &Path, base: &str) -> Collection {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            name: "Single".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "root-token".into(),
            },
            scripts: Scripts {
                pre_request: js("pm.request.headers.add({ key: 'X-Root', value: 'r' });"),
                tests: None,
                ..Default::default()
            },
            git: Default::default(),
        },
    )
    .unwrap();
    save_folder_meta(
        &root.join("api"),
        &FolderMeta {
            name: Some("Api".into()),
            auth: Auth::Bearer {
                token: "folder-token".into(),
            },
            ..Default::default()
        },
    )
    .unwrap();
    save_request(&root.join(REQ_PATH), &request(base)).unwrap();
    rigel_model::fs::load_collection(root).unwrap()
}

async fn mount(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/thing"))
        .and(header("authorization", "Bearer folder-token"))
        .and(header("x-pre", "1"))
        .and(header("x-root", "r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "ada"})))
        .mount(server)
        .await;
}

fn engines() -> Arc<Engines> {
    Arc::new(Engines::default())
}

#[tokio::test]
async fn send_one_runs_scripts_inherits_folder_auth_and_returns_visualizer() {
    let server = MockServer::start().await;
    mount(&server).await;
    let dir = project_dir();
    let collection = write_collection(dir.path(), &server.uri());
    let req = request(&server.uri());

    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &req,
        &SendOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(out.result.error, None, "{:#?}", out.result);
    let resp = out.response.unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.size, resp.body.len() as u64);
    assert_eq!(out.result.tests.len(), 1);
    assert_eq!(out.result.tests[0].status, TestStatus::Passed);
    let viz = out.visualizer.unwrap();
    assert_eq!(viz.template, "<b>{{name}}</b>");
    assert_eq!(viz.data["name"], "ada");
    assert_eq!(out.variables.environment.get("seen").unwrap(), "ada");
}

#[tokio::test]
async fn unsaved_draft_inherits_from_its_folder_chain() {
    let server = MockServer::start().await;
    mount(&server).await;
    let dir = project_dir();
    let collection = write_collection(dir.path(), &server.uri());
    // Edited draft at a path that is not on disk (yet).
    let mut draft = request(&server.uri());
    draft.name = "Draft".into();

    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        "api/draft.req.toml",
        &draft,
        &SendOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.result.error, None);
    assert_eq!(out.response.unwrap().status, 200);
    assert_eq!(out.result.folders, vec!["Api".to_owned()]);
}

#[tokio::test]
async fn run_scripts_false_skips_scripts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/thing"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let dir = project_dir();
    let collection = write_collection(dir.path(), &server.uri());
    let req = request(&server.uri());

    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &req,
        &SendOptions {
            run_scripts: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(out.result.tests.is_empty());
    assert!(out.visualizer.is_none());
    let seen = server.received_requests().await.unwrap();
    assert!(seen[0].headers.get("x-pre").is_none());
    assert_eq!(
        seen[0].headers.get("authorization").unwrap(),
        "Bearer folder-token"
    );
}

#[tokio::test]
async fn transport_error_is_reported_in_result() {
    let dir = project_dir();
    let collection = write_collection(dir.path(), "http://127.0.0.1:1");
    let mut req = request("http://127.0.0.1:1");
    req.scripts = Scripts::default();
    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &req,
        &SendOptions::default(),
    )
    .await
    .unwrap();
    assert!(out.response.is_none());
    assert!(out.result.error.is_some());
}

#[tokio::test]
async fn runner_and_send_one_agree() {
    let server = MockServer::start().await;
    mount(&server).await;
    let dir = project_dir();
    let collection = write_collection(dir.path(), &server.uri());
    let req = request(&server.uri());

    let one = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &req,
        &SendOptions::default(),
    )
    .await
    .unwrap();
    let summary = Runner::default()
        .run(&collection, &RunOptions::default(), |_| {})
        .await;
    assert_eq!(summary.results.len(), 1);
    let r = &summary.results[0];
    let s = &one.result;
    assert_eq!(r.status, s.status);
    assert_eq!(r.url, s.url);
    assert_eq!(r.method, s.method);
    assert_eq!(r.folders, s.folders);
    assert_eq!(r.tests, s.tests);
    assert_eq!(r.console, s.console);
    assert_eq!(r.error, s.error);
    assert_eq!(r.visualizer, s.visualizer);
    assert!(r.visualizer.is_some());
    assert_eq!(summary.variables, one.variables);
}

#[tokio::test]
async fn json_summary_includes_visualizer() {
    let server = MockServer::start().await;
    mount(&server).await;
    let dir = project_dir();
    let collection = write_collection(dir.path(), &server.uri());
    let summary = Runner::default()
        .run(&collection, &RunOptions::default(), |_| {})
        .await;
    let v = serde_json::to_value(&summary).unwrap();
    assert_eq!(v["results"][0]["visualizer"]["data"]["name"], "ada");
}

#[tokio::test]
async fn console_lines_name_their_script_and_the_sent_request_is_kept() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/old"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/new"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/new"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .mount(&server)
        .await;
    let dir = project_dir();
    let mut collection = write_collection(dir.path(), &server.uri());
    collection.root.scripts.pre_request = js("console.log('from collection');");
    let mut req = Request::new("Post", "POST", format!("{}/old", server.uri()));
    req.body = rigel_model::Body::Json {
        text: r#"{"a":1}"#.into(),
    };
    req.scripts.pre_request = js("console.log('from request');");
    req.scripts.tests = js("console.warn('checked');");

    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &req,
        &SendOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.result.error, None, "{:#?}", out.result);
    let tagged: Vec<(&str, Option<&str>)> = out
        .result
        .console
        .iter()
        .map(|l| (l.message.as_str(), l.source.as_deref()))
        .collect();
    assert_eq!(
        tagged,
        [
            ("from collection", Some("collection pre-request")),
            ("from request", Some("request pre-request")),
            ("checked", Some("request tests")),
        ]
    );
    // The final hop of the 307 redirect, with the folder's auth and the body.
    let sent = out.runtime.sent.unwrap();
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.url, format!("{}/new", server.uri()));
    assert!(
        sent.headers.iter().any(
            |h| h.key.eq_ignore_ascii_case("authorization") && h.value == "Bearer folder-token"
        )
    );
    assert!(matches!(&sent.body, rigel_engine::PreparedBody::Bytes(b) if &b[..] == br#"{"a":1}"#));

    // A folder script's error names the folder.
    let mut collection = write_collection(dir.path(), &server.uri());
    for item in &mut collection.root.items {
        if let rigel_model::Item::Folder(f) = item {
            f.scripts.pre_request = js("throw new Error('boom');");
        }
    }
    let out = send_one(
        &HttpClient::default(),
        &engines(),
        &collection,
        REQ_PATH,
        &Request::new("x", "GET", format!("{}/new", server.uri())),
        &SendOptions::default(),
    )
    .await
    .unwrap();
    let err = out.result.error.unwrap();
    assert!(
        err.starts_with("pre-request script (folder \"Api\"): "),
        "{err}"
    );
    assert!(out.runtime.sent.is_none());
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
