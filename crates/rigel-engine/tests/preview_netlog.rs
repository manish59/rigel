//! Request preview equals what a send transmits, and the network log records
//! every exchange the engine puts on the wire.

use std::path::Path;
use std::sync::Arc;

use rigel_engine::netlog::{self, Collect, NetScope, Source};
use rigel_engine::prepared::{HeaderOrigin, PreviewOptions, SCRIPT_NOTICE, preview_one};
use rigel_engine::{HttpClient, RunOptions, Runner, SendOptions, send_one};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Environment, KeyValue, Request, Script, ScriptLang,
    Scripts, Variable,
};
use rigel_script::Engines;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REQ: &str = "users.req.toml";
const TOKEN: &str = "s3cret-root-token";

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn templated(base: &str) -> Request {
    let mut r = Request::new("Create", "POST", format!("{base}/users"));
    r.params = vec![KeyValue::new("n", "{{$randomInt}}")];
    r.headers = vec![
        KeyValue::new("X-Id", "{{$guid}}"),
        KeyValue::new("X-Env", "{{region}}"),
    ];
    r.body = Body::Json {
        text: r#"{"email":"{{$randomEmail}}","n":{{ random.int(1, 1000000) }},"who":"{{user}}"}"#
            .into(),
    };
    r
}

fn collection(root: &Path, req: &Request, pre: Option<Script>) -> Collection {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            name: "Preview".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts {
                pre_request: pre,
                ..Default::default()
            },
            git: Default::default(),
        },
    )
    .unwrap();
    save_request(&root.join(REQ), req).unwrap();
    rigel_model::fs::load_collection(root).unwrap()
}

fn var(k: &str, v: &str) -> Variable {
    Variable {
        key: k.into(),
        value: v.into(),
        ..Variable::default()
    }
}

fn env() -> Environment {
    let mut token = var("token", TOKEN);
    token.secret = true;
    Environment {
        name: "dev".into(),
        color: None,
        variables: vec![token, var("region", "eu-1"), var("user", "ann")],
        hosts: Default::default(),
    }
}

fn opts(dir: &Path, seed: u64) -> SendOptions {
    SendOptions {
        environment: Some(env()),
        base_dir: dir.to_path_buf(),
        seed: Some(seed),
        ..SendOptions::default()
    }
}

