//! Provider request shapes, auth, JSON key extraction, caching and error hygiene,
//! against local wiremock servers with a fixed clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rigel_secrets::providers::aws::AwsConfig;
use rigel_secrets::providers::azure::AzureConfig;
use rigel_secrets::providers::gcp::GcpConfig;
use rigel_secrets::providers::vault::{VaultConfig, VaultLogin};
use rigel_secrets::{Config, SecretsResolver};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_KEY: &str = include_str!("../../rigel-queues/tests/test_rsa_key.pem");

/// Exact header match (wiremock's `header` splits values on commas).
struct ExactHeader(&'static str, String);

impl wiremock::Match for ExactHeader {
    fn matches(&self, req: &wiremock::Request) -> bool {
        req.headers
            .get(self.0)
            .is_some_and(|v| v.to_str().ok() == Some(self.1.as_str()))
    }
}

fn fixed() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn resolver(cfg: Config) -> SecretsResolver {
    SecretsResolver::new(Config { now: fixed, ..cfg }).unwrap()
}

fn vault_cfg(server: &MockServer) -> VaultConfig {
    VaultConfig {
        addr: Some(server.uri()),
        token: Some("s.root-token".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn vault_kv2_path_namespace_and_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/secret/data/app"))
        .and(header("x-vault-token", "s.root-token"))
        .and(header("x-vault-namespace", "team-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"data": {"db_password": "hunter2-vault", "user": "u"}, "metadata": {"version": 2}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: VaultConfig {
            namespace: Some("team-a".into()),
            ..vault_cfg(&server)
        },
        ..Default::default()
    });
    let v = r.get("vault://secret/data/app#db_password").await.unwrap();
    assert_eq!(v, "hunter2-vault");
    // Cached: no second request (expect(1) is verified when the server drops).
    assert_eq!(
        r.get("vault://secret/data/app#db_password").await.unwrap(),
        "hunter2-vault"
    );
    // A different key is a different reference (and a second fetch), so use a fresh server
    // check below; here just confirm whole-object access works from the cache path.
}

#[tokio::test]
async fn vault_kv1_and_reference_namespace() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/kv/app"))
        .and(header("x-vault-namespace", "from-ref"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"k": "v1-value"}})))
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: VaultConfig {
            namespace: Some("default-ns".into()),
            ..vault_cfg(&server)
        },
        ..Default::default()
    });
    let v = r.get("vault://kv/app?namespace=from-ref#k").await.unwrap();
    assert_eq!(v, "v1-value");
}

#[tokio::test]
async fn vault_approle_login_then_read() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/approle/login"))
        .and(body_json(json!({"role_id": "rid", "secret_id": "sid"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "s.approle-token", "lease_duration": 3600}
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("x-vault-token", "s.approle-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"data": {"a": "A", "b": "B"}, "metadata": {}}
        })))
        .expect(2)
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: VaultConfig {
            addr: Some(server.uri()),
            login: Some(VaultLogin::AppRole {
                role_id: "rid".into(),
                secret_id: "sid".into(),
                mount: "approle".into(),
            }),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(r.get("vault://secret/data/x#a").await.unwrap(), "A");
    // Second, different reference reuses the login token (login expect(1)).
    assert_eq!(r.get("vault://secret/data/x#b").await.unwrap(), "B");
}

