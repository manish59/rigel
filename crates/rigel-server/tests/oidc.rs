//! OIDC login against a mock IdP (wiremock serving discovery, JWKS and token
//! endpoints, with RS256 id_tokens signed at test time). Needs Docker for Postgres
//! and the `openssl` CLI to generate throwaway RSA keys.

mod common;

use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use common::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct Key {
    pem: String,
    n: Vec<u8>,
}

fn gen_key() -> Key {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("k.pem");
    let st = Command::new("openssl")
        .args(["genrsa", "-out"])
        .arg(&p)
        .arg("2048")
        .output()
        .expect("openssl CLI required");
    assert!(st.status.success());
    let m = Command::new("openssl")
        .args(["rsa", "-noout", "-modulus", "-in"])
        .arg(&p)
        .output()
        .unwrap();
    let hexs = String::from_utf8(m.stdout).unwrap();
    let hexs = hexs.trim().trim_start_matches("Modulus=");
    Key {
        pem: std::fs::read_to_string(&p).unwrap(),
        n: hex::decode(hexs).unwrap(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Rs256,
    Hs256WithPublicModulus,
    AlgNone,
}

type Seen = (Option<String>, Vec<(String, String)>);

#[derive(Clone)]
struct Behavior {
    signer: Arc<Key>,
    nonce: String,
    challenge: String,
    iss: String,
    aud: String,
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    exp_offset: i64,
    sign: Sign,
    seen: Arc<Mutex<Vec<Seen>>>,
}

struct Token(Arc<Mutex<Behavior>>);

impl Respond for Token {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = self.0.lock().unwrap().clone();
        let form: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect();
        let auth = req
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string());
        b.seen.lock().unwrap().push((auth, form.clone()));
        let get = |k: &str| {
            form.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        if get("grant_type") != "authorization_code" || get("code").is_empty() {
            return ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_request"}));
        }
        // RFC 7636: challenge = BASE64URL(SHA256(verifier)).
        let verifier = get("code_verifier");
        if verifier.is_empty() || B64.encode(Sha256::digest(verifier.as_bytes())) != b.challenge {
            return ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"}));
        }
        let now = chrono::Utc::now().timestamp();
        let mut claims = json!({
            "iss": b.iss, "sub": b.sub, "aud": b.aud, "iat": now, "exp": now + b.exp_offset,
            "nonce": b.nonce, "name": "Jane Doe",
        });
        if let Some(e) = &b.email {
            claims["email"] = json!(e);
        }
        if let Some(v) = b.email_verified {
            claims["email_verified"] = json!(v);
        }
        let id_token = match b.sign {
            Sign::Rs256 => {
                let mut h = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
                h.kid = Some("k1".into());
                jsonwebtoken::encode(
                    &h,
                    &claims,
                    &jsonwebtoken::EncodingKey::from_rsa_pem(b.signer.pem.as_bytes()).unwrap(),
                )
                .unwrap()
            }
            Sign::Hs256WithPublicModulus => {
                let mut h = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
                h.kid = Some("k1".into());
                jsonwebtoken::encode(
                    &h,
                    &claims,
                    &jsonwebtoken::EncodingKey::from_secret(&b.signer.n).unwrap(),
                )
                .unwrap()
            }
            Sign::AlgNone => {
                let h = B64.encode(json!({"alg": "none", "typ": "JWT", "kid": "k1"}).to_string());
                format!("{h}.{}.", B64.encode(claims.to_string()))
            }
        };
        ResponseTemplate::new(200).set_body_json(json!({"access_token": "at-123", "token_type": "Bearer", "expires_in": 300, "id_token": id_token}))
    }
}

struct Idp {
    server: MockServer,
    behavior: Arc<Mutex<Behavior>>,
}

async fn start_idp() -> Idp {
    let server = MockServer::start().await;
    let good = Arc::new(gen_key());
    let issuer = server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": [{
            "kty": "RSA", "use": "sig", "alg": "RS256", "kid": "k1", "n": B64.encode(&good.n), "e": "AQAB"
        }]})))
        .mount(&server)
        .await;
    let behavior = Arc::new(Mutex::new(Behavior {
        signer: good,
        nonce: String::new(),
        challenge: String::new(),
        iss: issuer,
        aud: "rigel-client".into(),
        sub: "idp-user-1".into(),
        email: Some("jane@acme.com".into()),
        email_verified: Some(true),
        exp_offset: 300,
        sign: Sign::Rs256,
        seen: Arc::default(),
    }));
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(Token(behavior.clone()))
        .mount(&server)
        .await;
    Idp { server, behavior }
}

