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
    /// Extra claims merged into the ID token (`tid`, `hd`, `xms_edov`, ...).
    extra: Value,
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
        if let Some(o) = b.extra.as_object() {
            for (k, v) in o {
                claims[k] = v.clone();
            }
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
    start_idp_at("").await
}

/// A mock IdP whose issuer (and every endpoint) lives under `prefix` (e.g. `/{tid}/v2.0`).
async fn start_idp_at(prefix: &str) -> Idp {
    let server = MockServer::start().await;
    let good = Arc::new(gen_key());
    let issuer = format!("{}{prefix}", server.uri());
    Mock::given(method("GET"))
        .and(path(format!("{prefix}/.well-known/openid-configuration")))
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
        .and(path(format!("{prefix}/jwks")))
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
        extra: json!({}),
    }));
    Mock::given(method("POST"))
        .and(path(format!("{prefix}/token")))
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
    for d in domains.as_array().unwrap() {
        t.verify_domain(&owner, &org, d.as_str().unwrap()).await;
    }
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
        "SELECT count(*) FROM users u JOIN identities i ON i.user_id = u.id AND i.provider LIKE 'oidc:%' WHERE u.email = 'jane@acme.com'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 0);
    // Even once she is a member, the login callback never links by email.
    w.t.add_member(&w.owner, &w.org, "jane@acme.com", "member")
        .await;
    w.expect_login(StatusCode::FORBIDDEN).await;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users u JOIN identities i ON i.user_id = u.id AND i.provider LIKE 'oidc:%' WHERE u.email = 'jane@acme.com'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 0);
    assert_eq!(w.user_count().await, 2, "no duplicate account");
});

// ---------------------------------------------------------------------------
// Security review regressions (F1-F4, F6). Each test drives the original attack
// using only the pre-fix API surface (`POST /members`), then asserts it FAILS.

fn session_of(r: &Resp) -> Auth {
    let c = r
        .set_cookies()
        .into_iter()
        .find(|c| c.starts_with("rigel_session="))
        .expect("session");
    Auth::Cookie(c.split(';').next().unwrap().to_string())
}

