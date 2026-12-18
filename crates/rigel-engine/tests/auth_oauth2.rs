//! OAuth 2.0 against a local mock token endpoint.

use base64::Engine as _;
use rigel_engine::auth::oauth2;
use rigel_engine::auth::{AuthContext, AuthError, TokenCache};
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest, RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, Request, Scripts,
    Variable,
};
use rigel_script::Header;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn cfg(server: &MockServer) -> OAuth2Auth {
    OAuth2Auth {
        token_url: format!("{}/token", server.uri()),
        client_id: "my id".into(),
        client_secret: "s3cr:et".into(),
        ..Default::default()
    }
}

fn blank() -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: "http://example.invalid/".into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

fn token_json(tok: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(
        serde_json::json!({"access_token": tok, "token_type": "Bearer", "expires_in": 3600}),
    )
}

fn json_resp(v: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(v)
}

fn auth_of(req: &PreparedRequest) -> Option<&str> {
    req.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("authorization"))
        .map(|h| h.value.as_str())
}

async fn run(
    c: &OAuth2Auth,
    req: &mut PreparedRequest,
    tokens: &TokenCache,
) -> Result<(), AuthError> {
    let http = HttpClient::default();
    oauth2::apply(
        c,
        req,
        &AuthContext {
            http: &http,
            tokens,
            interactive: false,
            scope: "",
            guard: None,
        },
    )
    .await
}

#[tokio::test]
async fn client_credentials_basic_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_json("tok"))
        .expect(1)
        .mount(&server)
        .await;
    let mut c = cfg(&server);
    c.scope = Some("read write".into());
    c.audience = Some("api".into());
    let mut req = blank();
    run(&c, &mut req, &TokenCache::default()).await.unwrap();
    assert_eq!(auth_of(&req), Some("Bearer tok"));

    let got = server.received_requests().await.unwrap();
    let r = &got[0];
    let expect = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("my+id:s3cr%3Aet")
    );
    assert_eq!(
        r.headers.get("authorization").unwrap().to_str().unwrap(),
        expect
    );
    assert_eq!(
        r.headers.get("content-type").unwrap().to_str().unwrap(),
        "application/x-www-form-urlencoded"
    );
    let body = String::from_utf8(r.body.clone()).unwrap();
    assert_eq!(
        body,
        "grant_type=client_credentials&scope=read+write&audience=api"
    );
}

#[tokio::test]
async fn client_credentials_body_auth() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_json("tok"))
        .mount(&server)
        .await;
    let mut c = cfg(&server);
    c.client_auth = OAuth2ClientAuth::Body;
    run(&c, &mut blank(), &TokenCache::default()).await.unwrap();
    let got = server.received_requests().await.unwrap();
    assert!(got[0].headers.get("authorization").is_none());
    let body = String::from_utf8(got[0].body.clone()).unwrap();
    assert!(body.contains("client_id=my+id"), "{body}");
    assert!(body.contains("client_secret=s3cr%3Aet"), "{body}");

    let mut c2 = c.clone();
    c2.client_secret = String::new();
    run(&c2, &mut blank(), &TokenCache::default())
        .await
        .unwrap();
    let got = server.received_requests().await.unwrap();
    let body = String::from_utf8(got[1].body.clone()).unwrap();
    assert!(!body.contains("client_secret"), "{body}");
}

#[tokio::test]
async fn password_grant() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_json("tok"))
        .mount(&server)
        .await;
    let mut c = cfg(&server);
    c.grant = OAuth2Grant::Password;
    let tokens = TokenCache::default();
    let err = run(&c, &mut blank(), &tokens).await.unwrap_err();
    assert!(matches!(err, AuthError::Config(_)), "{err:?}");
    c.password = Some("pw".into());
    assert!(matches!(
        run(&c, &mut blank(), &tokens).await.unwrap_err(),
        AuthError::Config(_)
    ));
    c.username = Some("ann".into());
    let mut req = blank();
    run(&c, &mut req, &tokens).await.unwrap();
    assert_eq!(auth_of(&req), Some("Bearer tok"));
    let got = server.received_requests().await.unwrap();
    assert_eq!(got.len(), 1);
    let body = String::from_utf8(got[0].body.clone()).unwrap();
    assert_eq!(body, "grant_type=password&username=ann&password=pw");
}

#[tokio::test]
async fn empty_token_url_is_config_error() {
    let c = OAuth2Auth::default();
    let err = run(&c, &mut blank(), &TokenCache::default())
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::Config(_)));
}

