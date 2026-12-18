//! Signed client assertions end to end, offline (ADR 0044): Rigel's engine signs, the
//! fake identity provider verifies and issues the token. Keys and certificates are
//! generated at test time and never leave the test.

use std::net::SocketAddr;
use std::sync::Arc;

use rigel_capture::oidc::{Idp, OidcConfig, OidcOptions, Preset, serve_oidc};
use rigel_engine::HttpClient;
use rigel_engine::auth::{AuthContext, TokenCache, oauth2, resolve};
use rigel_model::{Auth, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant};
use rigel_script::VariableScopes;

/// A throwaway P-256 key: (private key + certificate PEM, certificate PEM).
fn key_and_cert() -> (String, String) {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["app".into()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    (format!("{}{}", kp.serialize_pem(), cert.pem()), cert.pem())
}

fn config(public_key: &str) -> OidcConfig {
    OidcConfig::parse(&format!(
        r#"
[[clients]]
id = "key-app"
public_key = """
{public_key}"""

[[clients]]
id = "rigel-dev-client"
secret = "rigel-dev-secret"

[[users]]
id = "alice"
email = "alice@example.test"
"#
    ))
    .unwrap()
}

async fn start(cfg: OidcConfig) -> (rigel_capture::ServerHandle, Arc<Idp>) {
    serve_oidc(OidcOptions {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        config: cfg,
        key_file: None,
    })
    .await
    .unwrap()
}

fn resolved(cfg: OAuth2Auth, key_pem: &str) -> OAuth2Auth {
    let mut vars = VariableScopes::default();
    vars.environment.insert("APP_CERT".into(), key_pem.into());
    match resolve(&Auth::OAuth2(Box::new(cfg)), &vars) {
        Auth::OAuth2(c) => *c,
        _ => unreachable!(),
    }
}

async fn fetch(cfg: &OAuth2Auth) -> Result<oauth2::NewToken, String> {
    let http = HttpClient::default();
    let tokens = TokenCache::default();
    let ctx = AuthContext {
        http: &http,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard: None,
    };
    oauth2::get_new_token(cfg, &ctx)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn private_key_jwt_client_credentials_against_the_fake_idp() {
    let (key, cert) = key_and_cert();
    let (_h, idp) = start(config(&cert)).await;
    let cfg = resolved(
        OAuth2Auth {
            token_url: idp.url(&Preset::Entra.endpoints().token),
            client_id: "key-app".into(),
            client_auth: OAuth2ClientAuth::PrivateKeyJwt,
            client_key_var: Some("APP_CERT".into()),
            scope: Some("api://graph/.default".into()),
            ..Default::default()
        },
        &key,
    );
    let t = fetch(&cfg).await.unwrap();
    let info = idp.introspect(&t.access_token);
    assert_eq!(info["active"], true);
    assert_eq!(info["client_id"], "key-app");
    assert_eq!(info["scope"], "api://graph/.default");
    // A second request signs a fresh assertion (new jti): accepted too.
    assert!(fetch(&cfg).await.is_ok());

    // Another key, same client id: the registered certificate does not match.
    let (other, _) = key_and_cert();
    let mut wrong = cfg.clone();
    wrong.resolved_key = None;
    let e = fetch(&resolved(wrong, &other)).await.unwrap_err();
    assert!(e.contains("invalid_client"), "{e}");
    assert!(!e.contains("BEGIN"), "{e}");

    // An audience the provider does not accept.
    let mut aud = cfg.clone();
    aud.assertion_audience = Some("https://elsewhere.example/token".into());
    let e = fetch(&aud).await.unwrap_err();
    assert!(e.contains("aud"), "{e}");
}

#[tokio::test]
async fn jwt_bearer_grant_against_the_fake_idp() {
    let (key, cert) = key_and_cert();
    let (_h, idp) = start(config(&cert)).await;
    let base = OAuth2Auth {
        grant: OAuth2Grant::JwtBearer,
        token_url: idp.url(&Preset::Google.endpoints().token),
        client_id: "key-app".into(),
        client_key_var: Some("APP_CERT".into()),
        scope: Some("https://www.googleapis.com/auth/cloud-platform".into()),
        ..Default::default()
    };
    // As the service account itself.
    let t = fetch(&resolved(base.clone(), &key)).await.unwrap();
    let info = idp.introspect(&t.access_token);
    assert_eq!(info["client_id"], "key-app");
    assert_eq!(info["sub"], "key-app");
    assert_eq!(
        info["scope"],
        "https://www.googleapis.com/auth/cloud-platform"
    );
    // Impersonating a test user (domain-wide delegation).
    let mut as_alice = base.clone();
    as_alice.subject = Some("alice@example.test".into());
    let t = fetch(&resolved(as_alice, &key)).await.unwrap();
    assert_eq!(idp.introspect(&t.access_token)["sub"], "alice");
    // An unknown subject is refused.
    let mut nobody = base;
    nobody.subject = Some("mallory@example.test".into());
    let e = fetch(&resolved(nobody, &key)).await.unwrap_err();
    assert!(e.contains("invalid_grant"), "{e}");
}

#[test]
fn a_registered_private_key_is_refused() {
    let (key, _) = key_and_cert();
    let e = OidcConfig::parse(&format!(
        "[[clients]]\nid = \"x\"\npublic_key = \"\"\"\n{key}\"\"\"\n"
    ))
    .unwrap_err();
    assert!(e.contains("private key"), "{e}");
}
