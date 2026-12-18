//! "Get new access token" (desktop Auth panel) and Send share one token
//! cache: the token is fetched with the variables Send resolves, stored per
//! collection, used by the next send and refreshed with its refresh token.
//! Parallel sends with no token fetch once.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rigel_engine::auth::oauth2::{self, NEEDS_LOGIN, oauth2_flow};
use rigel_engine::auth::{AuthContext, TokenCache, TokenKind};
use rigel_engine::prepared::fetch_oauth2_token;
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest, SendOptions, send_one};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, Collection, CollectionMeta, Environment, OAuth2Auth, OAuth2Grant, Request, Scripts,
    Variable,
};
use rigel_script::Engines;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

const REQ: &str = "me.req.toml";

fn token_json(tok: &str, refresh: Option<&str>) -> ResponseTemplate {
    let mut v =
        serde_json::json!({"access_token": tok, "token_type": "Bearer", "expires_in": 3600});
    if let Some(r) = refresh {
        v["refresh_token"] = r.into();
    }
    ResponseTemplate::new(200).set_body_json(v)
}

/// Authorization endpoint that approves at once (like the test API server).
struct AutoApprove;

impl Respond for AutoApprove {
    fn respond(&self, req: &wiremock::Request) -> ResponseTemplate {
        let q: std::collections::HashMap<_, _> = req.url.query_pairs().into_owned().collect();
        let loc = format!("{}?code=thecode&state={}", q["redirect_uri"], q["state"]);
        ResponseTemplate::new(302).insert_header("Location", loc.as_str())
    }
}

/// A "browser" that follows the authorization redirect to the loopback listener.
fn install_browser() {
    oauth2_flow::set_browser_opener(Some(Arc::new(|url: &str| {
        let url = url.to_owned();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let Ok(resp) = client.get(&url).send().await else {
                return;
            };
            if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                let _ = client.get(loc).send().await;
            }
        });
        Ok(())
    })));
}

/// A collection whose root auth is OAuth 2.0 with `{{base}}` URLs and a
/// `{{client}}` id, plus one request that inherits it.
fn collection(root: &Path, grant: OAuth2Grant) -> (Collection, Request) {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "OAuth".into(),
            format: 1,
            description: None,
            auth: Auth::OAuth2(Box::new(OAuth2Auth {
                grant,
                token_url: "{{base}}/token".into(),
                auth_url: Some("{{base}}/authorize".into()),
                client_id: "{{client}}".into(),
                client_secret: "secret".into(),
                scope: Some("read".into()),
                ..Default::default()
            })),
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let req = Request::new("me", "GET", "{{base}}/me");
    save_request(&root.join(REQ), &req).unwrap();
    let c = rigel_model::fs::load_collection(root).unwrap();
    (c, req)
}

fn var(k: &str, v: &str) -> Variable {
    Variable {
        key: k.into(),
        value: v.into(),
        enabled: true,
        ..Variable::default()
    }
}

fn opts(root: &Path, base: &str, tokens: &Arc<TokenCache>, interactive: bool) -> SendOptions {
    SendOptions {
        environment: Some(Environment {
            name: "local".into(),
            color: None,
            variables: vec![var("base", base), var("client", "web-app")],
            hosts: Default::default(),
        }),
        base_dir: root.to_path_buf(),
        tokens: Some(tokens.clone()),
        interactive,
        ..SendOptions::default()
    }
}