struct World {
    t: TestApp,
    idp: Idp,
    owner: Auth,
    org: String,
}

async fn world(domains: Value, jit: bool) -> World {
    let t = spawn_app().await;
    let idp = start_idp().await;
    let owner = t.user("owner@acme.com").await;
    let org = t.create_org(&owner, "acme").await;
    let r = t
        .patch(
            &format!("/api/v1/orgs/{org}"),
            &owner,
            json!({"allowed_domains": domains}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = t
        .put(
            &format!("/api/v1/orgs/{org}/oidc"),
            &owner,
            json!({"issuer": idp.server.uri(), "client_id": "rigel-client", "client_secret": "s3cr3t", "jit_enabled": jit}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    World { t, idp, owner, org }
}

struct Started {
    state: String,
    binding_cookie: String,
}

impl World {
    /// Hit the login endpoint, validate the authorization request, arm the mock IdP.
    async fn start(&self) -> Started {
        let r = self
            .t
            .get("/api/v1/auth/oidc/acme/login", &Auth::None)
            .await;
        assert_eq!(r.status, StatusCode::FOUND);
        let loc = url::Url::parse(r.headers["location"].to_str().unwrap()).unwrap();
        assert_eq!(loc.path(), "/authorize");
        let q: std::collections::HashMap<String, String> = loc.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "rigel-client");
        assert_eq!(
            q["redirect_uri"],
            "http://rigel.test/api/v1/auth/oidc/callback"
        );
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(q["scope"].split(' ').any(|s| s == "openid"));
        assert!(
            q["state"].len() >= 20 && q["nonce"].len() >= 20 && q["code_challenge"].len() >= 40
        );
        let cookie = r
            .set_cookies()
            .into_iter()
            .find(|c| c.starts_with("rigel_oidc="))
            .expect("binding cookie");
        assert!(cookie.contains("HttpOnly"));
        let mut b = self.idp.behavior.lock().unwrap();
        b.nonce = q["nonce"].clone();
        b.challenge = q["code_challenge"].clone();
        Started {
            state: q["state"].clone(),
            binding_cookie: cookie.split(';').next().unwrap().to_string(),
        }
    }

    async fn callback(&self, s: &Started) -> Resp {
        self.t
            .get(
                &format!("/api/v1/auth/oidc/callback?code=abc&state={}", s.state),
                &Auth::Cookie(s.binding_cookie.clone()),
            )
            .await
    }

    fn tweak(&self, f: impl FnOnce(&mut Behavior)) {
        f(&mut self.idp.behavior.lock().unwrap());
    }

    async fn expect_login(&self, want: StatusCode) -> Resp {
        let s = self.start().await;
        let r = self.callback(&s).await;
        assert_eq!(r.status, want, "{}", r.text());
        if want != StatusCode::FOUND {
            assert!(
                r.set_cookies().iter().all(|c| !c.contains("rigel_session")),
                "no session on failure"
            );
        }
        r
    }

    async fn user_count(&self) -> i64 {
        let pool = sqlx::PgPool::connect(&self.t.db_url).await.unwrap();
        sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap()
    }
}

macro_rules! oidc_test {
    ($name:ident, $body:expr) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            if !docker_enabled() {
                return;
            }
            $body.await;
        }
    };
}

oidc_test!(happy_path_jit_provisioning_pkce_and_session, async {
    let w = world(json!(["acme.com"]), true).await;
    let r = w.expect_login(StatusCode::FOUND).await;
    assert_eq!(r.headers["location"], "/");
    let cookies = r.set_cookies();
    let session = cookies
        .iter()
        .find(|c| c.contains("rigel_session"))
        .expect("session cookie");
    assert!(session.contains("HttpOnly") && session.contains("SameSite=Strict"));
    let cookie = session.split(';').next().unwrap().to_string();

    // The token exchange carried the PKCE verifier (the mock enforces S256) and client auth.
    {
        let b = w.idp.behavior.lock().unwrap();
        let seen = b.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0]
                .0
                .as_deref()
                .is_some_and(|h| h.starts_with("Basic ")),
            "client_secret_basic expected"
        );
        assert!(
            seen[0]
                .1
                .iter()
                .any(|(k, v)| k == "code_verifier" && v.len() >= 43)
        );
        assert!(seen[0].1.iter().any(
            |(k, v)| k == "redirect_uri" && v == "http://rigel.test/api/v1/auth/oidc/callback"
        ));
    }

    // JIT user exists with the configured default role and an OIDC session.
    let me =
        w.t.get("/api/v1/auth/me", &Auth::Cookie(cookie.clone()))
            .await
            .json();
    assert_eq!(me["user"]["email"], "jane@acme.com");
    assert_eq!(me["orgs"][0]["role"], "viewer");
    assert_eq!(w.user_count().await, 2);

    // Logging in again reuses the same account.
    w.expect_login(StatusCode::FOUND).await;
    assert_eq!(w.user_count().await, 2);

    // With SSO enforced, OIDC sessions keep working and password sessions do not.
    assert_eq!(
        w.t.patch(
            &format!("/api/v1/orgs/{}", w.org),
            &w.owner,
            json!({"enforce_sso": true})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}", w.org), &Auth::Cookie(cookie))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}", w.org), &w.owner)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Logins are audited in the org chain, without tokens or codes.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT action, detail FROM audit_log WHERE action LIKE 'auth.login.oidc%'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.0 == "auth.login.oidc" && !r.1.contains("at-123"))
    );
    let _ = Method::GET;
});

