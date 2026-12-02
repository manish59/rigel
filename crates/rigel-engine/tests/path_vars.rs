//! `:name` path variables and disabled auto-generated headers.

use rigel_engine::http::substitute_path_vars;
use rigel_engine::{RunOptions, Runner};
use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Folder, Item, KeyValue, Request, RequestItem, Scripts,
};
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, Request as WmRequest, ResponseTemplate};

fn one(request: Request) -> Collection {
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "P".into(),
            format: 1,
            description: None,
            variables: vec![],
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "P".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: vec![Item::Request(RequestItem {
                path: "a.req.toml".into(),
                request,
            })],
        },
        environments: vec![],
    }
}

#[test]
fn substitutes_only_matching_path_segments() {
    let vars = vec![KeyValue::new("id", "a b/c"), KeyValue::new("org", "acme")];
    let id = |s: &str| s.to_owned();
    assert_eq!(
        substitute_path_vars("http://h:8080/orgs/:org/users/:id?x=:id#:id", &vars, &id),
        "http://h:8080/orgs/acme/users/a%20b%2Fc?x=:id#:id"
    );
    // Unknown names, empty names and partial segments stay literal.
    assert_eq!(
        substitute_path_vars("http://h/:missing/:/v:id", &vars, &id),
        "http://h/:missing/:/v:id"
    );
    // Disabled variables are ignored.
    let mut off = KeyValue::new("id", "7");
    off.enabled = false;
    assert_eq!(
        substitute_path_vars("http://h/u/:id", &[off], &id),
        "http://h/u/:id"
    );
}

#[tokio::test]
async fn runner_sends_substituted_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/42"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut r = Request::new("A", "GET", format!("{}/users/:id", server.uri()));
    r.path_vars = vec![KeyValue::new("id", "42")];
    let s = Runner::default()
        .run(&one(r), &RunOptions::default(), |_| {})
        .await;
    assert_eq!(s.results[0].status, Some(200));
}

#[tokio::test]
async fn disabled_auto_header_is_not_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header_exists("content-type"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut r = Request::new("A", "POST", format!("{}/x", server.uri()));
    r.body = Body::Json { text: "{}".into() };
    r.settings.disabled_auto_headers = vec!["content-type".into()];
    let s = Runner::default()
        .run(&one(r), &RunOptions::default(), |_| {})
        .await;
    assert_eq!(s.results[0].status, Some(200));
    let got: Vec<WmRequest> = server.received_requests().await.unwrap_or_default();
    assert!(got[0].headers.get("content-type").is_none());
}