#[tokio::test]
async fn caches_tokens_per_scope() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_json("tok"))
        .expect(2)
        .mount(&server)
        .await;
    let tokens = TokenCache::default();
    let mut c = cfg(&server);
    run(&c, &mut blank(), &tokens).await.unwrap();
    run(&c, &mut blank(), &tokens).await.unwrap();
    c.scope = Some("other".into());
    run(&c, &mut blank(), &tokens).await.unwrap();
    run(&c, &mut blank(), &tokens).await.unwrap();
}

#[tokio::test]
async fn short_lived_tokens_are_refetched() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(json_resp(
            serde_json::json!({"access_token": "tok", "expires_in": 20}),
        ))
        .expect(2)
        .mount(&server)
        .await;
    let tokens = TokenCache::default();
    let c = cfg(&server);
    run(&c, &mut blank(), &tokens).await.unwrap();
    run(&c, &mut blank(), &tokens).await.unwrap();
}

#[tokio::test]
async fn no_expires_in_never_expires() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(json_resp(serde_json::json!({"access_token": "tok"})))
        .expect(1)
        .mount(&server)
        .await;
    let tokens = TokenCache::default();
    let c = cfg(&server);
    run(&c, &mut blank(), &tokens).await.unwrap();
    run(&c, &mut blank(), &tokens).await.unwrap();
}

#[tokio::test]
async fn error_mapping() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            serde_json::json!({"error": "invalid_client", "error_description": "bad"}),
        ))
        .mount(&server)
        .await;
    let c = cfg(&server);
    let AuthError::Token(msg) = run(&c, &mut blank(), &TokenCache::default())
        .await
        .unwrap_err()
    else {
        panic!("expected Token error");
    };
    assert!(
        msg.contains("400") && msg.contains("invalid_client") && msg.contains("bad"),
        "{msg}"
    );
    assert!(!msg.contains("s3cr"), "{msg}");
}

#[tokio::test]
async fn bad_success_bodies_and_token_types() {
    for (body, needle) in [
        (serde_json::json!("not an object"), "access_token"),
        (serde_json::json!({"nope": 1}), "access_token"),
        (
            serde_json::json!({"access_token": "t", "token_type": "DPoP"}),
            "unsupported token_type",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(json_resp(body))
            .mount(&server)
            .await;
        let err = run(&cfg(&server), &mut blank(), &TokenCache::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AuthError::Token(m) if m.contains(needle)),
            "{err:?}"
        );
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>hi</html>"))
        .mount(&server)
        .await;
    let err = run(&cfg(&server), &mut blank(), &TokenCache::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, AuthError::Token(m) if m.contains("not JSON")),
        "{err:?}"
    );
}

#[tokio::test]
async fn mislabelled_token_type_still_bearer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(json_resp(
            serde_json::json!({"access_token": "tok", "token_type": "Token"}),
        ))
        .mount(&server)
        .await;
    let mut req = blank();
    run(&cfg(&server), &mut req, &TokenCache::default())
        .await
        .unwrap();
    assert_eq!(auth_of(&req), Some("Bearer tok"));
}

#[tokio::test]
async fn existing_authorization_untouched() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_json("tok"))
        .expect(0)
        .mount(&server)
        .await;
    let mut req = blank();
    req.headers.push(Header {
        key: "authorization".into(),
        value: "Custom x".into(),
    });
    run(&cfg(&server), &mut req, &TokenCache::default())
        .await
        .unwrap();
    assert_eq!(req.headers.len(), 1);
    assert_eq!(auth_of(&req), Some("Custom x"));
}

