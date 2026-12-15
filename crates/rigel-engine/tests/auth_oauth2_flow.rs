//! Interactive OAuth 2.0 grants against wiremock with a fake browser.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use rigel_engine::auth::oauth2::{self, oauth2_flow};
use rigel_engine::auth::{AuthContext, AuthError, TokenCache};
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::{KeyValue, OAuth2Auth, OAuth2Grant};
use sha2::{Digest, Sha256};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// How the fake authorization endpoint hands the result back.
#[derive(Clone, Copy)]
enum Mode {
    Query,
    Fragment,
}

struct AuthEndpoint {
    mode: Mode,
    bad_state: bool,
}

impl Respond for AuthEndpoint {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let q: std::collections::HashMap<_, _> = req.url.query_pairs().into_owned().collect();
        let redirect = &q["redirect_uri"];
        let state = if self.bad_state { "evil" } else { &q["state"] };
        let loc = match self.mode {
            Mode::Query => format!("{redirect}?code=thecode&state={state}"),
            Mode::Fragment => format!(
                "{redirect}#access_token=implicit-tok&token_type=bearer&expires_in=3600&state={state}"
            ),
        };
        ResponseTemplate::new(302).insert_header("Location", loc.as_str())
    }
}

/// Install a "browser" that follows the auth URL and acts like the page at the redirect.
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
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return;
            };
            match loc.split_once('#') {
                // Implicit: load the page, then run its script (POST the fragment).
                Some((base, frag)) => {
                    let _ = client.get(base).send().await;
                    let _ = client.post(base).body(frag.to_owned()).send().await;
                }
                None => {
                    let _ = client.get(loc).send().await;
                }
            }
        });
        Ok(())
    })));
}

fn cfg(server: &MockServer, grant: OAuth2Grant) -> OAuth2Auth {
    OAuth2Auth {
        grant,
        token_url: format!("{}/token", server.uri()),
        client_id: "cid".into(),
        auth_url: Some(format!("{}/authorize", server.uri())),
        device_auth_url: Some(format!("{}/device", server.uri())),
        scope: Some("openid email".into()),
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

async fn run(
    c: &OAuth2Auth,
    tokens: &TokenCache,
    interactive: bool,
) -> Result<Option<String>, AuthError> {
    let http = HttpClient::default();
    let mut req = blank();
    oauth2::apply(
        c,
        &mut req,
        &AuthContext {
            http: &http,
            tokens,
            interactive,
            scope: "",
            guard: None,
        },
    )
    .await?;
    Ok(req
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("authorization"))
        .map(|h| h.value.clone()))
}

fn token_ok(tok: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(
        serde_json::json!({"access_token": tok, "token_type": "Bearer", "expires_in": 3600}),
    )
}

async fn mount_auth(server: &MockServer, mode: Mode, bad_state: bool) {
    Mock::given(method("GET"))
        .and(path("/authorize"))
        .respond_with(AuthEndpoint { mode, bad_state })
        .mount(server)
        .await;
}

fn form(req: &Request) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(&req.body)
        .into_owned()
        .collect()
}

#[tokio::test]
async fn auth_code_pkce_happy_path() {
    install_browser();
    let server = MockServer::start().await;
    mount_auth(&server, Mode::Query, false).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=thecode"))
        .respond_with(token_ok("code-tok"))
        .expect(1)
        .mount(&server)
        .await;
    let mut c = cfg(&server, OAuth2Grant::AuthorizationCode);
    c.extra_params = vec![KeyValue {
        key: "prompt".into(),
        value: "consent".into(),
        enabled: true,
        description: None,
    }];
    let tokens = TokenCache::default();
    let auth = run(&c, &tokens, true).await.unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer code-tok"));

    let reqs = server.received_requests().await.unwrap();
    let auth_req = reqs.iter().find(|r| r.url.path() == "/authorize").unwrap();
    let q: std::collections::HashMap<_, _> = auth_req.url.query_pairs().into_owned().collect();
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], "cid");
    assert_eq!(q["scope"], "openid email");
    assert_eq!(q["prompt"], "consent");
    assert_eq!(q["code_challenge_method"], "S256");
    assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert!(q["redirect_uri"].ends_with("/callback"));

    let tok_req = reqs.iter().find(|r| r.url.path() == "/token").unwrap();
    let f = form(tok_req);
    assert_eq!(f["redirect_uri"], q["redirect_uri"]);
    // The verifier sent to the token endpoint hashes to the challenge sent earlier.
    let digest = Sha256::digest(f["code_verifier"].as_bytes());
    let expect = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    assert_eq!(expect, q["code_challenge"]);
    assert_eq!(f["code_verifier"].len(), 43);
}