#[tokio::test]
async fn vault_kubernetes_login_reads_the_service_account_jwt() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let jwt = dir.path().join("token");
    std::fs::write(&jwt, "k8s-sa-jwt\n").unwrap();
    Mock::given(method("POST"))
        .and(path("/v1/auth/kubernetes/login"))
        .and(body_json(json!({"role": "rigel", "jwt": "k8s-sa-jwt"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "s.k8s", "lease_duration": 600}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("x-vault-token", "s.k8s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"p": "kv"}})))
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: VaultConfig {
            addr: Some(server.uri()),
            login: Some(VaultLogin::Kubernetes {
                role: "rigel".into(),
                jwt_path: jwt,
                mount: "kubernetes".into(),
            }),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(r.get("vault://kv/x#p").await.unwrap(), "kv");
}

#[tokio::test]
async fn vault_token_file_is_used_when_no_token() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join(".vault-token");
    std::fs::write(&f, "s.from-file\n").unwrap();
    Mock::given(method("GET"))
        .and(header("x-vault-token", "s.from-file"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"p": "ok"}})))
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: VaultConfig {
            addr: Some(server.uri()),
            token_file: Some(f),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(r.get("vault://kv/x#p").await.unwrap(), "ok");
}

#[tokio::test]
async fn aws_sigv4_request_shape_at_a_fixed_time() {
    use rigel_engine::http::{PreparedBody, PreparedRequest};
    use rigel_script::Header;

    let server = MockServer::start().await;
    let url = format!("{}/", server.uri());
    // The expected Authorization header, computed with the engine signer for the same
    // request at the same instant.
    let mut req = PreparedRequest {
        method: "POST".into(),
        url: url.clone(),
        headers: vec![
            Header {
                key: "Content-Type".into(),
                value: "application/x-amz-json-1.1".into(),
            },
            Header {
                key: "X-Amz-Target".into(),
                value: "secretsmanager.GetSecretValue".into(),
            },
        ],
        body: PreparedBody::Bytes(bytes::Bytes::from(
            json!({"SecretId": "prod/db"}).to_string(),
        )),
    };
    let sig_cfg = rigel_model::AwsSigV4Auth {
        access_key: "AKIDEXAMPLE".into(),
        secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
        region: "us-east-1".into(),
        service: "secretsmanager".into(),
        session_token: Some("sess-tok".into()),
    };
    rigel_engine::auth::sigv4::sign(&sig_cfg, &mut req, fixed()).unwrap();
    let auth = req
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("authorization"))
        .unwrap()
        .value
        .clone();
    assert!(auth.contains("Credential=AKIDEXAMPLE/20231114/us-east-1/secretsmanager/aws4_request"));

    Mock::given(method("POST"))
        .and(path("/"))
        .and(ExactHeader("authorization", auth.clone()))
        .and(header("x-amz-date", "20231114T221320Z"))
        .and(header("x-amz-security-token", "sess-tok"))
        .and(header("x-amz-target", "secretsmanager.GetSecretValue"))
        .and(header("content-type", "application/x-amz-json-1.1"))
        .and(body_json(json!({"SecretId": "prod/db"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Name": "prod/db",
            "SecretString": "{\"password\":\"aws-pw-1\",\"user\":\"admin\"}"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let r = resolver(Config {
        aws: AwsConfig {
            endpoint: Some(server.uri()),
            region: None,
            credentials: Some(rigel_engine::auth::cloud::AwsCredentials {
                access_key: "AKIDEXAMPLE".into(),
                secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
                session_token: Some("sess-tok".into()),
            }),
        },
        ..Default::default()
    });
    let v = r
        .get("aws-sm://prod/db?region=us-east-1#password")
        .await
        .unwrap();
    assert_eq!(v, "aws-pw-1");
}

#[tokio::test]
async fn aws_plain_string_binary_and_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_json(json!({"SecretId": "plain"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"SecretString": "just-a-string"})),
        )
        .mount(&server)
        .await;
    let b64 = base64::engine::general_purpose::STANDARD.encode("binary-secret");
    Mock::given(method("POST"))
        .and(body_json(json!({"SecretId": "bin"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"SecretBinary": b64})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_json(json!({"SecretId": "missing"})))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "__type": "com.amazonaws.secretsmanager#ResourceNotFoundException",
            "message": "Secrets Manager can't find the specified secret. LEAKED-VALUE-1"
        })))
        .mount(&server)
        .await;
    let cfg = Config {
        aws: AwsConfig {
            endpoint: Some(server.uri()),
            region: Some("eu-west-1".into()),
            credentials: Some(rigel_engine::auth::cloud::AwsCredentials {
                access_key: "AK".into(),
                secret_key: "SK".into(),
                session_token: None,
            }),
        },
        ..Default::default()
    };
    let r = resolver(cfg);
    assert_eq!(r.get("aws-sm://plain").await.unwrap(), "just-a-string");
    assert_eq!(r.get("aws-sm://bin").await.unwrap(), "binary-secret");
    let e = r.get("aws-sm://missing").await.unwrap_err().message;
    assert!(
        e.contains("ResourceNotFoundException") && e.contains("400"),
        "{e}"
    );
    assert!(!e.contains("LEAKED-VALUE-1"), "{e}");
    // A key on a plain string secret fails without echoing the secret.
    let e = r.get("aws-sm://plain#k").await.unwrap_err().message;
    assert!(!e.contains("just-a-string"), "{e}");
}

