//! The fake identity provider end to end over HTTP (loopback only).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use rigel_capture::oidc::{
    Fault, FaultKind, Idp, OidcConfig, OidcOptions, Preset, decode_claims, serve_oidc, verify_jwt,
};
use serde_json::{Value, json};

const CLIENT: &str = "rigel-dev-client";
const SECRET: &str = "rigel-dev-secret";
const REDIRECT: &str = "http://localhost:3000/callback";

struct Fx {
    _h: rigel_capture::ServerHandle,
    idp: Arc<Idp>,
    base: String,
    http: reqwest::Client,
}

async fn start(cfg: OidcConfig) -> Fx {
    let (h, idp) = serve_oidc(OidcOptions {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        config: cfg,
        key_file: None,
    })
    .await
    .unwrap();
    let base = format!("http://{}", h.local_addr);
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    Fx {
        _h: h,
        idp,
        base,
        http,
    }
}

fn pkce() -> (String, String) {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned();
    // RFC 7636 appendix B.
    (
        verifier,
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_owned(),
    )
}

fn query_of(location: &str) -> HashMap<String, String> {
    let u = url::Url::parse(location).unwrap();
    u.query_pairs().into_owned().collect()
}

impl Fx {
    async fn discovery(&self, preset: Preset) -> Value {
        let path = preset.discovery_path().unwrap();
        self.http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Authorization request then the login form's POST for `user`; returns the redirect.
    async fn authorize(&self, preset: Preset, user: &str, extra: &[(&str, &str)]) -> String {
        let ep = preset.endpoints();
        let mut params = vec![
            ("client_id", CLIENT),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            ("scope", "openid email profile"),
            ("state", "st-1"),
            ("nonce", "n-1"),
        ];
        params.extend_from_slice(extra);
        let page = self
            .http
            .get(format!("{}{}", self.base, ep.authorize))
            .query(&params)
            .send()
            .await
            .unwrap();
        if page.status() == 302 {
            return page.headers()["location"].to_str().unwrap().to_owned();
        }
        assert_eq!(page.status(), 200);
        let csp = page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(csp.contains("script-src 'none'"), "{csp}");
        let html = page.text().await.unwrap();
        assert!(html.contains(&format!("Rigel test login ({}-compatible)", preset.label())));
        assert!(html.contains("Deny consent"));
        let mut form: Vec<(&str, &str)> = params.clone();
        form.push(("rigel_user", user));
        let r = self
            .http
            .post(format!("{}{}", self.base, ep.authorize))
            .form(&form)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 302);
        r.headers()["location"].to_str().unwrap().to_owned()
    }