#[tokio::test]
async fn preview_equals_what_send_transmits() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/users"))
        .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"id":1}"#))
        .mount(&server)
        .await;
    let dir = project_dir();
    let req = templated(&server.uri());
    let coll = collection(dir.path(), &req, None);
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let o = opts(dir.path(), 4242);

    let p = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &o,
        PreviewOptions::default(),
    )
    .await;
    assert_eq!(p.error, None);
    assert!(p.template_errors.is_empty(), "{:?}", p.template_errors);
    assert!(p.unresolved.is_empty(), "{:?}", p.unresolved);
    assert!(!p.has_pre_request);

    let sink = Arc::new(Collect::default());
    let out = netlog::scope(
        NetScope::new(Source::Send)
            .with_sink(sink.clone())
            .with_request(REQ, Some(req.clone())),
        send_one(&http, &engines, &coll, REQ, &req, &o),
    )
    .await
    .unwrap();
    assert_eq!(out.response.as_ref().map(|r| r.status), Some(201));

    let got = &server.received_requests().await.unwrap()[0];
    assert_eq!(p.method, got.method.as_str());
    // wiremock rebuilds the host from its own address; compare the rest.
    let purl = url::Url::parse(&p.url).unwrap();
    assert_eq!(purl.path(), got.url.path());
    assert_eq!(purl.query(), got.url.query(), "query params");
    assert_eq!(purl.port(), Some(server.address().port()));
    assert_eq!(&p.body[..], &got.body[..], "body after templates");
    // Every previewed header went out with that exact value.
    for h in &p.headers {
        let sent = got
            .headers
            .get(h.key.as_str())
            .map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(sent.as_deref(), Some(h.value.as_str()), "header {}", h.key);
    }
    // ...and nothing else was sent.
    for (name, _) in got.headers.iter() {
        assert!(
            p.headers
                .iter()
                .any(|h| h.key.eq_ignore_ascii_case(name.as_str())),
            "header {name} was sent but not previewed"
        );
    }
    let auth = p.headers.iter().find(|h| h.key == "Authorization").unwrap();
    assert_eq!(auth.origin, HeaderOrigin::Auth);
    assert!(auth.secret, "inherited bearer token is a secret");
    assert_eq!(auth.value, format!("Bearer {TOKEN}"));
    assert!(p.secrets.iter().any(|s| s == TOKEN));
    assert!(
        p.headers
            .iter()
            .any(|h| h.origin == HeaderOrigin::Client && h.key == "User-Agent")
    );

    // The network log holds the same request as sent.
    let log = sink.take();
    assert_eq!(log.len(), 1);
    let ex = &log[0];
    assert_eq!(ex.key.as_deref(), Some(REQ));
    assert_eq!(ex.source, Source::Send);
    assert_eq!(ex.url, p.url);
    assert_eq!(&ex.request_body.bytes[..], &p.body[..]);
    assert_eq!(ex.status(), Some(201));
    assert_eq!(
        &ex.response.as_ref().unwrap().body.bytes[..],
        br#"{"id":1}"#
    );
    assert!(ex.source_request.is_some());
    assert!(ex.secrets.iter().any(|s| s == TOKEN));
    let names: Vec<String> = ex
        .request_headers
        .iter()
        .map(|h| h.key.to_ascii_lowercase())
        .collect();
    let pnames: Vec<String> = p
        .headers
        .iter()
        .map(|h| h.key.to_ascii_lowercase())
        .collect();
    assert_eq!(names, pnames);
}

#[tokio::test]
async fn a_different_seed_gives_different_values() {
    let dir = project_dir();
    let req = templated("http://127.0.0.1:9");
    let coll = collection(dir.path(), &req, None);
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let a = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), 1),
        PreviewOptions::default(),
    )
    .await;
    let b = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), 1),
        PreviewOptions::default(),
    )
    .await;
    let c = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), 2),
        PreviewOptions::default(),
    )
    .await;
    assert_eq!(a.body, b.body);
    assert_ne!(a.body, c.body);
}

#[tokio::test]
async fn template_errors_have_positions_and_unresolved_names() {
    let dir = project_dir();
    let mut req = Request::new("Bad", "POST", "http://127.0.0.1:9/{{missing_host}}");
    req.body = Body::Json {
        text: "{\n  \"a\": {{ random.int(1, }}\n}".into(),
    };
    let coll = collection(dir.path(), &req, None);
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let p = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), 1),
        PreviewOptions::default(),
    )
    .await;
    let e = &p.template_errors[0];
    assert_eq!(e.field, "body");
    assert_eq!(e.line, Some(2));
    assert!(e.column.is_some_and(|c| c >= 8), "{e:?}");
    assert!(
        p.unresolved
            .iter()
            .any(|u| u.name == "missing_host" && u.field == "url")
    );
}

#[tokio::test]
async fn pre_request_scripts_run_only_when_asked() {
    let dir = project_dir();
    let req = Request::new("S", "GET", "http://127.0.0.1:9/x");
    let coll = collection(
        dir.path(),
        &req,
        js("pm.request.headers.add({ key: 'X-Script', value: 'yes' });"),
    );
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let o = opts(dir.path(), 1);
    let quiet = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &o,
        PreviewOptions::default(),
    )
    .await;
    assert!(quiet.has_pre_request && !quiet.pre_request_ran);
    assert!(quiet.notices.iter().any(|n| n == SCRIPT_NOTICE));
    assert!(!quiet.headers.iter().any(|h| h.key == "X-Script"));
    let ran = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &o,
        PreviewOptions {
            run_pre_request: true,
        },
    )
    .await;
    assert!(ran.pre_request_ran);
    assert!(
        ran.headers
            .iter()
            .any(|h| h.key == "X-Script" && h.value == "yes")
    );
}