#[tokio::test]
async fn azure_client_credentials_exchange_and_get_secret() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "az-token", "expires_in": 3599, "token_type": "Bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/secrets/db-password"))
        .and(query_param("api-version", "7.4"))
        .and(header("authorization", "Bearer az-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": "az-secret-1", "id": "https://v/secrets/db-password/abc"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/secrets/json-one/ver1"))
        .and(query_param("api-version", "7.4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": "{\"k\":\"inner\"}"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let r = resolver(Config {
        azure: AzureConfig {
            tenant_id: Some("tenant-1".into()),
            client_id: Some("cid".into()),
            client_secret: Some("csecret".into()),
            authority: Some(server.uri()),
            vault_endpoint: Some(server.uri()),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        r.get("azure-kv://my-vault/db-password").await.unwrap(),
        "az-secret-1"
    );
    // The token is reused for the next secret (token endpoint expect(1)).
    assert_eq!(
        r.get("azure-kv://my-vault/json-one/ver1#k").await.unwrap(),
        "inner"
    );
    let token_req = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|q| q.url.path().ends_with("/token"))
        .unwrap();
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&token_req.body)
        .into_owned()
        .collect();
    let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("grant_type"), Some("client_credentials"));
    assert_eq!(get("client_id"), Some("cid"));
    assert_eq!(get("client_secret"), Some("csecret"));
    assert_eq!(get("scope"), Some("https://vault.azure.net/.default"));
}

#[tokio::test]
async fn azure_errors_have_status_and_code_not_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "Forbidden", "message": "caller lacks access LEAKED-2"}
        })))
        .mount(&server)
        .await;
    let r = resolver(Config {
        azure: AzureConfig {
            access_token: Some("t".into()),
            vault_endpoint: Some(server.uri()),
            ..Default::default()
        },
        ..Default::default()
    });
    let e = r.get("azure-kv://v/n").await.unwrap_err().message;
    assert!(e.contains("403") && e.contains("Forbidden"), "{e}");
    assert!(!e.contains("LEAKED-2"), "{e}");
}

fn sa(token_uri: &str) -> rigel_engine::auth::cloud::ServiceAccount {
    rigel_engine::auth::cloud::ServiceAccount {
        client_email: "svc@proj.iam.gserviceaccount.com".into(),
        private_key: TEST_KEY.into(),
        private_key_id: Some("kid-1".into()),
        token_uri: Some(token_uri.into()),
        project_id: None,
    }
}