    async fn token(&self, preset: Preset, form: &[(&str, &str)]) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}{}", self.base, preset.endpoints().token))
            .basic_auth(CLIENT, Some(SECRET))
            .header("accept", "application/json")
            .form(form)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }

    async fn code_flow(&self, preset: Preset) -> (u16, Value) {
        let (verifier, challenge) = pkce();
        let loc = self
            .authorize(
                preset,
                "alice",
                &[
                    ("code_challenge", &challenge),
                    ("code_challenge_method", "S256"),
                ],
            )
            .await;
        let q = query_of(&loc);
        let code = q.get("code").cloned().unwrap_or_default();
        self.token(
            preset,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", &verifier),
            ],
        )
        .await
    }

    async fn jwks(&self, preset: Preset) -> Value {
        let d = self.discovery(preset).await;
        self.http
            .get(d["jwks_uri"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn auth_code_pkce_flow_with_verified_id_token() {
    let fx = start(OidcConfig::dev_default()).await;
    let d = fx.discovery(Preset::Google).await;
    assert_eq!(d["issuer"], format!("{}/google", fx.base));
    assert_eq!(
        d["authorization_endpoint"],
        format!("{}/google/o/oauth2/v2/auth", fx.base)
    );
    assert_eq!(
        d["response_types_supported"],
        json!(["code"]),
        "implicit is off"
    );

    let (_, challenge) = pkce();
    let loc = fx
        .authorize(
            Preset::Google,
            "alice",
            &[
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )
        .await;
    assert!(loc.starts_with(REDIRECT), "{loc}");
    let q = query_of(&loc);
    assert_eq!(q["state"], "st-1");
    assert_eq!(q["iss"], format!("{}/google", fx.base));

    // A wrong verifier fails; the code is then spent.
    let (s, e) = fx
        .token(
            Preset::Google,
            &[
                ("grant_type", "authorization_code"),
                ("code", &q["code"]),
                ("redirect_uri", REDIRECT),
                (
                    "code_verifier",
                    "wrong-verifier-wrong-verifier-wrong-verifier",
                ),
            ],
        )
        .await;
    assert_eq!((s, e["error"].as_str()), (400, Some("invalid_grant")));

    let (s, t) = fx.code_flow(Preset::Google).await;
    assert_eq!(s, 200, "{t}");
    assert!(t["access_token"].as_str().unwrap().starts_with("ya29."));
    assert_eq!(t["token_type"], "Bearer");
    let claims = verify_jwt(
        t["id_token"].as_str().unwrap(),
        &fx.jwks(Preset::Google).await,
    )
    .unwrap();
    assert_eq!(claims["iss"], format!("{}/google", fx.base));
    assert_eq!(claims["aud"], CLIENT);
    assert_eq!(claims["nonce"], "n-1");
    assert!(claims["exp"].as_u64().unwrap() > claims["iat"].as_u64().unwrap());

    // Google claim shape.
    for k in [
        "sub",
        "email",
        "email_verified",
        "name",
        "given_name",
        "family_name",
        "locale",
        "azp",
    ] {
        assert!(
            claims.get(k).is_some(),
            "Google ID token lacks {k}: {claims}"
        );
    }
    assert_eq!(claims["email"], "alice@example.test");
    assert_eq!(claims["email_verified"], true);

    // UserInfo with the access token.
    let ui: Value = fx
        .http
        .get(format!("{}/google/v1/userinfo", fx.base))
        .bearer_auth(t["access_token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ui["email"], "alice@example.test");
    assert_eq!(fx.idp.logins(), 1);
}

#[tokio::test]
async fn bad_clients_and_redirects_get_a_page_not_a_redirect() {
    let fx = start(OidcConfig::dev_default()).await;
    let ep = Preset::Generic.endpoints();
    for (cid, uri) in [("nope", REDIRECT), (CLIENT, "https://evil.test/cb")] {
        let r = fx
            .http
            .get(format!("{}{}", fx.base, ep.authorize))
            .query(&[
                ("client_id", cid),
                ("redirect_uri", uri),
                ("response_type", "code"),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(r.headers().get("location").is_none());
    }
    // Implicit is off by default: the error goes back to the client.
    let r = fx
        .http
        .get(format!("{}{}", fx.base, ep.authorize))
        .query(&[
            ("client_id", CLIENT),
            ("redirect_uri", REDIRECT),
            ("response_type", "token"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 302);
    let loc = r.headers()["location"].to_str().unwrap();
    assert!(loc.contains("error=unsupported_response_type"), "{loc}");
    // Wrong client secret.
    let r = fx
        .http
        .post(format!("{}{}", fx.base, ep.token))
        .basic_auth(CLIENT, Some("wrong"))
        .form(&[("grant_type", "client_credentials")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn public_clients_need_pkce() {
    let cfg = OidcConfig::parse(
        "[[clients]]\nid = \"spa\"\npublic = true\n[[users]]\nid = \"alice\"\nemail = \"a@x.test\"\n",
    )
    .unwrap();
    let fx = start(cfg).await;
    let r = fx
        .http
        .get(format!("{}/generic/authorize", fx.base))
        .query(&[
            ("client_id", "spa"),
            ("redirect_uri", REDIRECT),
            ("scope", "openid"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 302);
    assert!(
        r.headers()["location"]
            .to_str()
            .unwrap()
            .contains("error=invalid_request")
    );
}

#[tokio::test]
async fn deny_consent_button() {
    let fx = start(OidcConfig::dev_default()).await;
    let r = fx
        .http
        .post(format!("{}/generic/authorize", fx.base))
        .form(&[
            ("client_id", CLIENT),
            ("redirect_uri", REDIRECT),
            ("state", "s"),
            ("rigel_action", "deny"),
        ])
        .send()
        .await
        .unwrap();
    let loc = r.headers()["location"].to_str().unwrap();
    assert!(
        loc.contains("error=access_denied") && loc.contains("state=s"),
        "{loc}"
    );
}

#[tokio::test]
async fn refresh_and_revoke() {
    let fx = start(OidcConfig::dev_default()).await;
    let (_, t) = fx.code_flow(Preset::Okta).await;
    let rt = t["refresh_token"].as_str().unwrap().to_owned();
    let at = t["access_token"].as_str().unwrap().to_owned();
    let jwks = fx.jwks(Preset::Okta).await;
    let access = verify_jwt(&at, &jwks).unwrap();
    assert_eq!(access["aud"], "api://default");
    assert_eq!(access["cid"], CLIENT);

    let (s, t2) = fx
        .token(
            Preset::Okta,
            &[("grant_type", "refresh_token"), ("refresh_token", &rt)],
        )
        .await;
    assert_eq!(s, 200, "{t2}");
    assert_ne!(t2["access_token"], t["access_token"]);
    assert!(t2["id_token"].is_string());

    let intro = |tok: String| {
        let fx = &fx;
        async move {
            fx.http
                .post(format!("{}/okta/oauth2/default/v1/introspect", fx.base))
                .basic_auth(CLIENT, Some(SECRET))
                .form(&[("token", tok)])
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(intro(rt.clone()).await["active"], true);
    let r = fx
        .http
        .post(format!("{}/okta/oauth2/default/v1/revoke", fx.base))
        .basic_auth(CLIENT, Some(SECRET))
        .form(&[("token", rt.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(intro(rt.clone()).await["active"], false);
    let (s, e) = fx
        .token(
            Preset::Okta,
            &[("grant_type", "refresh_token"), ("refresh_token", &rt)],
        )
        .await;
    assert_eq!((s, e["error"].as_str()), (400, Some("invalid_grant")));

    // Revoking an access token ends UserInfo for it.
    fx.idp.revoke(&at);
    let r = fx
        .http
        .get(format!("{}/okta/oauth2/default/v1/userinfo", fx.base))
        .bearer_auth(&at)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn client_credentials_and_password_grant_switch() {
    let fx = start(OidcConfig::dev_default()).await;
    let (s, t) = fx
        .token(
            Preset::Keycloak,
            &[("grant_type", "client_credentials"), ("scope", "api")],
        )
        .await;
    assert_eq!(s, 200);
    assert!(t.get("id_token").is_none() && t.get("refresh_token").is_none());
    let (s, e) = fx
        .token(
            Preset::Keycloak,
            &[
                ("grant_type", "password"),
                ("username", "alice"),
                ("password", "x"),
            ],
        )
        .await;
    assert_eq!(
        (s, e["error"].as_str()),
        (400, Some("unsupported_grant_type"))
    );

    let mut cfg = OidcConfig::dev_default();
    cfg.settings.allow_password_grant = true;
    let fx = start(cfg).await;
    let (s, t) = fx
        .token(
            Preset::Keycloak,
            &[
                ("grant_type", "password"),
                ("username", "alice"),
                ("password", "x"),
                ("scope", "openid"),
            ],
        )
        .await;
    assert_eq!(s, 200, "{t}");
    let c = decode_claims(t["id_token"].as_str().unwrap()).unwrap();
    assert_eq!(c["realm_access"]["roles"], json!(["admin"]));
    assert_eq!(c["preferred_username"], "alice");
}

#[tokio::test]
async fn presets_shape_their_claims() {
    let fx = start(OidcConfig::dev_default()).await;
    let claims = |p: Preset| {
        let v = fx.idp.login("alice", p, None, None, None).unwrap();
        v["claims"].clone()
    };
    let e = claims(Preset::Entra);
    assert!(e["tid"].is_string() && e["oid"].is_string());
    assert_eq!(e["preferred_username"], "alice@example.test");
    assert_eq!(e["roles"], json!(["admin"]));
    assert!(e["iss"].as_str().unwrap().ends_with("/v2.0"));
    let c = claims(Preset::Cognito);
    assert_eq!(c["cognito:username"], "alice");
    assert_eq!(c["cognito:groups"], json!(["staff"]));
    assert_eq!(c["token_use"], "id");
    let a = claims(Preset::Auth0);
    assert_eq!(a["sub"], "auth0|alice");
    assert!(a["iss"].as_str().unwrap().ends_with("/auth0/"));
    let k = claims(Preset::Keycloak);
    assert_eq!(k["realm_access"]["roles"], json!(["admin"]));
    assert_eq!(k["groups"], json!(["staff"]));
    // Every OIDC preset publishes a discovery document whose issuer matches its tokens.
    for p in Preset::ALL.into_iter().filter(|p| p.is_oidc()) {
        let d = fx.discovery(p).await;
        assert_eq!(d["issuer"], claims(p)["iss"], "{}", p.slug());
        assert_eq!(d["jwks_uri"].as_str().is_some(), true);
    }
}

#[tokio::test]
async fn github_preset_endpoints() {
    let fx = start(OidcConfig::dev_default()).await;
    let r = fx
        .http
        .get(format!(
            "{}/github/.well-known/openid-configuration",
            fx.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "GitHub is OAuth 2 only");
    let loc = fx
        .authorize(Preset::Github, "bob", &[("scope", "read:user user:email")])
        .await;
    let code = query_of(&loc)["code"].clone();
    // GitHub's token endpoint: client id/secret in the body, form answer by default.
    let r = fx
        .http
        .post(format!("{}/github/login/oauth/access_token", fx.base))
        .form(&[
            ("client_id", CLIENT),
            ("client_secret", SECRET),
            ("code", &code),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body = r.text().await.unwrap();
    let f: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let token = f["access_token"].clone();
    assert!(token.starts_with("gho_"), "{body}");
    assert_eq!(f["token_type"], "bearer");
    let user: Value = fx
        .http
        .get(format!("{}/github/user", fx.base))
        .header("authorization", format!("token {token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(user["login"], "bob");
    assert!(user["id"].as_u64().is_some());
    let emails: Value = fx
        .http
        .get(format!("{}/github/user/emails", fx.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(emails[0]["email"], "bob@example.test");
    assert_eq!(emails[0]["primary"], true);
    // A spent code: GitHub answers 200 with an error.
    let r: Value = fx
        .http
        .post(format!("{}/github/login/oauth/access_token", fx.base))
        .header("accept", "application/json")
        .form(&[
            ("client_id", CLIENT),
            ("client_secret", SECRET),
            ("code", &code),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["error"], "bad_verification_code");
}

fn fault(kind: FaultKind) -> Fault {
    Fault {
        kind,
        client: None,
        times: 1,
        delay_ms: 300,
    }
}

#[tokio::test]
async fn faults_on_demand() {
    let fx = start(OidcConfig::dev_default()).await;
    let jwks = fx.jwks(Preset::Generic).await;
    let id_token = |t: &Value| t["id_token"].as_str().unwrap().to_owned();

    fx.idp.add_fault(fault(FaultKind::ExpiredToken));
    let (_, t) = fx.code_flow(Preset::Generic).await;
    let c = verify_jwt(&id_token(&t), &jwks).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(c["exp"].as_u64().unwrap() < now, "expired");
    // Used up: the next login is fine.
    let (_, t) = fx.code_flow(Preset::Generic).await;
    assert!(
        verify_jwt(&id_token(&t), &jwks).unwrap()["exp"]
            .as_u64()
            .unwrap()
            > now
    );

    fx.idp.add_fault(fault(FaultKind::BadSignature));
    let (_, t) = fx.code_flow(Preset::Generic).await;
    assert!(verify_jwt(&id_token(&t), &jwks).is_err());

    fx.idp.add_fault(fault(FaultKind::WrongAudience));
    let (_, t) = fx.code_flow(Preset::Generic).await;
    assert_ne!(decode_claims(&id_token(&t)).unwrap()["aud"], CLIENT);

    fx.idp.add_fault(fault(FaultKind::WrongIssuer));
    let (_, t) = fx.code_flow(Preset::Generic).await;
    assert_ne!(
        decode_claims(&id_token(&t)).unwrap()["iss"],
        format!("{}/generic", fx.base)
    );

    fx.idp.add_fault(fault(FaultKind::MissingEmail));
    let (_, t) = fx.code_flow(Preset::Generic).await;
    assert!(decode_claims(&id_token(&t)).unwrap().get("email").is_none());
    let ui: Value = fx
        .http
        .get(format!("{}/generic/userinfo", fx.base))
        .bearer_auth(t["access_token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ui.get("email").is_none(), "{ui}");

    let (_, t) = fx.code_flow(Preset::Generic).await;
    fx.idp.add_fault(fault(FaultKind::RevokedRefreshToken));
    let rt = t["refresh_token"].as_str().unwrap();
    let (s, e) = fx
        .token(
            Preset::Generic,
            &[("grant_type", "refresh_token"), ("refresh_token", rt)],
        )
        .await;
    assert_eq!((s, e["error"].as_str()), (400, Some("invalid_grant")));

    // Consent denied: no login page, an error redirect.
    fx.idp.add_fault(Fault {
        client: Some(CLIENT.into()),
        ..fault(FaultKind::ConsentDenied)
    });
    let r = fx
        .http
        .get(format!("{}/generic/authorize", fx.base))
        .query(&[
            ("client_id", CLIENT),
            ("redirect_uri", REDIRECT),
            ("scope", "openid"),
        ])
        .send()
        .await
        .unwrap();
    assert!(
        r.headers()["location"]
            .to_str()
            .unwrap()
            .contains("error=access_denied")
    );

    // Slow token endpoint.
    fx.idp.add_fault(fault(FaultKind::SlowToken));
    let t0 = Instant::now();
    let (s, _) = fx
        .token(Preset::Generic, &[("grant_type", "client_credentials")])
        .await;
    assert_eq!(s, 200);
    assert!(t0.elapsed() >= Duration::from_millis(300));

    fx.idp.add_fault(fault(FaultKind::TokenError));
    let (s, e) = fx
        .token(Preset::Generic, &[("grant_type", "client_credentials")])
        .await;
    assert_eq!(
        (s, e["error"].as_str()),
        (503, Some("temporarily_unavailable"))
    );
    assert!(fx.idp.faults().is_empty(), "every one-shot fault was used");
}

#[tokio::test]
async fn admin_api_and_signing_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("oidc-keys/p1.der");
    let mk = || OidcOptions {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        config: OidcConfig::dev_default(),
        key_file: Some(key.clone()),
    };
    let (_h1, a) = serve_oidc(mk()).await.unwrap();
    let (_h2, b) = serve_oidc(mk()).await.unwrap();
    assert_eq!(a.jwks(), b.jwks(), "the project's key is reused");

    let fx = start(OidcConfig::dev_default()).await;
    let r: Value = fx
        .http
        .post(format!("{}/_rigel/faults", fx.base))
        .json(&json!({"kind": "missing_email"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["kind"], "missing_email");
    let r: Value = fx
        .http
        .post(format!("{}/_rigel/login", fx.base))
        .json(&json!({"user": "bob", "preset": "google"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["claims"]["sub"], "bob");
    assert!(r["claims"].get("email").is_none());
    let payload = r["id_token"]
        .as_str()
        .unwrap()
        .split('.')
        .nth(1)
        .unwrap()
        .to_owned();
    assert!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .is_ok()
    );
}