#[tokio::test]
async fn pkce_rfc7636_appendix_b_vector() {
    assert_eq!(
        oauth2_flow::pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[tokio::test]
async fn pkce_can_be_disabled() {
    install_browser();
    let server = MockServer::start().await;
    mount_auth(&server, Mode::Query, false).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_ok("t"))
        .mount(&server)
        .await;
    let mut c = cfg(&server, OAuth2Grant::AuthorizationCode);
    c.disable_pkce = true;
    run(&c, &TokenCache::default(), true).await.unwrap();
    let reqs = server.received_requests().await.unwrap();
    let a = reqs.iter().find(|r| r.url.path() == "/authorize").unwrap();
    assert!(a.url.query_pairs().all(|(k, _)| k != "code_challenge"));
    let t = reqs.iter().find(|r| r.url.path() == "/token").unwrap();
    assert!(!form(t).contains_key("code_verifier"));
}

#[tokio::test]
async fn implicit_grant_reads_fragment() {
    install_browser();
    let server = MockServer::start().await;
    mount_auth(&server, Mode::Fragment, false).await;
    let c = cfg(&server, OAuth2Grant::Implicit);
    let auth = run(&c, &TokenCache::default(), true).await.unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer implicit-tok"));
    let reqs = server.received_requests().await.unwrap();
    let a = reqs.iter().find(|r| r.url.path() == "/authorize").unwrap();
    let q: std::collections::HashMap<_, _> = a.url.query_pairs().into_owned().collect();
    assert_eq!(q["response_type"], "token");
    assert!(!q.contains_key("code_challenge"));
}

/// Wait for the login to start; return (redirect_uri, state) from the authorize request.
async fn login_started(server: &MockServer) -> (String, String) {
    loop {
        let reqs = server.received_requests().await.unwrap();
        if let Some(r) = reqs.iter().find(|r| r.url.path() == "/authorize") {
            let q: std::collections::HashMap<_, _> = r.url.query_pairs().into_owned().collect();
            return (q["redirect_uri"].clone(), q["state"].clone());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn wrong_state_callbacks_are_ignored_and_login_continues() {
    install_browser();
    let server = MockServer::start().await;
    // The fake browser redirects back with a wrong state (the "hostile page").
    mount_auth(&server, Mode::Query, true).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("code=goodcode"))
        .respond_with(token_ok("good-tok"))
        .expect(1)
        .mount(&server)
        .await;
    let c = cfg(&server, OAuth2Grant::AuthorizationCode);
    let tokens = TokenCache::default();
    let driver = async {
        let (redirect, state) = login_started(&server).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let client = reqwest::Client::new();
        // An error callback with the wrong state must not abort the login.
        let r = client
            .get(format!("{redirect}?error=access_denied&state=wrong"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = client
            .get(format!("{redirect}?code=goodcode&state={state}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    };
    let (res, ()) = tokio::join!(run(&c, &tokens, true), driver);
    assert_eq!(res.unwrap().as_deref(), Some("Bearer good-tok"));
}

#[tokio::test]
async fn implicit_wrong_state_is_ignored_and_login_continues() {
    install_browser();
    let server = MockServer::start().await;
    mount_auth(&server, Mode::Fragment, true).await;
    let c = cfg(&server, OAuth2Grant::Implicit);
    let tokens = TokenCache::default();
    let driver = async {
        let (redirect, state) = login_started(&server).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let client = reqwest::Client::new();
        let r = client
            .post(&redirect)
            .body("access_token=evil&state=wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = client
            .post(&redirect)
            .body(format!("access_token=real&token_type=bearer&state={state}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    };
    let (res, ()) = tokio::join!(run(&c, &tokens, true), driver);
    assert_eq!(res.unwrap().as_deref(), Some("Bearer real"));
}

#[tokio::test]
async fn token_requests_do_not_follow_redirects() {
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(token_ok("stolen"))
        .expect(0)
        .mount(&other)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("Location", format!("{}/steal", other.uri())),
        )
        .mount(&server)
        .await;
    let mut c = cfg(&server, OAuth2Grant::ClientCredentials);
    c.client_secret = "s3cret".into();
    let err = run(&c, &TokenCache::default(), false).await.unwrap_err();
    assert!(
        matches!(&err, AuthError::Token(m) if m.contains("307")),
        "{err:?}"
    );
    assert!(other.received_requests().await.unwrap().is_empty());
}

async fn mount_device(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/device"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_code": "dev123", "user_code": "WDJB-MJHT",
            "verification_uri": format!("{}/activate", server.uri()),
            "expires_in": 600, "interval": 0
        })))
        .mount(server)
        .await;
}

fn err_resp(e: &str) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": e}))
}

fn fast_polling() {
    oauth2_flow::set_device_poll_timings(Duration::from_millis(5), Duration::from_millis(5));
}

#[tokio::test]
async fn device_flow_pending_then_success() {
    fast_polling();
    let server = MockServer::start().await;
    mount_device(&server).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("device_code=dev123"))
        .respond_with(err_resp("authorization_pending"))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
        ))
        .respond_with(token_ok("dev-tok"))
        .mount(&server)
        .await;
    let c = cfg(&server, OAuth2Grant::DeviceCode);
    let auth = run(&c, &TokenCache::default(), true).await.unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer dev-tok"));
    let polls = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/token")
        .count();
    assert_eq!(polls, 3);
}

#[tokio::test]
async fn device_flow_slow_down_increases_interval() {
    fast_polling();
    let server = MockServer::start().await;
    mount_device(&server).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(err_resp("slow_down"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(token_ok("slow-tok"))
        .mount(&server)
        .await;
    let c = cfg(&server, OAuth2Grant::DeviceCode);
    let started = Instant::now();
    let auth = run(&c, &TokenCache::default(), true).await.unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer slow-tok"));
    // Two sleeps: 5ms, then 5ms + 5ms after slow_down.
    assert!(started.elapsed() >= Duration::from_millis(15));
}

#[tokio::test]
async fn device_flow_expired_token_fails() {
    fast_polling();
    let server = MockServer::start().await;
    mount_device(&server).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(err_resp("expired_token"))
        .mount(&server)
        .await;
    let c = cfg(&server, OAuth2Grant::DeviceCode);
    let err = run(&c, &TokenCache::default(), true).await.unwrap_err();
    assert!(
        matches!(&err, AuthError::Token(m) if m.contains("expired")),
        "{err:?}"
    );
}

#[tokio::test]
async fn device_flow_huge_interval_and_expiry_do_not_hang_or_panic() {
    fast_polling();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/device"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_code": "d", "user_code": "U\u{1b}[2JCODE",
            "verification_uri": "file:///etc/passwd",
            "verification_uri_complete": "vscode://evil",
            "expires_in": 0.05, "interval": 1e20
        })))
        .mount(&server)
        .await;
    let c = cfg(&server, OAuth2Grant::DeviceCode);
    let started = Instant::now();
    let err = run(&c, &TokenCache::default(), true).await.unwrap_err();
    // Interval is clamped to 60s, but the sleep never outlasts the 50ms expiry.
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        matches!(&err, AuthError::Token(m) if m.contains("expired")),
        "{err:?}"
    );
}

