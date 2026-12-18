//! OAuth 2.0 with a signed client assertion (ADR 0044) against a local mock token endpoint.
//! Keys are generated at test time; they never leave the test.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rigel_engine::auth::oauth2;
use rigel_engine::auth::{AuthContext, TokenCache, resolve};
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest, RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, Request, Scripts,
    Variable,
};
use rigel_script::VariableScopes;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, Request as WireRequest, ResponseTemplate};

/// A throwaway P-256 key and self-signed certificate (PEM, key first).
fn test_key() -> (String, Vec<u8>) {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["app".into()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    (
        format!("{}{}", kp.serialize_pem(), cert.pem()),
        cert.der().to_vec(),
    )
}

fn vars_with(name: &str, value: &str) -> VariableScopes {
    let mut v = VariableScopes::default();
    v.environment.insert(name.into(), value.into());
    v
}

fn key_cfg(server: &MockServer) -> OAuth2Auth {
    OAuth2Auth {
        token_url: format!("{}/token", server.uri()),
        client_id: "app-1".into(),
        client_auth: OAuth2ClientAuth::PrivateKeyJwt,
        client_key_var: Some("APP_CERT".into()),
        scope: Some("https://graph.example/.default".into()),
        ..Default::default()
    }
}

/// `cfg` with its variables (and key) resolved, as the engine does before a send.
fn resolved(cfg: &OAuth2Auth, vars: &VariableScopes) -> OAuth2Auth {
    match resolve(&Auth::OAuth2(Box::new(cfg.clone())), vars) {
        Auth::OAuth2(c) => *c,
        _ => unreachable!(),
    }
}

fn form(req: &WireRequest) -> Vec<(String, String)> {
    url::form_urlencoded::parse(&req.body)
        .into_owned()
        .collect()
}

fn field<'a>(f: &'a [(String, String)], k: &str) -> Option<&'a str> {
    f.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn claims(jwt: &str) -> (serde_json::Value, serde_json::Value) {
    let mut it = jwt.split('.');
    let mut part = || -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(it.next().unwrap()).unwrap()).unwrap()
    };
    (part(), part())
}

fn token(tok: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(serde_json::json!({"access_token": tok, "expires_in": 3600}))
}

fn blank() -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: "http://example.invalid/".into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

#[tokio::test]
async fn private_key_jwt_sends_a_fresh_assertion_and_caches_per_scope() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("client_assertion_type"))
        .respond_with(token("tok-1"))
        .expect(2)
        .mount(&server)
        .await;
    let (pem, cert) = test_key();
    let vars = vars_with("APP_CERT", &pem);
    let cfg = resolved(&key_cfg(&server), &vars);
    let http = HttpClient::default();
    let tokens = TokenCache::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard: None,
    };
    let mut req = blank();
    oauth2::apply(&cfg, &mut req, &ctx).await.unwrap();
    assert!(req.headers.iter().any(|h| h.value == "Bearer tok-1"));
    // Cached: a second send does not fetch again.
    oauth2::apply(&cfg, &mut blank(), &ctx).await.unwrap();
    // Same key, another scope: a separate identity and token.
    let mut other = cfg.clone();
    other.scope = Some("https://powerbi.example/.default".into());
    oauth2::apply(&other, &mut blank(), &ctx).await.unwrap();

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
    for r in &reqs {
        assert!(
            r.headers.get("authorization").is_none(),
            "no Basic header with a key"
        );
        let f = form(r);
        assert_eq!(field(&f, "grant_type"), Some("client_credentials"));
        assert_eq!(field(&f, "client_id"), Some("app-1"));
        assert_eq!(
            field(&f, "client_assertion_type"),
            Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
        );
        assert!(field(&f, "client_secret").is_none());
        let (h, c) = claims(field(&f, "client_assertion").unwrap());
        assert_eq!(h["alg"], "ES256");
        assert_eq!(
            h["x5t#S256"],
            URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(&cert))
        );
        assert!(h["x5t"].is_string());
        assert_eq!(c["iss"], "app-1");
        assert_eq!(c["sub"], "app-1");
        assert_eq!(c["aud"], format!("{}/token", server.uri()));
    }
    let (_, a) = claims(field(&form(&reqs[0]), "client_assertion").unwrap());
    let (_, b) = claims(field(&form(&reqs[1]), "client_assertion").unwrap());
    assert_ne!(a["jti"], b["jti"], "a fresh assertion per token request");

    // The identity is recorded; the key and token are not.
    let id = oauth2::token_identity(&cfg, &ctx).unwrap();
    assert_eq!(id.client_id, "app-1");
    assert!(id.key_thumbprint.starts_with("x5t#S256:"));
    assert_eq!(id.scope, "https://graph.example/.default");
    let shown = format!("{id:?}{:?}", tokens.entries());
    assert!(
        !shown.contains("tok-1") && !shown.contains("BEGIN"),
        "{shown}"
    );
    // Another key under the same name and scope is another identity.
    let (pem2, _) = test_key();
    let cfg2 = resolved(&key_cfg(&server), &vars_with("APP_CERT", &pem2));
    assert!(oauth2::token_identity(&cfg2, &ctx).is_none());
}