oidc_test!(state_is_single_use_bound_and_expiring, async {
    let w = world(json!(["acme.com"]), true).await;
    // Replay: the second use of a valid state is rejected.
    let s = w.start().await;
    assert_eq!(w.callback(&s).await.status, StatusCode::FOUND);
    assert_eq!(w.callback(&s).await.status, StatusCode::UNAUTHORIZED);
    // Unknown / forged state.
    let s = w.start().await;
    let forged = Started {
        state: "forged-state".into(),
        binding_cookie: s.binding_cookie.clone(),
    };
    assert_eq!(w.callback(&forged).await.status, StatusCode::UNAUTHORIZED);
    // Missing binding cookie (login CSRF: attacker feeds victim their own code/state).
    let r =
        w.t.get(
            &format!("/api/v1/auth/oidc/callback?code=abc&state={}", s.state),
            &Auth::None,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The failed attempt consumed the state; a fresh flow with the wrong browser binding fails.
    let s = w.start().await;
    let wrong = Started {
        state: s.state.clone(),
        binding_cookie: "rigel_oidc=someone-elses-cookie".into(),
    };
    assert_eq!(w.callback(&wrong).await.status, StatusCode::UNAUTHORIZED);
    // Expired flow.
    let s = w.start().await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE oidc_flows SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(w.callback(&s).await.status, StatusCode::UNAUTHORIZED);
    // IdP-reported error and missing parameters.
    let r =
        w.t.get(
            "/api/v1/auth/oidc/callback?error=access_denied&state=x",
            &Auth::None,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        w.t.get("/api/v1/auth/oidc/callback", &Auth::None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // Only the one legitimate account (owner) plus the first successful JIT user exist.
    assert_eq!(w.user_count().await, 2);
    // Unknown org.
    assert_eq!(
        w.t.get("/api/v1/auth/oidc/nope/login", &Auth::None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
});

oidc_test!(pkce_mismatch_fails_token_exchange, async {
    let w = world(json!(["acme.com"]), true).await;
    let s = w.start().await;
    w.tweak(|b| b.challenge = "a-different-challenge".into());
    assert_eq!(w.callback(&s).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(w.user_count().await, 1);
});

oidc_test!(id_token_validation_rejects_bad_tokens, async {
    let w = world(json!(["acme.com"]), true).await;

    // Wrong nonce (replayed token from another login).
    let s = w.start().await;
    w.tweak(|b| b.nonce = "attacker-nonce".into());
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "nonce"
    );

    // Wrong audience.
    let s = w.start().await;
    w.tweak(|b| b.aud = "some-other-client".into());
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "audience"
    );

    // Wrong issuer.
    let s = w.start().await;
    w.tweak(|b| {
        b.aud = "rigel-client".into();
        b.iss = "https://evil.example.com".into();
    });
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "issuer"
    );

    // Expired.
    let s = w.start().await;
    w.tweak(|b| {
        b.iss = b.iss.replace("https://evil.example.com", "");
    });
    let real_issuer = w.idp.server.uri();
    w.tweak(|b| {
        b.iss = real_issuer.clone();
        b.exp_offset = -3600;
    });
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "expired"
    );

    // Signed with a key that is not in the JWKS (same kid).
    let s = w.start().await;
    w.tweak(|b| {
        b.exp_offset = 300;
        b.signer = Arc::new(gen_key());
    });
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "forged signature"
    );

    // alg=none.
    let s = w.start().await;
    w.tweak(|b| b.sign = Sign::AlgNone);
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "alg none"
    );

    // HS256 keyed with the public modulus (algorithm confusion).
    let s = w.start().await;
    w.tweak(|b| b.sign = Sign::Hs256WithPublicModulus);
    assert_eq!(
        w.callback(&s).await.status,
        StatusCode::UNAUTHORIZED,
        "alg confusion"
    );

    // None of the attempts created accounts or sessions.
    assert_eq!(w.user_count().await, 1);
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE auth_method = 'oidc'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sessions, 0);
    // The failures are in the audit log with reasons.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'auth.login.oidc.failed' AND status = 401",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 7);
});