#[tokio::test]
async fn challenge_refreshes_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_json("tok-new"))
        .expect(1)
        .mount(&server)
        .await;
    let tokens = TokenCache::default();
    let http = HttpClient::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard: None,
    };
    let c = cfg(&server);
    // The key ends with a hash of the secret material (client_secret, password, refresh_token).
    let secrets = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for part in ["s3cr:et", "", ""] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        hex::encode(&h.finalize()[..8])
    };
    let key = [
        c.token_url.as_str(),
        "my id",
        "client_credentials",
        "",
        "",
        "",
        secrets.as_str(),
    ]
    .join("\n");
    tokens.put(key.clone(), "tok-old", None);
    tokens.put(format!("{key}#last"), "tok-old", None);
    let mut req = blank();
    req.headers.push(Header {
        key: "Authorization".into(),
        value: "Bearer tok-old".into(),
    });
    let retry = oauth2::challenge(&c, &req, &ctx).await.unwrap().unwrap();
    assert_eq!(auth_of(&retry), Some("Bearer tok-new"));
    assert_eq!(retry.headers.len(), 1);
    assert_eq!(tokens.get(&key).as_deref(), Some("tok-new"));

    let mut foreign = blank();
    foreign.headers.push(Header {
        key: "Authorization".into(),
        value: "Bearer someone-else".into(),
    });
    assert!(
        oauth2::challenge(&c, &foreign, &ctx)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn runner_end_to_end() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_json("tok-1"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer tok-1"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(10)
        .mount(&server)
        .await;

    let dir = project_dir();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "OAuth".into(),
            format: 1,
            description: None,
            auth: Auth::OAuth2(Box::new(OAuth2Auth {
                token_url: "{{base}}/token".into(),
                client_id: "id".into(),
                client_secret: "secret".into(),
                ..Default::default()
            })),
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    for (i, name) in ["a", "b"].iter().enumerate() {
        let mut r = Request::new(*name, "GET", format!("{{{{base}}}}/{name}"));
        r.seq = i as _;
        save_request(&dir.path().join(format!("{name}.req.toml")), &r).unwrap();
    }
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = RunOptions {
        environment: Some(Environment {
            color: Default::default(),
            name: "t".into(),
            variables: vec![Variable {
                description: Default::default(),
                key: "base".into(),
                value: server.uri(),
                secret: false,
                enabled: true,
            }],
            hosts: Default::default(),
        }),
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;
    assert_eq!(summary.stats.requests, 2);
    assert_eq!(summary.stats.requests_failed, 0, "{:#?}", summary.results);
    assert!(
        summary.results.iter().all(|r| r.status == Some(200)),
        "{:#?}",
        summary.results
    );
}

#[tokio::test]
async fn runner_retries_401_when_token_already_expired() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(json_resp(
            serde_json::json!({"access_token": "tok-1", "expires_in": 0}),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(json_resp(
            serde_json::json!({"access_token": "tok-2", "expires_in": 0}),
        ))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer tok-2"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(10)
        .mount(&server)
        .await;

    let dir = project_dir();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "OAuth".into(),
            format: 1,
            description: None,
            auth: Auth::OAuth2(Box::new(OAuth2Auth {
                token_url: format!("{}/token", server.uri()),
                client_id: "id".into(),
                client_secret: "secret".into(),
                ..Default::default()
            })),
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let r = Request::new("a", "GET", format!("{}/a", server.uri()));
    save_request(&dir.path().join("a.req.toml"), &r).unwrap();
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;
    assert_eq!(
        summary.results[0].status,
        Some(200),
        "{:#?}",
        summary.results
    );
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

/// Refuses every send whose URL starts with the given prefix.
#[derive(Debug)]
struct DenyPrefix(String);
impl rigel_engine::single::SendGuard for DenyPrefix {
    fn check(&self, _method: &str, url: &str) -> Result<(), String> {
        if url.starts_with(&self.0) {
            Err(format!("denied by test policy: {url}"))
        } else {
            Ok(())
        }
    }
}

/// RIGEL-AUDIT-071: the token request carries the client secret, so a run's send guard must
/// see it before it goes out, not only the request it authorizes.
#[tokio::test]
async fn run_guard_is_consulted_before_the_token_request() {
    let api = MockServer::start().await;
    let idp = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_json("tok"))
        .mount(&idp)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&api)
        .await;

    let dir = project_dir();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "OAuth".into(),
            format: 1,
            description: None,
            auth: Auth::OAuth2(Box::new(OAuth2Auth {
                token_url: format!("{}/token", idp.uri()),
                client_id: "id".into(),
                client_secret: "secret".into(),
                ..Default::default()
            })),
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let r = Request::new("a", "GET", format!("{}/a", api.uri()));
    save_request(&dir.path().join("a.req.toml"), &r).unwrap();
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        guard: Some(std::sync::Arc::new(DenyPrefix(idp.uri()))),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;

    let to_idp = idp.received_requests().await.unwrap();
    assert!(
        to_idp.is_empty(),
        "the denied token endpoint got {to_idp:?}"
    );
    let to_api = api.received_requests().await.unwrap();
    assert!(to_api.is_empty(), "the request went out without its token");
    let err = summary.results[0].error.clone().unwrap_or_default();
    assert!(
        err.contains("denied by test policy"),
        "{:#?}",
        summary.results
    );
}