#[tokio::test]
async fn get_token_resolves_vars_send_uses_it_then_refreshes() {
    install_browser();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/authorize"))
        .respond_with(AutoApprove)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(header("authorization", "Basic d2ViLWFwcDpzZWNyZXQ="))
        .respond_with(token_json("code-tok", Some("rt-1")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=rt-1"))
        .respond_with(token_json("refreshed-tok", None))
        .expect(1)
        .mount(&server)
        .await;
    for tok in ["code-tok", "refreshed-tok"] {
        Mock::given(method("GET"))
            .and(path("/me"))
            .and(header("authorization", format!("Bearer {tok}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string(tok))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/me"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(10)
        .mount(&server)
        .await;

    let dir = project_dir();
    let (coll, req) = collection(dir.path(), OAuth2Grant::AuthorizationCode);
    let tokens = Arc::new(TokenCache::default());
    let http = HttpClient::default();
    let engines = Arc::new(Engines::default());

    // Send before any token: a clear "needs a login" error, nothing fetched.
    let first = send_one(
        &http,
        &engines,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), &server.uri(), &tokens, false),
    )
    .await
    .unwrap();
    let err = first.result.error.unwrap_or_default();
    assert!(err.contains(NEEDS_LOGIN), "{err}");

    // Get new token: resolves {{base}} and {{client}} like Send, logs in.
    let got = fetch_oauth2_token(
        &http,
        &coll,
        REQ,
        &req,
        &opts(dir.path(), &server.uri(), &tokens, true),
    )
    .await
    .unwrap();
    assert_eq!(got.access_token, "code-tok");
    assert!(got.has_refresh_token);
    assert!(got.expires_in.is_some());
    assert!(!format!("{got:?}").contains("code-tok"), "Debug masks it");

    // A non-interactive send uses the cached token.
    let send = || async {
        send_one(
            &http,
            &engines,
            &coll,
            REQ,
            &req,
            &opts(dir.path(), &server.uri(), &tokens, false),
        )
        .await
        .unwrap()
    };
    let out = send().await;
    assert_eq!(out.result.status, Some(200), "{:?}", out.result.error);
    assert_eq!(&out.response.unwrap().body[..], b"code-tok");

    // The token manager lists it under this collection.
    let rows = tokens.entries();
    let access = rows.iter().find(|r| r.kind == TokenKind::Access).unwrap();
    assert_eq!(
        access.scope,
        rigel_engine::auth::token_scope(dir.path()),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.kind == TokenKind::Refresh));

    // Expired: the next send refreshes with the refresh token, no browser.
    tokens.expire_access(&access.base);
    let out = send().await;
    assert_eq!(out.result.status, Some(200), "{:?}", out.result.error);
    assert_eq!(&out.response.unwrap().body[..], b"refreshed-tok");
}

#[tokio::test]
async fn client_credentials_get_token_then_send_fetches_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(token_json("cc-tok", None))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", "Bearer cc-tok"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let dir = project_dir();
    let (coll, req) = collection(dir.path(), OAuth2Grant::ClientCredentials);
    let tokens = Arc::new(TokenCache::default());
    let http = HttpClient::default();
    let o = opts(dir.path(), &server.uri(), &tokens, false);
    let got = fetch_oauth2_token(&http, &coll, REQ, &req, &o)
        .await
        .unwrap();
    assert_eq!(got.access_token, "cc-tok");
    let out = send_one(&http, &Arc::new(Engines::default()), &coll, REQ, &req, &o)
        .await
        .unwrap();
    assert_eq!(out.result.status, Some(200), "{:?}", out.result.error);
}

#[tokio::test]
async fn get_token_on_a_non_oauth_request_says_so() {
    let dir = project_dir();
    let (coll, mut req) = collection(dir.path(), OAuth2Grant::ClientCredentials);
    req.auth = Auth::None;
    let tokens = Arc::new(TokenCache::default());
    let err = fetch_oauth2_token(
        &HttpClient::default(),
        &coll,
        REQ,
        &req,
        &opts(dir.path(), "http://127.0.0.1:9", &tokens, false),
    )
    .await
    .unwrap_err();
    assert!(err.contains("does not use OAuth 2.0"), "{err}");
}

fn blank() -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: "http://example.invalid/".into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

fn cc(server: &MockServer) -> OAuth2Auth {
    OAuth2Auth {
        token_url: format!("{}/token", server.uri()),
        client_id: "id".into(),
        client_secret: "secret".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn parallel_sends_with_no_token_fetch_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_json("one", None).set_delay(Duration::from_millis(150)))
        .expect(1)
        .mount(&server)
        .await;
    let c = cc(&server);
    let tokens = TokenCache::default();
    let http = HttpClient::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "/work/a",
        guard: None,
    };
    let runs = (0..8).map(|_| async {
        let mut req = blank();
        oauth2::apply(&c, &mut req, &ctx).await.unwrap();
        req.headers[0].value.clone()
    });
    let got = futures_util::future::join_all(runs).await;
    assert!(got.iter().all(|h| h == "Bearer one"), "{got:?}");
}

#[tokio::test]
async fn tokens_do_not_cross_collections() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_json("t", None))
        .expect(2)
        .mount(&server)
        .await;
    let c = cc(&server);
    let tokens = TokenCache::default();
    let http = HttpClient::default();
    for scope in ["/work/a", "/work/b", "/work/a"] {
        let ctx = AuthContext {
            http: &http,
            tokens: &tokens,
            interactive: false,
            scope,
            guard: None,
        };
        oauth2::apply(&c, &mut blank(), &ctx).await.unwrap();
    }
    let scopes: Vec<String> = tokens
        .entries()
        .into_iter()
        .filter(|e| e.kind == TokenKind::Access)
        .map(|e| e.scope)
        .collect();
    assert_eq!(scopes, ["/work/a", "/work/b"]);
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