fn jwt_part(jwt: &str, i: usize) -> Value {
    let p = jwt.split('.').nth(i).unwrap();
    serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(p)
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn gcp_service_account_jwt_exchange_and_access() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.gcp", "expires_in": 3599
        })))
        .expect(1)
        .mount(&server)
        .await;
    let payload = base64::engine::general_purpose::STANDARD.encode("{\"pw\":\"gcp-pw-1\"}");
    Mock::given(method("GET"))
        .and(path("/v1/projects/p/secrets/db/versions/latest:access"))
        .and(header("authorization", "Bearer ya29.gcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "projects/1/secrets/db/versions/3", "payload": {"data": payload}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let r = resolver(Config {
        gcp: GcpConfig {
            endpoint: Some(server.uri()),
            service_account: Some(sa(&format!("{}/token", server.uri()))),
            access_token: None,
        },
        ..Default::default()
    });
    let v = r
        .get("gcp-sm://projects/p/secrets/db/versions/latest#pw")
        .await
        .unwrap();
    assert_eq!(v, "gcp-pw-1");

    let req = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|q| q.url.path() == "/token")
        .unwrap();
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
        .into_owned()
        .collect();
    assert_eq!(
        form.iter().find(|(k, _)| k == "grant_type").unwrap().1,
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    let assertion = &form.iter().find(|(k, _)| k == "assertion").unwrap().1;
    assert_eq!(jwt_part(assertion, 0)["alg"], "RS256");
    assert_eq!(jwt_part(assertion, 0)["kid"], "kid-1");
    let c = jwt_part(assertion, 1);
    assert_eq!(c["iss"], "svc@proj.iam.gserviceaccount.com");
    assert_eq!(c["scope"], "https://www.googleapis.com/auth/cloud-platform");
    assert_eq!(c["aud"], format!("{}/token", server.uri()));
    assert_eq!(c["iat"], 1_700_000_000u64);
    assert_eq!(c["exp"], 1_700_003_600u64);
}

#[tokio::test]
async fn gcp_defaults_to_latest_version() {
    let server = MockServer::start().await;
    let payload = base64::engine::general_purpose::STANDARD.encode("plain-gcp");
    Mock::given(method("GET"))
        .and(path("/v1/projects/p/secrets/s/versions/latest:access"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"payload": {"data": payload}})),
        )
        .mount(&server)
        .await;
    let r = resolver(Config {
        gcp: GcpConfig {
            endpoint: Some(server.uri()),
            service_account: None,
            access_token: Some("t".into()),
        },
        ..Default::default()
    });
    assert_eq!(
        r.get("gcp-sm://projects/p/secrets/s").await.unwrap(),
        "plain-gcp"
    );
}

static CLOCK: AtomicU64 = AtomicU64::new(1_700_000_000);
fn ticking() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(CLOCK.load(Ordering::SeqCst))
}

#[tokio::test]
async fn cache_serves_within_ttl_and_refetches_after() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/kv/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"k": "v"}})))
        .expect(2)
        .mount(&server)
        .await;
    let r = SecretsResolver::new(Config {
        vault: vault_cfg(&server),
        ttl: Duration::from_secs(60),
        now: ticking,
        ..Default::default()
    })
    .unwrap();
    for _ in 0..3 {
        assert_eq!(r.get("vault://kv/a#k").await.unwrap(), "v");
    }
    CLOCK.fetch_add(61, Ordering::SeqCst);
    assert_eq!(r.get("vault://kv/a#k").await.unwrap(), "v");
    assert_eq!(r.cached_values(), vec!["v".to_string()]);
}

#[tokio::test]
async fn vault_errors_name_status_not_values() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "errors": ["permission denied LEAKED-3"]
        })))
        .mount(&server)
        .await;
    let r = resolver(Config {
        vault: vault_cfg(&server),
        ..Default::default()
    });
    let e = r.get("vault://secret/data/x#k").await.unwrap_err().message;
    assert!(
        e.contains("403") && !e.contains("LEAKED-3") && !e.contains("s.root-token"),
        "{e}"
    );
    let e = r.get("vault://secret/data/x").await.unwrap_err().message;
    assert!(!e.contains("LEAKED-3"), "{e}");
    // Missing credentials / unknown scheme.
    let none = resolver(Config::default());
    assert!(none.get("vault://a/b").await.is_err());
    assert!(none.get("nope://a").await.is_err());
}

#[tokio::test]
async fn env_provider_and_debug_hides_secrets() {
    let r = resolver(Config {
        vault: VaultConfig {
            token: Some("s.top-secret-token".into()),
            ..Default::default()
        },
        azure: AzureConfig {
            client_secret: Some("az-client-secret".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    let d = format!("{r:?}");
    assert!(
        !d.contains("top-secret-token") && !d.contains("az-client-secret"),
        "{d}"
    );
    assert!(r.get("env://RIGEL_TEST_DEFINITELY_UNSET").await.is_err());
}