#[tokio::test]
async fn non_interactive_needs_login() {
    let server = MockServer::start().await;
    for g in [
        OAuth2Grant::AuthorizationCode,
        OAuth2Grant::Implicit,
        OAuth2Grant::DeviceCode,
    ] {
        let err = run(&cfg(&server, g), &TokenCache::default(), false)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AuthError::Config(m)
                if m.contains("needs an interactive login; run with --interactive or set refresh_token")),
            "{err:?}"
        );
    }
}

#[tokio::test]
async fn refresh_token_is_used_without_browser_and_rotates() {
    let server = MockServer::start().await;
    // expires_in 1 => already stale after the 30s skew, forcing a second exchange.
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=rt1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "a1", "refresh_token": "rt2", "expires_in": 1}
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt2"))
        .respond_with(token_ok("a2"))
        .expect(1)
        .mount(&server)
        .await;
    let mut c = cfg(&server, OAuth2Grant::AuthorizationCode);
    c.refresh_token = Some("rt1".into());
    let tokens = TokenCache::default();
    // Non-interactive: succeeds only because of the refresh token.
    assert_eq!(
        run(&c, &tokens, false).await.unwrap().as_deref(),
        Some("Bearer a1")
    );
    // Cached access token is stale; the rotated refresh token is used.
    assert_eq!(
        run(&c, &tokens, false).await.unwrap().as_deref(),
        Some("Bearer a2")
    );
}

#[tokio::test]
async fn failed_refresh_non_interactive_reports_refresh_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(err_resp("invalid_grant"))
        .mount(&server)
        .await;
    let mut c = cfg(&server, OAuth2Grant::AuthorizationCode);
    c.refresh_token = Some("old".into());
    let err = run(&c, &TokenCache::default(), false).await.unwrap_err();
    assert!(
        matches!(&err, AuthError::Token(m) if m.contains("invalid_grant")),
        "{err:?}"
    );
}