#[tokio::test]
async fn protocol_items_preview_their_payload() {
    let dir = project_dir();
    let mut req = Request::of_kind("Q", rigel_model::RequestKind::Db);
    {
        let db = req.db.as_mut().unwrap();
        db.sql = "select * from users where name = $1".into();
        db.params = vec!["{{user}}".into()];
    }
    let coll = collection(dir.path(), &req, None);
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let p = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), 1),
        PreviewOptions::default(),
    )
    .await;
    assert_eq!(p.method, "DB");
    assert_eq!(
        std::str::from_utf8(&p.body).unwrap(),
        "select * from users where name = $1\n\n-- parameters\n-- $1: ann\n"
    );

    // A variable pasted into the SQL text is SQL injection: the preview says so.
    let mut bad = Request::of_kind("Q", rigel_model::RequestKind::Db);
    bad.db.as_mut().unwrap().sql = "select * from users where name = '{{user}}'".into();
    let coll = collection(dir.path(), &bad, None);
    let p = preview_one(
        &http,
        &engines,
        &coll,
        REQ,
        &bad,
        &opts(dir.path(), 1),
        PreviewOptions::default(),
    )
    .await;
    let err = p.error.expect("pasted variables are refused");
    assert!(err.contains("params"), "{err}");
}

#[tokio::test]
async fn runner_script_sends_and_redirects_are_logged() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/old"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/new"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/new"))
        .respond_with(ResponseTemplate::new(200).set_body_string("moved"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/side"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let dir = project_dir();
    let mut req = Request::new("R", "GET", format!("{}/old", server.uri()));
    req.scripts.tests = js(&format!(
        "pm.sendRequest('{}/side', function () {{}});",
        server.uri()
    ));
    let coll = collection(dir.path(), &req, None);
    let sink = Arc::new(Collect::default());
    let runner = Runner::new(HttpClient::default(), Engines::default());
    netlog::scope(
        NetScope::new(Source::Send).with_sink(sink.clone()),
        runner.run(&coll, &RunOptions::default(), |_| {}),
    )
    .await;
    let log = sink.take();
    assert_eq!(log.len(), 2, "{log:#?}");
    // The scope set by the caller wins over the runner's default source.
    assert_eq!(log[0].source, Source::Send);
    assert_eq!(log[0].redirects.len(), 1);
    assert!(log[0].final_url.ends_with("/new"));
    assert_eq!(log[0].status(), Some(200));
    assert_eq!(log[1].source, Source::Script);
    assert_eq!(log[1].status(), Some(204));
    assert!(log[1].key.is_none());

    // Without a caller scope, runs are tagged as runs.
    let sink2 = Arc::new(Collect::default());
    let s2 = sink2.clone();
    netlog::scope(NetScope::new(Source::Runner).with_sink(s2), async {
        runner.run(&coll, &RunOptions::default(), |_| {}).await
    })
    .await;
    assert!(
        sink2
            .take()
            .iter()
            .all(|e| matches!(e.source, Source::Runner | Source::Script))
    );
}

#[tokio::test]
async fn failed_sends_are_logged_with_the_error() {
    let dir = project_dir();
    let req = Request::new("Down", "GET", "http://127.0.0.1:9/nothing");
    let coll = collection(dir.path(), &req, None);
    let sink = Arc::new(Collect::default());
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());
    let _ = netlog::scope(
        NetScope::new(Source::Send).with_sink(sink.clone()),
        send_one(&http, &engines, &coll, REQ, &req, &opts(dir.path(), 1)),
    )
    .await;
    let log = sink.take();
    assert_eq!(log.len(), 1);
    assert!(log[0].error.is_some());
    assert!(log[0].response.is_none());
    assert!(log[0].failed());
}

#[test]
fn sampler_keeps_failures_and_the_first_few() {
    let s = netlog::Sampler::new(2);
    assert!(s.admit(false));
    assert!(s.admit(false));
    assert!(!s.admit(false));
    assert!(s.admit(true));
    assert!(!s.admit(false));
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