oidc_test!(claims_policy_email_verified_domain_and_jit, async {
    let w = world(json!(["acme.com"]), true).await;
    // Unverified email.
    w.tweak(|b| b.email_verified = Some(false));
    w.expect_login(StatusCode::FORBIDDEN).await;
    w.tweak(|b| b.email_verified = None);
    w.expect_login(StatusCode::FORBIDDEN).await;
    // Missing email.
    w.tweak(|b| {
        b.email_verified = Some(true);
        b.email = None;
    });
    w.expect_login(StatusCode::FORBIDDEN).await;
    // Domain outside the allow-list (including look-alikes).
    for e in [
        "jane@evil.com",
        "jane@acme.com.evil.com",
        "jane@sub.acme.com",
    ] {
        w.tweak(|b| b.email = Some(e.into()));
        w.expect_login(StatusCode::FORBIDDEN).await;
    }
    assert_eq!(w.user_count().await, 1);

    // JIT disabled: unknown users are not created.
    let w2 = world(json!(["acme.com"]), false).await;
    w2.expect_login(StatusCode::FORBIDDEN).await;
    assert_eq!(w2.user_count().await, 1);

    // No domain allow-list: JIT is never allowed (an IdP alone must not grant access).
    let w3 = world(json!([]), true).await;
    w3.expect_login(StatusCode::FORBIDDEN).await;
    assert_eq!(w3.user_count().await, 1);
});

oidc_test!(account_linking_never_crosses_orgs, async {
    let w = world(json!(["acme.com"]), true).await;
    // jane already has a local account in a different org, but not in this one.
    let jane = w.t.user("jane@acme.com").await;
    let other = w.t.create_org(&jane, "other").await;
    assert!(!other.is_empty());
    w.expect_login(StatusCode::FORBIDDEN).await;
    // She was not linked or added to acme.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE email = 'jane@acme.com' AND oidc_sub IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 0);
    // Once an acme admin adds her, her existing account is linked on first SSO login.
    w.t.add_member(&w.owner, &w.org, "jane@acme.com", "member")
        .await;
    w.expect_login(StatusCode::FOUND).await;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE email = 'jane@acme.com' AND oidc_sub = 'idp-user-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 1);
    assert_eq!(w.user_count().await, 2, "no duplicate account");
    // The same email from a different IdP subject is refused (identity already bound).
    w.tweak(|b| b.sub = "idp-user-2".into());
    w.expect_login(StatusCode::FORBIDDEN).await;
});
