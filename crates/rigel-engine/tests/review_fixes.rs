//! Regression tests for reviewed defects (reports, loops, secret overrides).

use rigel_engine::{RunOptions, Runner};
use rigel_model::{
    ApiKeyLocation, Auth, Collection, CollectionMeta, Folder, Item, Request, RequestItem, Script,
    ScriptLang, Scripts, Variable,
};
use rigel_script::VarMap;
use wiremock::matchers::{header, method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(auth: Auth, reqs: Vec<Request>) -> Collection {
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "R".into(),
            format: 1,
            description: None,
            auth,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "R".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: reqs
                .into_iter()
                .map(|request| {
                    Item::Request(RequestItem {
                        path: format!("{}.req.toml", request.name),
                        request,
                    })
                })
                .collect(),
        },
        environments: vec![],
    }
}

#[tokio::test]
async fn report_url_omits_query_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("api_key", "s3cr3t"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut r = Request::new("A", "GET", format!("{}/x", server.uri()));
    r.auth = Auth::ApiKey {
        key: "api_key".into(),
        value: "s3cr3t".into(),
        location: ApiKeyLocation::Query,
    };
    let c = collection(Auth::None, vec![r]);
    let summary = Runner::default()
        .run(&c, &RunOptions::default(), |_| {})
        .await;
    assert_eq!(summary.results[0].status, Some(200));
    assert!(!summary.results[0].url.contains("s3cr3t"));
    assert!(summary.results[0].url.ends_with("/x"));
}

#[tokio::test]
async fn set_next_request_loop_fails_visibly() {
    let mut a = Request::new("A", "GET", "http://127.0.0.1:1/");
    a.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.execution.skipRequest(); pm.execution.setNextRequest('A');".into(),
    });
    let c = collection(Auth::None, vec![a]);
    let opts = RunOptions {
        max_steps_per_iteration: 50,
        ..Default::default()
    };
    let summary = Runner::default().run(&c, &opts, |_| {}).await;
    let last = summary.results.last().unwrap();
    assert!(
        last.error
            .as_deref()
            .is_some_and(|e| e.contains("setNextRequest loop exceeded"))
    );
    assert!(!summary.success());
}

#[tokio::test]
async fn environment_overrides_fill_secret_variables() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header("x-key", "from-env"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut r = Request::new("A", "GET", server.uri());
    r.headers = vec![rigel_model::KeyValue::new("X-Key", "{{k}}")];
    let c = collection(Auth::None, vec![r]);
    let opts = RunOptions {
        environment: Some(rigel_model::Environment {
            name: "dev".into(),
            variables: vec![Variable {
                key: "k".into(),
                value: String::new(),
                secret: true,
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        environment_overrides: VarMap::from_iter([("k".to_string(), "from-env".to_string())]),
        ..Default::default()
    };
    let summary = Runner::default().run(&c, &opts, |_| {}).await;
    assert_eq!(summary.results[0].status, Some(200));
}

#[tokio::test]
async fn transport_error_omits_query_credentials() {
    // Port 1 on loopback: connection refused, no network needed.
    let mut r = Request::new("A", "GET", "http://127.0.0.1:1/x");
    r.auth = Auth::ApiKey {
        key: "api_key".into(),
        value: "s3cr3t".into(),
        location: ApiKeyLocation::Query,
    };
    let c = collection(Auth::None, vec![r]);
    let summary = Runner::default()
        .run(&c, &RunOptions::default(), |_| {})
        .await;
    let err = summary.results[0].error.clone().expect("transport error");
    assert!(!err.contains("s3cr3t"), "secret leaked: {err}");
}