/// Like `world`, but the allow-list PATCH is attempted without asserting it succeeds
/// (unverified domains are rejected after the fix; the attacker just tries).
async fn attacker_world(domains: Value, jit: bool) -> World {
    let t = spawn_app().await;
    let idp = start_idp().await;
    let owner = t.user("owner@acme.com").await;
    let org = t.create_org(&owner, "acme").await;
    let _ = t
        .patch(
            &format!("/api/v1/orgs/{org}"),
            &owner,
            json!({"allowed_domains": domains}),
        )
        .await;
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

// F1: an org owner with their own IdP must not take over an account by adding it and
// asserting its email.
oidc_test!(f1_cross_org_account_takeover_is_refused, async {
    let w = attacker_world(json!([]), false).await;
    let victim = w.t.user("victim@corp.com").await;
    let corp = w.t.create_org(&victim, "corp").await;
    let r =
        w.t.put(
            &format!("/api/v1/orgs/{corp}/oidc"),
            &victim,
            json!({"issuer": w.idp.server.uri(), "client_id": "corp-client", "client_secret": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // The attacker tries to add the victim (pre-fix: instant membership).
    let _ =
        w.t.post(
            &format!("/api/v1/orgs/{}/members", w.org),
            &w.owner,
            json!({"email": "victim@corp.com", "role": "viewer"}),
        )
        .await;
    let r =
        w.t.patch(
            &format!("/api/v1/orgs/{corp}"),
            &victim,
            json!({"enforce_sso": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // The attacker's IdP asserts the victim's email.
    w.tweak(|b| {
        b.email = Some("victim@corp.com".into());
        b.sub = "attacker-controlled".into();
    });
    w.expect_login(StatusCode::FORBIDDEN).await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let sub: Option<String> =
        sqlx::query_scalar("SELECT i.subject FROM users u JOIN identities i ON i.user_id = u.id AND i.provider LIKE 'oidc:%' WHERE u.email = 'victim@corp.com'")
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(sub, None, "identity must not be linked");
});

// F2: adding someone to an SSO-enforced org must not lock them out of password login.
oidc_test!(
    f2_forced_membership_does_not_lock_out_password_login,
    async {
        let w = attacker_world(json!([]), false).await;
        let _victim = w.t.user("victim3@corp.com").await;
        let _ =
            w.t.post(
                &format!("/api/v1/orgs/{}/members", w.org),
                &w.owner,
                json!({"email": "victim3@corp.com", "role": "viewer"}),
            )
            .await;
        let r =
            w.t.patch(
                &format!("/api/v1/orgs/{}", w.org),
                &w.owner,
                json!({"enforce_sso": true}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(
            w.t.login("victim3@corp.com", "correct-horse-battery")
                .await
                .is_some(),
            "an unrelated user keeps password login"
        );
    }
);

// F3: JIT must not create accounts for domains the org has not proven it owns.
oidc_test!(f3_jit_for_unverified_domain_is_refused, async {
    let w = attacker_world(json!(["bigcorp.com"]), true).await;
    w.tweak(|b| {
        b.email = Some("cfo@bigcorp.com".into());
        b.sub = "evil-cfo".into();
    });
    w.expect_login(StatusCode::FORBIDDEN).await;
    assert_eq!(w.user_count().await, 1, "no squatter account created");
});

// F4: a token minted from a password session must not bypass SSO enforcement.
oidc_test!(f4_password_era_token_cannot_bypass_enforce_sso, async {
    let w = attacker_world(json!([]), false).await;
    let tok = w.t.token(&w.owner, "admin").await;
    let r =
        w.t.patch(
            &format!("/api/v1/orgs/{}", w.org),
            &w.owner,
            json!({"enforce_sso": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = w.t.get(&format!("/api/v1/orgs/{}", w.org), &tok).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
});

// F6: a non-member must not be able to write records into another org's audit chain.
oidc_test!(f6_outsider_cannot_inject_audit_records, async {
    let w = attacker_world(json!([]), false).await;
    let outsider = w.t.user("outsider@evil.com").await;
    for _ in 0..3 {
        let r =
            w.t.post(
                &format!("/api/v1/orgs/{}/teams", w.org),
                &outsider,
                json!({"name": "x"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
    let a =
        w.t.get(&format!("/api/v1/orgs/{}/audit", w.org), &w.owner)
            .await
            .json();
    let n = a
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["actor"] == "outsider@evil.com")
        .count();
    assert_eq!(n, 0, "outsider records in the org chain");
});

// ---------------------------------------------------------------------------
// Design-level tests: invitations, verified domains, identity binding, hardening.

oidc_test!(invitations_need_consent_and_do_not_leak_accounts, async {
    let w = attacker_world(json!([]), false).await;
    let _carol = w.t.user("carol@x.com").await;
    let org = &w.org;
    let url = format!("/api/v1/orgs/{org}/members");
    let a =
        w.t.post(
            &url,
            &w.owner,
            json!({"email": "carol@x.com", "role": "member"}),
        )
        .await;
    let b =
        w.t.post(
            &url,
            &w.owner,
            json!({"email": "nobody@x.com", "role": "member"}),
        )
        .await;
    // Same status and same shape whether or not the account exists (no enumeration).
    assert_eq!(a.status, StatusCode::CREATED);
    assert_eq!(a.status, b.status);
    let keys = |v: &Value| {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(keys(&a.json()), keys(&b.json()));
    // Nothing granted yet.
    let members = w.t.get(&url, &w.owner).await.json();
    assert_eq!(members.as_array().unwrap().len(), 1);
    // Wrong user cannot use someone else's token; tokens cannot accept at all.
    let tok = a.json()["token"].as_str().unwrap().to_string();
    let eve = w.t.user("eve@x.com").await;
    let r =
        w.t.post("/api/v1/invitations/accept", &eve, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let carol =
        w.t.login("carol@x.com", "correct-horse-battery")
            .await
            .unwrap();
    let mine = w.t.get("/api/v1/invitations", &carol).await.json();
    assert_eq!(mine.as_array().unwrap().len(), 1);
    let api = w.t.token(&carol, "admin").await;
    let r =
        w.t.post("/api/v1/invitations/accept", &api, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Accept works once, as the invitee.
    let r =
        w.t.post("/api/v1/invitations/accept", &carol, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r =
        w.t.post("/api/v1/invitations/accept", &carol, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "single use");
    assert_eq!(
        w.t.get(&url, &w.owner)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Decline and leave.
    let tok2 = w.t.invite(&w.owner, org, "eve@x.com", "viewer").await;
    let _ = tok2;
    let inv = w.t.get("/api/v1/invitations", &eve).await.json();
    let id = inv[0]["id"].as_str().unwrap();
    let r =
        w.t.post(
            &format!("/api/v1/invitations/{id}/decline"),
            &eve,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(
        w.t.get("/api/v1/invitations", &eve)
            .await
            .json()
            .as_array()
            .unwrap()
            .is_empty()
    );
    let r =
        w.t.post(&format!("/api/v1/orgs/{org}/leave"), &carol, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r =
        w.t.post(&format!("/api/v1/orgs/{org}/leave"), &w.owner, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "last owner cannot leave");
});

oidc_test!(expired_invitation_is_refused, async {
    let w = attacker_world(json!([]), false).await;
    let _c = w.t.user("carol@x.com").await;
    let tok = w.t.invite(&w.owner, &w.org, "carol@x.com", "viewer").await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE org_invitations SET expires_at = now() - interval '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    let carol =
        w.t.login("carol@x.com", "correct-horse-battery")
            .await
            .unwrap();
    let r =
        w.t.post("/api/v1/invitations/accept", &carol, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
});

oidc_test!(domain_verification_uses_dns_challenge, async {
    let w = attacker_world(json!([]), false).await;
    let base = format!("/api/v1/orgs/{}", w.org);
    // Unverified domains cannot enter the allow-list.
    let r =
        w.t.patch(&base, &w.owner, json!({"allowed_domains": ["acme.com"]}))
            .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r =
        w.t.post(
            &format!("{base}/domains"),
            &w.owner,
            json!({"domain": "acme.com"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let j = r.json();
    assert_eq!(j["txt_name"], "_rigel-challenge.acme.com");
    // No record, wrong record: not verified.
    let v = format!("{base}/domains/acme.com/verify");
    assert_eq!(
        w.t.post(&v, &w.owner, json!({})).await.status,
        StatusCode::CONFLICT
    );
    w.t.dns.set(
        "_rigel-challenge.acme.com",
        vec!["rigel-verify=wrong".into()],
    );
    assert_eq!(
        w.t.post(&v, &w.owner, json!({})).await.status,
        StatusCode::CONFLICT
    );
    w.t.dns.set(
        "_rigel-challenge.acme.com",
        vec![j["txt_value"].as_str().unwrap().into()],
    );
    assert_eq!(
        w.t.post(&v, &w.owner, json!({})).await.status,
        StatusCode::OK
    );
    let r =
        w.t.patch(&base, &w.owner, json!({"allowed_domains": ["acme.com"]}))
            .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // Removing the domain also removes it from the allow-list.
    let r =
        w.t.delete(&format!("{base}/domains/acme.com"), &w.owner)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let org = w.t.get(&base, &w.owner).await.json();
    assert!(org["allowed_domains"].as_array().unwrap().is_empty());
});

oidc_test!(
    verified_domain_blocks_password_login_only_when_enforced,
    async {
        let w = world(json!(["acme.com"]), true).await;
        let base = format!("/api/v1/orgs/{}", w.org);
        assert!(
            w.t.login("owner@acme.com", "correct-horse-battery")
                .await
                .is_some()
        );
        let r =
            w.t.patch(&base, &w.owner, json!({"enforce_sso": true}))
                .await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(
            w.t.login("owner@acme.com", "correct-horse-battery")
                .await
                .is_none()
        );
        // An unrelated domain is untouched.
        let _o = w.t.user("someone@other.org").await;
        assert!(
            w.t.login("someone@other.org", "correct-horse-battery")
                .await
                .is_some()
        );
    }
);

oidc_test!(connect_sso_links_identity_only_when_logged_in, async {
    let w = world(json!(["acme.com"]), true).await;
    let jane = w.t.user("jane@acme.com").await;
    w.t.add_member(&w.owner, &w.org, "jane@acme.com", "member")
        .await;
    // The IdP asserting jane's email does not link her account.
    w.expect_login(StatusCode::FORBIDDEN).await;
    // Anonymous connect is refused.
    let r =
        w.t.post("/api/v1/auth/oidc/acme/connect", &Auth::None, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Logged in: start the flow, arm the IdP from the authorization URL, finish the callback.
    let r =
        w.t.post("/api/v1/auth/oidc/acme/connect", &jane, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let loc = url::Url::parse(r.json()["authorization_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<String, String> = loc.query_pairs().into_owned().collect();
    let cookie = r
        .set_cookies()
        .into_iter()
        .find(|c| c.starts_with("rigel_oidc="))
        .unwrap();
    {
        let mut b = w.idp.behavior.lock().unwrap();
        b.nonce = q["nonce"].clone();
        b.challenge = q["code_challenge"].clone();
    }
    let s = Started {
        state: q["state"].clone(),
        binding_cookie: cookie.split(';').next().unwrap().into(),
    };
    let r = w.callback(&s).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users u JOIN identities i ON i.user_id = u.id AND i.provider LIKE 'oidc:%' WHERE u.email = 'jane@acme.com' AND i.subject = 'idp-user-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 1);
    // Now SSO login works for her, and sessions/tokens carry the issuer.
    let r = w.expect_login(StatusCode::FOUND).await;
    let sso = session_of(&r);
    let issuer: Option<String> =
        sqlx::query_scalar("SELECT oidc_issuer FROM sessions WHERE auth_method = 'oidc' LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(issuer.as_deref(), Some(w.idp.server.uri().as_str()));
    // An SSO session can mint a token that keeps working under enforcement; a password
    // session cannot do the same.
    let r =
        w.t.patch(
            &format!("/api/v1/orgs/{}", w.org),
            &w.owner,
            json!({"enforce_sso": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let me = w.t.get("/api/v1/auth/me", &sso).await.json();
    let csrf = me["csrf_token"].as_str().unwrap().to_string();
    let cookie = match &sso {
        Auth::Cookie(c) => c.clone(),
        _ => unreachable!(),
    };
    let sso = Auth::Session { cookie, csrf };
    let tok = w.t.token(&sso, "read").await;
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}", w.org), &tok)
            .await
            .status,
        StatusCode::OK
    );
});

oidc_test!(tokens_cannot_mint_tokens, async {
    let w = attacker_world(json!([]), false).await;
    let tok = w.t.token(&w.owner, "admin").await;
    let r =
        w.t.post(
            "/api/v1/tokens",
            &tok,
            json!({"name": "x", "scope": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
});

oidc_test!(discovery_endpoints_pointing_inside_are_refused, async {
    let t = spawn_app().await;
    let internal = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": []})))
        .mount(&internal)
        .await;
    let idp = MockServer::start().await;
    let iss = idp.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": iss,
            "authorization_endpoint": format!("{iss}/authorize"),
            "token_endpoint": format!("{iss}/token"),
            "jwks_uri": format!("{}/jwks", internal.uri()),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        })))
        .mount(&idp)
        .await;
    let owner = t.user("owner@acme.com").await;
    let org = t.create_org(&owner, "acme").await;
    let r = t
        .put(
            &format!("/api/v1/orgs/{org}/oidc"),
            &owner,
            json!({"issuer": iss, "client_id": "c", "client_secret": "s"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = t.get("/api/v1/auth/oidc/acme/login", &Auth::None).await;
    assert_ne!(r.status, StatusCode::FOUND);
    assert!(
        internal.received_requests().await.unwrap().is_empty(),
        "internal host was contacted"
    );
    // Non-https issuers on non-loopback hosts or public internal IPs are refused at config time.
    let r = t
        .put(
            &format!("/api/v1/orgs/{org}/oidc"),
            &owner,
            json!({"issuer": "https://10.0.0.5", "client_id": "c", "client_secret": "s"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
});

oidc_test!(sso_login_start_is_rate_limited, async {
    let w = world(json!([]), false).await;
    let mut limited = 0;
    for _ in 0..40 {
        if w.t
            .get("/api/v1/auth/oidc/acme/login", &Auth::None)
            .await
            .status
            == StatusCode::TOO_MANY_REQUESTS
        {
            limited += 1;
        }
    }
    assert!(limited >= 5, "limited {limited}");
});

oidc_test!(anonymous_failures_write_bounded_audit_records, async {
    let t = spawn_app().await;
    for _ in 0..100 {
        let r = t
            .post(
                "/api/v1/orgs",
                &Auth::None,
                json!({"slug": "x", "name": "x"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(n <= 25, "audit rows {n}");
    // Attacker-chosen path/actor are clipped.
    let long = "a".repeat(5000);
    let _ = t
        .post(&format!("/api/v1/{long}"), &Auth::None, json!({}))
        .await;
    let max: i32 = sqlx::query_scalar("SELECT coalesce(max(length(path)),0)::int FROM audit_log")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(max <= 512);
});

oidc_test!(audit_failure_fails_closed_with_500, async {
    let w = attacker_world(json!([]), false).await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("ALTER TABLE audit_log ADD CONSTRAINT no_more CHECK (false) NOT VALID")
        .execute(&pool)
        .await
        .unwrap();
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{}/teams", w.org),
            &w.owner,
            json!({"name": "t"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    // A login whose audit cannot be written hands out no session cookie.
    let r =
        w.t.post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "owner@acme.com", "password": "correct-horse-battery"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.set_cookies().is_empty());
});

oidc_test!(forwarded_for_is_ignored_unless_proxy_is_trusted, async {
    // Pinned behaviour: with RIGEL_TRUST_PROXY=false the limiter keys on the socket peer,
    // so spoofed X-Forwarded-For values cannot dodge it (and a shared proxy IP shares a budget).
    let t = spawn_app().await;
    let _u = t.user("u@x.com").await;
    let mut last = StatusCode::OK;
    for i in 0..7 {
        let ip = format!("10.0.0.{i}");
        let r = t
            .req_h(
                Method::POST,
                "/api/v1/auth/login",
                &Auth::None,
                Some(
                    json!({"email": format!("nobody{i}@x.com"), "password": "wrong-password-123"}),
                ),
                &[("x-forwarded-for", &ip)],
            )
            .await;
        last = r.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
});

oidc_test!(concurrent_first_signups_create_one_account, async {
    let t = spawn_app_with(|c| c.allow_signup = false).await;
    let mut hs = vec![];
    for i in 0..8 {
        let app = t.app.clone();
        hs.push(tokio::spawn(async move {
            use tower::ServiceExt;
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signup")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"email": format!("u{i}@x.com"), "password": "correct-horse-battery", "name": "u"}).to_string(),
                ))
                .unwrap();
            app.oneshot(req).await.unwrap().status()
        }));
    }
    let mut created = 0;
    for h in hs {
        if h.await.unwrap() == StatusCode::CREATED {
            created += 1;
        }
    }
    assert_eq!(created, 1);
});

#[test]
fn git_remote_rejects_option_like_hosts() {
    use rigel_server::orgs::git_remote_ok;
    assert!(git_remote_ok("git@github.com:org/repo.git"));
    assert!(git_remote_ok("https://github.com/org/repo.git"));
    assert!(!git_remote_ok("git@-oProxyCommand=evil:path"));
    assert!(!git_remote_ok("-oProxyCommand=evil@host:path"));
    assert!(!git_remote_ok("ssh://-oProxyCommand=evil/repo"));
}

// Google sign-in (fixed issuer, here pointed at the mock IdP): validated like org OIDC,
// keyed by `sub`, never linked by email.
oidc_test!(
    google_signin_creates_identity_and_never_links_by_email,
    async {
        let idp = start_idp().await;
        let issuer = idp.server.uri();
        let t = spawn_app_with(move |c| {
            c.google = Some(rigel_server::config::ProviderCreds {
                client_id: "rigel-client".into(),
                client_secret: rigel_server::config::Secret("s3cr3t".into()),
            });
            c.google_issuer = issuer;
        })
        .await;
        let run = |expect: StatusCode| {
            let t = &t;
            let idp = &idp;
            async move {
                let r = t.get("/api/v1/auth/google/login", &Auth::None).await;
                assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
                let loc = url::Url::parse(r.headers["location"].to_str().unwrap()).unwrap();
                let q: std::collections::HashMap<String, String> =
                    loc.query_pairs().into_owned().collect();
                assert_eq!(q["code_challenge_method"], "S256");
                assert_eq!(
                    q["redirect_uri"],
                    "http://rigel.test/api/v1/auth/google/callback"
                );
                let cookie = r
                    .set_cookies()
                    .into_iter()
                    .find(|c| c.starts_with("rigel_login="))
                    .unwrap();
                {
                    let mut b = idp.behavior.lock().unwrap();
                    b.nonce = q["nonce"].clone();
                    b.challenge = q["code_challenge"].clone();
                }
                let r = t
                    .get(
                        &format!("/api/v1/auth/google/callback?code=abc&state={}", q["state"]),
                        &Auth::Cookie(cookie.split(';').next().unwrap().into()),
                    )
                    .await;
                assert_eq!(r.status, expect, "{}", r.text());
                r
            }
        };
        run(StatusCode::FOUND).await;
        run(StatusCode::FOUND).await;
        let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        // A different Google subject asserting the same verified email is refused.
        idp.behavior.lock().unwrap().sub = "someone-else".into();
        let r = run(StatusCode::FORBIDDEN).await;
        assert!(
            r.text().contains("account_exists_connect_first"),
            "{}",
            r.text()
        );
    }
);

// Microsoft sign-in (fixed per-tenant issuer, here pointed at the mock IdP): validated like org OIDC,
// keyed by `sub`, never linked by email.
oidc_test!(
    microsoft_signin_creates_identity_and_never_links_by_email,
    async {
        let idp = start_idp().await;
        let issuer = idp.server.uri();
        let t = spawn_app_with(move |c| {
            c.microsoft = Some(rigel_server::config::ProviderCreds {
                client_id: "rigel-client".into(),
                client_secret: rigel_server::config::Secret("s3cr3t".into()),
            });
            c.microsoft_issuer = issuer;
        })
        .await;
        let run = |expect: StatusCode| {
            let t = &t;
            let idp = &idp;
            async move {
                let r = t.get("/api/v1/auth/microsoft/login", &Auth::None).await;
                assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
                let loc = url::Url::parse(r.headers["location"].to_str().unwrap()).unwrap();
                let q: std::collections::HashMap<String, String> =
                    loc.query_pairs().into_owned().collect();
                assert_eq!(q["code_challenge_method"], "S256");
                assert_eq!(
                    q["redirect_uri"],
                    "http://rigel.test/api/v1/auth/microsoft/callback"
                );
                let cookie = r
                    .set_cookies()
                    .into_iter()
                    .find(|c| c.starts_with("rigel_login="))
                    .unwrap();
                {
                    let mut b = idp.behavior.lock().unwrap();
                    b.nonce = q["nonce"].clone();
                    b.challenge = q["code_challenge"].clone();
                }
                let r = t
                    .get(
                        &format!(
                            "/api/v1/auth/microsoft/callback?code=abc&state={}",
                            q["state"]
                        ),
                        &Auth::Cookie(cookie.split(';').next().unwrap().into()),
                    )
                    .await;
                assert_eq!(r.status, expect, "{}", r.text());
                r
            }
        };
        run(StatusCode::FOUND).await;
        run(StatusCode::FOUND).await;
        let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        // A different Microsoft subject asserting the same verified email is refused.
        idp.behavior.lock().unwrap().sub = "someone-else".into();
        let r = run(StatusCode::FORBIDDEN).await;
        assert!(
            r.text().contains("account_exists_connect_first"),
            "{}",
            r.text()
        );
    }
);

// ======================= security review S1: hardening tests =======================

const TID: &str = "11111111-2222-3333-4444-555555555555";

async fn count_sql(pool: &sqlx::PgPool, sql: String) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await
        .unwrap()
}

// F14: an anonymous caller who cannot present the flow's binding cookie leaves no trace in
// the org's audit chain (the failure lands on the platform chain).
oidc_test!(f14_failed_binding_never_writes_to_the_org_chain, async {
    let w = world(json!(["acme.com"]), true).await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let before = count_sql(
        &pool,
        format!(
            "SELECT count(*) FROM audit_log WHERE chain_id = '{}'",
            w.org
        ),
    )
    .await;
    for cookie in [None, Some("rigel_oidc=forged")] {
        let s = w.start().await;
        let auth = cookie.map_or(Auth::None, |c| Auth::Cookie(c.into()));
        let r =
            w.t.get(
                &format!("/api/v1/auth/oidc/callback?code=abc&state={}", s.state),
                &auth,
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    }
    let after = count_sql(
        &pool,
        format!(
            "SELECT count(*) FROM audit_log WHERE chain_id = '{}'",
            w.org
        ),
    )
    .await;
    assert_eq!(
        after, before,
        "pre-binding failures must not enter the org chain"
    );
    let platform = count_sql(
        &pool,
        "SELECT count(*) FROM audit_log WHERE action = 'auth.login.oidc.failed'".into(),
    )
    .await;
    assert!(platform >= 2, "recorded on the platform chain instead");
});

// F9: with Secure cookies the binding cookie is `__Host-` prefixed (Secure, Path=/, no Domain).
oidc_test!(f9_secure_binding_cookie_is_host_prefixed, async {
    let t = spawn_app_with(|c| c.cookie_secure = true).await;
    let idp = start_idp().await;
    let owner = t.user("owner@acme.com").await;
    let org = t.create_org(&owner, "acme").await;
    let r = t
        .put(
            &format!("/api/v1/orgs/{org}/oidc"),
            &owner,
            json!({"issuer": idp.server.uri(), "client_id": "rigel-client", "client_secret": "s"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = t.get("/api/v1/auth/oidc/acme/login", &Auth::None).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let c = r
        .set_cookies()
        .into_iter()
        .find(|c| c.contains("rigel_oidc="))
        .unwrap();
    assert!(c.starts_with("__Host-rigel_oidc="), "{c}");
    assert!(
        c.contains("; Path=/;") && c.contains("Secure") && !c.contains("Domain"),
        "{c}"
    );
});

// F6/F7: connect enforces the org's allowed domains; sessions are bound to the org's own SSO
// configuration (a shared issuer is not enough); the identity lives in `identities` and can be
// unlinked, after which SSO login stops working.
oidc_test!(f6_f7_connect_domains_org_bound_sessions_and_unlink, async {
    let w = world(json!(["acme.com"]), true).await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let jane = w.t.user("jane@acme.com").await;
    w.t.add_member(&w.owner, &w.org, "jane@acme.com", "member")
        .await;
    let connect = |jane: Auth| {
        let w = &w;
        async move {
            let r =
                w.t.post("/api/v1/auth/oidc/acme/connect", &jane, json!({}))
                    .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            let loc = url::Url::parse(r.json()["authorization_url"].as_str().unwrap()).unwrap();
            let q: std::collections::HashMap<String, String> =
                loc.query_pairs().into_owned().collect();
            let cookie = r
                .set_cookies()
                .into_iter()
                .find(|c| c.starts_with("rigel_oidc="))
                .unwrap();
            {
                let mut b = w.idp.behavior.lock().unwrap();
                b.nonce = q["nonce"].clone();
                b.challenge = q["code_challenge"].clone();
            }
            w.callback(&Started {
                state: q["state"].clone(),
                binding_cookie: cookie.split(';').next().unwrap().into(),
            })
            .await
        }
    };
    // A personal account at the same issuer (email outside the org's domains) cannot connect.
    w.tweak(|b| {
        b.email = Some("jane.private@gmail.example".into());
        b.sub = "personal-account".into();
    });
    let r = connect(jane.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        count_sql(
            &pool,
            "SELECT count(*) FROM identities WHERE provider LIKE 'oidc:%'".into()
        )
        .await,
        0
    );
    // The org directory's account can.
    w.tweak(|b| {
        b.email = Some("jane@acme.com".into());
        b.sub = "idp-user-1".into();
    });
    assert_eq!(connect(jane.clone()).await.status, StatusCode::FOUND);
    // F7: one source of truth. The legacy columns stay empty.
    assert_eq!(count_sql(&pool, "SELECT count(*) FROM identities WHERE provider LIKE 'oidc:%' AND subject = 'idp-user-1'".into()).await, 1);
    assert_eq!(
        count_sql(
            &pool,
            "SELECT count(*) FROM users WHERE oidc_sub IS NOT NULL OR oidc_issuer IS NOT NULL"
                .into()
        )
        .await,
        0
    );
    let ids = w.t.get("/api/v1/auth/identities", &jane).await.json();
    assert_eq!(ids.as_array().unwrap().len(), 1);
    // The SSO session is bound to this org's configuration.
    let r = w.expect_login(StatusCode::FOUND).await;
    let sso = session_of(&r);
    let bound: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT oidc_org_id FROM sessions WHERE auth_method = 'oidc' LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(bound.map(|u| u.to_string()), Some(w.org.clone()));
    let r =
        w.t.patch(
            &format!("/api/v1/orgs/{}", w.org),
            &w.owner,
            json!({"enforce_sso": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}/members", w.org), &sso)
            .await
            .status,
        StatusCode::OK
    );
    // Same issuer, different org configuration: refused.
    sqlx::query("UPDATE sessions SET oidc_org_id = gen_random_uuid() WHERE auth_method = 'oidc'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}/members", w.org), &sso)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
});

// F7 (unlink half), without enforcement getting in the way.
oidc_test!(f7_unlinking_an_sso_identity_stops_sso_login, async {
    let w = world(json!(["acme.com"]), true).await;
    let jane = w.t.user("jane@acme.com").await;
    w.t.add_member(&w.owner, &w.org, "jane@acme.com", "member")
        .await;
    let r =
        w.t.post("/api/v1/auth/oidc/acme/connect", &jane, json!({}))
            .await;
    let loc = url::Url::parse(r.json()["authorization_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<String, String> = loc.query_pairs().into_owned().collect();
    let cookie = r
        .set_cookies()
        .into_iter()
        .find(|c| c.starts_with("rigel_oidc="))
        .unwrap();
    {
        let mut b = w.idp.behavior.lock().unwrap();
        b.nonce = q["nonce"].clone();
        b.challenge = q["code_challenge"].clone();
    }
    let r = w
        .callback(&Started {
            state: q["state"].clone(),
            binding_cookie: cookie.split(';').next().unwrap().into(),
        })
        .await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    w.expect_login(StatusCode::FOUND).await; // SSO login works
    let ids = w.t.get("/api/v1/auth/identities", &jane).await.json();
    let id = ids[0]["id"].as_str().unwrap();
    let r =
        w.t.delete(&format!("/api/v1/auth/identities/{id}"), &jane)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    w.expect_login(StatusCode::FORBIDDEN).await; // the link is gone
});

async fn ms_run(t: &TestApp, idp: &Idp, expect: StatusCode) -> Resp {
    {
        let r = t.get("/api/v1/auth/microsoft/login", &Auth::None).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
        let loc = url::Url::parse(r.headers["location"].to_str().unwrap()).unwrap();
        let q: std::collections::HashMap<String, String> = loc.query_pairs().into_owned().collect();
        let cookie = r
            .set_cookies()
            .into_iter()
            .find(|c| c.starts_with("rigel_login="))
            .unwrap();
        {
            let mut b = idp.behavior.lock().unwrap();
            b.nonce = q["nonce"].clone();
            b.challenge = q["code_challenge"].clone();
        }
        let r = t
            .get(
                &format!(
                    "/api/v1/auth/microsoft/callback?code=abc&state={}",
                    q["state"]
                ),
                &Auth::Cookie(cookie.split(';').next().unwrap().into()),
            )
            .await;
        assert_eq!(r.status, expect, "{}", r.text());
        r
    }
}

// Entra: tokens carry no `email_verified`; a token from the configured tenant is trusted, a
// token from another tenant is refused, and `xms_edov` also counts.
oidc_test!(
    entra_tenant_issued_email_is_verified_and_tid_is_enforced,
    async {
        let idp = start_idp_at(&format!("/{TID}/v2.0")).await;
        let issuer = format!("{}/{TID}/v2.0", idp.server.uri());
        let t = spawn_app_with(move |c| {
            c.microsoft = Some(rigel_server::config::ProviderCreds {
                client_id: "rigel-client".into(),
                client_secret: rigel_server::config::Secret("s".into()),
            });
            c.microsoft_issuer = issuer;
        })
        .await;
        idp.behavior.lock().unwrap().email_verified = None;
        idp.behavior.lock().unwrap().extra = json!({"tid": TID});
        ms_run(&t, &idp, StatusCode::FOUND).await;
        // Another tenant's token (same signing key, wrong tid) is refused.
        idp.behavior.lock().unwrap().extra = json!({"tid": "99999999-2222-3333-4444-555555555555"});
        let r = ms_run(&t, &idp, StatusCode::FORBIDDEN).await;
        assert!(r.set_cookies().iter().all(|c| !c.contains("rigel_session")));
        // No tid at all: refused too.
        idp.behavior.lock().unwrap().extra = json!({});
        ms_run(&t, &idp, StatusCode::FORBIDDEN).await;
    }
);

// Entra: `xms_edov` (email domain owner verified) is honoured when no tenant id is pinned.
oidc_test!(entra_xms_edov_counts_as_verified, async {
    let idp = start_idp().await;
    let issuer = idp.server.uri();
    let t = spawn_app_with(move |c| {
        c.microsoft = Some(rigel_server::config::ProviderCreds {
            client_id: "rigel-client".into(),
            client_secret: rigel_server::config::Secret("s".into()),
        });
        c.microsoft_issuer = issuer;
    })
    .await;
    idp.behavior.lock().unwrap().email_verified = None;
    ms_run(&t, &idp, StatusCode::FORBIDDEN).await; // nothing vouches for the address
    idp.behavior.lock().unwrap().extra = json!({"xms_edov": true});
    ms_run(&t, &idp, StatusCode::FOUND).await;
});

// RIGEL_MICROSOFT_TENANT given as a domain name is resolved to the tenant id via discovery.
oidc_test!(entra_domain_tenant_is_resolved_to_a_tenant_id, async {
    let idp = start_idp_at(&format!("/{TID}/v2.0")).await;
    // The name-based authority answers discovery with the GUID issuer.
    Mock::given(method("GET"))
        .and(path(
            "/contoso.example/v2.0/.well-known/openid-configuration",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"issuer": format!("{}/{TID}/v2.0", idp.server.uri())})),
        )
        .mount(&idp.server)
        .await;
    let issuer = format!("{}/contoso.example/v2.0", idp.server.uri());
    let t = spawn_app_with(move |c| {
        c.microsoft = Some(rigel_server::config::ProviderCreds {
            client_id: "rigel-client".into(),
            client_secret: rigel_server::config::Secret("s".into()),
        });
        c.microsoft_issuer = issuer;
    })
    .await;
    idp.behavior.lock().unwrap().email_verified = None;
    idp.behavior.lock().unwrap().extra = json!({"tid": TID});
    ms_run(&t, &idp, StatusCode::FOUND).await;
});

// F12: the connection itself is made to a vetted address; a name that resolves to loopback
// fails at connect time with the resolver's refusal, not with a connection attempt.
#[tokio::test]
async fn f12_resolver_refuses_names_that_resolve_to_internal_addresses() {
    let mut cfg = rigel_server::Config::for_tests("postgres://x");
    cfg.allow_insecure_idp = false;
    let http = rigel_server::oidc::build_http(&cfg).unwrap();
    let err = http.get("https://localhost:9/").send().await.unwrap_err();
    let chain = format!("{err:?}");
    assert!(chain.contains("non-public address"), "{chain}");
}