#[tokio::test]
async fn jwt_bearer_grant_posts_the_assertion() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token("tok-g"))
        .expect(1)
        .mount(&server)
        .await;
    let (pem, _) = test_key();
    let mut cfg = key_cfg(&server);
    cfg.grant = OAuth2Grant::JwtBearer;
    cfg.client_auth = OAuth2ClientAuth::BasicHeader;
    cfg.subject = Some("alice@example.test".into());
    let cfg = resolved(&cfg, &vars_with("APP_CERT", &pem));
    let http = HttpClient::default();
    let tokens = TokenCache::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard: None,
    };
    let t = oauth2::get_new_token(&cfg, &ctx).await.unwrap();
    assert_eq!(t.access_token, "tok-g");
    let reqs = server.received_requests().await.unwrap();
    let f = form(&reqs[0]);
    assert!(
        reqs[0].headers.get("authorization").is_none(),
        "no client secret, no client authentication"
    );
    assert_eq!(
        field(&f, "grant_type"),
        Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
    );
    assert!(field(&f, "client_assertion").is_none());
    let (_, c) = claims(field(&f, "assertion").unwrap());
    assert_eq!(c["iss"], "app-1");
    assert_eq!(c["sub"], "alice@example.test");
    assert_eq!(c["scope"], "https://graph.example/.default");
    let (iat, exp) = (c["iat"].as_u64().unwrap(), c["exp"].as_u64().unwrap());
    assert!(exp - iat <= 300);
}

#[tokio::test]
async fn missing_key_secret_names_the_variable_and_sends_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token("never"))
        .expect(0)
        .mount(&server)
        .await;
    let cfg = resolved(&key_cfg(&server), &VariableScopes::default());
    let http = HttpClient::default();
    let tokens = TokenCache::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard: None,
    };
    let e = oauth2::apply(&cfg, &mut blank(), &ctx)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("APP_CERT") && e.contains("RIGEL_SECRET_APP_CERT"),
        "{e}"
    );
}

#[tokio::test]
async fn run_results_record_the_token_identity() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token("tok-r"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer tok-r"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let (pem, _) = test_key();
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
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Key".into(),
            format: 1,
            description: None,
            auth: Auth::OAuth2(Box::new(OAuth2Auth {
                token_url: "{{base}}/token".into(),
                ..key_cfg(&server)
            })),
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let r = Request::new("a", "GET", "{{base}}/a");
    save_request(&dir.path().join("a.req.toml"), &r).unwrap();
    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let var = |k: &str, v: &str, secret: bool| Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret,
        enabled: true,
    };
    let opts = RunOptions {
        environment: Some(Environment {
            color: Default::default(),
            name: "t".into(),
            variables: vec![
                var("base", &server.uri(), false),
                var("APP_CERT", &pem, true),
            ],
            hosts: Default::default(),
        }),
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;
    assert_eq!(summary.stats.requests_failed, 0, "{:#?}", summary.results);
    let steps = &summary.results[0].steps;
    let id = steps
        .iter()
        .find_map(oauth2::TokenIdentity::from_step)
        .expect("identity step");
    assert_eq!(id.client_id, "app-1");
    assert!(id.key_thumbprint.starts_with("x5t#S256:"));
    let json = serde_json::to_string(&summary).unwrap();
    assert!(!json.contains("BEGIN") && !json.contains("tok-r"), "{json}");
}
