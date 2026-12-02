//! Google Cloud Pub/Sub over REST v1 (publish, pull, acknowledge). Authentication is an
//! OAuth2 service-account JWT-bearer exchange using the engine's JWT signer, a static
//! bearer token, or nothing (emulator).

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use rigel_model::{JwtAlgorithm, JwtAuth};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::wait::{BatchReceive, BoxFuture, Message};

/// OAuth2 scope requested for the access token.
pub const SCOPE: &str = "https://www.googleapis.com/auth/pubsub";
const DEFAULT_ENDPOINT: &str = "https://pubsub.googleapis.com";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// A service-account key file (the JSON downloaded from Google Cloud). `Debug` hides the key.
#[derive(Clone, Deserialize)]
pub struct ServiceAccount {
    /// `client_email`, used as `iss`.
    pub client_email: String,
    /// PEM private key.
    pub private_key: String,
    /// Key id, sent as the JWT `kid`.
    #[serde(default)]
    pub private_key_id: Option<String>,
    /// Token endpoint (also the JWT `aud`).
    #[serde(default)]
    pub token_uri: Option<String>,
    /// Project id, when present in the key file.
    #[serde(default)]
    pub project_id: Option<String>,
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccount")
            .field("client_email", &self.client_email)
            .field("private_key", &"***")
            .field("private_key_id", &self.private_key_id)
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

impl ServiceAccount {
    /// Parse a key file's JSON.
    pub fn from_json(s: &str) -> Result<Self> {
        serde_json::from_str(s).context("parsing service account JSON")
    }

    /// Read a key file (or the file named by `GOOGLE_APPLICATION_CREDENTIALS`).
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&s)
    }

    fn token_uri(&self) -> &str {
        self.token_uri.as_deref().unwrap_or(DEFAULT_TOKEN_URI)
    }

    /// The JWT assertion claims as of `now_secs`: `iss`, `scope`, `aud`, `iat`, `exp` (+1 h).
    pub fn claims(&self, now_secs: u64) -> Value {
        json!({
            "iss": self.client_email,
            "scope": SCOPE,
            "aud": self.token_uri(),
            "iat": now_secs,
            "exp": now_secs + 3600,
        })
    }

    /// The signed RS256 assertion for `now_secs`.
    pub fn assertion(&self, now_secs: u64) -> Result<String> {
        let header = self
            .private_key_id
            .as_ref()
            .map(|k| json!({"kid": k}).to_string())
            .unwrap_or_default();
        rigel_engine::auth::jwt::encode(&JwtAuth {
            algorithm: JwtAlgorithm::RS256,
            secret: self.private_key.clone(),
            header,
            payload: self.claims(now_secs).to_string(),
            ..Default::default()
        })
        .map_err(|e| anyhow::anyhow!("signing service account JWT: {e}"))
    }
}

/// How requests are authenticated.
#[derive(Clone)]
pub enum PubSubAuth {
    /// No `Authorization` header (emulator).
    None,
    /// A ready access token (`gcloud auth print-access-token`).
    Bearer(String),
    /// Exchange a signed JWT for an access token, cached until shortly before expiry.
    ServiceAccount(ServiceAccount),
}

impl std::fmt::Debug for PubSubAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Bearer(_) => f.write_str("Bearer(***)"),
            Self::ServiceAccount(s) => write!(f, "ServiceAccount({s:?})"),
        }
    }
}

/// A Pub/Sub REST client.
#[derive(Clone)]
pub struct PubSubClient {
    project: String,
    endpoint: String,
    auth: PubSubAuth,
    http: reqwest::Client,
    token: Arc<Mutex<Option<(String, u64)>>>,
    clock: fn() -> SystemTime,
}

impl std::fmt::Debug for PubSubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PubSubClient")
            .field("project", &self.project)
            .field("endpoint", &self.endpoint)
            .field("auth", &self.auth)
            .finish()
    }
}

/// A message to publish.
#[derive(Debug, Clone, Default)]
pub struct PubSubPublish {
    /// Payload bytes (base64-encoded on the wire).
    pub data: Vec<u8>,
    /// Message attributes.
    pub attributes: Vec<(String, String)>,
    /// Ordering key.
    pub ordering_key: Option<String>,
}

impl PubSubClient {
    /// A client for `project`, talking to `https://pubsub.googleapis.com`.
    pub fn new(project: &str, auth: PubSubAuth) -> Result<Self> {
        Ok(Self {
            project: project.to_owned(),
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            auth,
            http: crate::http()?,
            token: Arc::default(),
            clock: SystemTime::now,
        })
    }

    /// Override the endpoint (emulator: `http://localhost:8085`).
    pub fn endpoint(mut self, url: impl Into<String>) -> Self {
        self.endpoint = url.into().trim_end_matches('/').to_owned();
        self
    }

    /// Replace the clock (tests).
    pub fn clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    fn now_secs(&self) -> u64 {
        (self.clock)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    async fn access_token(&self) -> Result<Option<String>> {
        let sa = match &self.auth {
            PubSubAuth::None => return Ok(None),
            PubSubAuth::Bearer(t) => return Ok(Some(t.clone())),
            PubSubAuth::ServiceAccount(sa) => sa,
        };
        let now = self.now_secs();
        if let Ok(g) = self.token.lock()
            && let Some((t, exp)) = g.as_ref()
            && *exp > now + 60
        {
            return Ok(Some(t.clone()));
        }
        let assertion = sa.assertion(now)?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion)
            .finish();
        let resp = self
            .http
            .post(sa.token_uri())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await
            .context("requesting a Google access token")?;
        let status = resp.status();
        let body = resp.bytes().await?;
        if !status.is_success() {
            bail!(
                "Google token endpoint returned {status}: {}",
                crate::excerpt(&body)
            );
        }
        let v: Value = serde_json::from_slice(&body).context("token response is not JSON")?;
        let t = v["access_token"]
            .as_str()
            .context("token response has no access_token")?
            .to_owned();
        let exp = now + v["expires_in"].as_u64().unwrap_or(3600);
        if let Ok(mut g) = self.token.lock() {
            *g = Some((t.clone(), exp));
        }
        Ok(Some(t))
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let url = format!("{}/v1/{path}", self.endpoint);
        let mut rb = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&body)?);
        if let Some(t) = self.access_token().await? {
            rb = rb.bearer_auth(t);
        }
        let resp = rb.send().await.with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let msg = v["error"]["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| crate::excerpt(&bytes));
            bail!("Pub/Sub {path} failed ({status}): {msg}");
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).context("Pub/Sub response is not JSON")
    }

    fn topic_path(&self, topic: &str) -> String {
        if topic.starts_with("projects/") {
            topic.to_owned()
        } else {
            format!("projects/{}/topics/{topic}", self.project)
        }
    }

    fn sub_path(&self, sub: &str) -> String {
        if sub.starts_with("projects/") {
            sub.to_owned()
        } else {
            format!("projects/{}/subscriptions/{sub}", self.project)
        }
    }

    /// Publish messages; returns their ids.
    pub async fn publish(&self, topic: &str, msgs: &[PubSubPublish]) -> Result<Vec<String>> {
        let list: Vec<Value> = msgs
            .iter()
            .map(|m| {
                let mut o = Map::new();
                o.insert("data".into(), crate::b64(&m.data).into());
                if !m.attributes.is_empty() {
                    let a: Map<String, Value> = m
                        .attributes
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone().into()))
                        .collect();
                    o.insert("attributes".into(), a.into());
                }
                if let Some(k) = &m.ordering_key {
                    o.insert("orderingKey".into(), k.clone().into());
                }
                Value::Object(o)
            })
            .collect();
        let r = self
            .post(
                &format!("{}:publish", self.topic_path(topic)),
                json!({ "messages": list }),
            )
            .await?;
        Ok(r["messageIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect())
    }

    /// Pull up to `max` messages. The server holds the request open until one arrives or it
    /// gives up; the caller bounds the wait. Messages carry their `ackId` in `Message::ack`.
    pub async fn pull(&self, subscription: &str, max: u32) -> Result<Vec<Message>> {
        let sub = self.sub_path(subscription);
        let r = self
            .post(&format!("{sub}:pull"), json!({ "maxMessages": max.max(1) }))
            .await?;
        let mut out = Vec::new();
        for rm in r["receivedMessages"].as_array().into_iter().flatten() {
            let m = &rm["message"];
            let data = match m["data"].as_str() {
                Some(d) => crate::unb64(d)?,
                None => Vec::new(),
            };
            let mut msg = Message::new(sub.clone(), Bytes::from(data));
            msg.id = m["messageId"].as_str().map(str::to_owned);
            msg.key = m["orderingKey"]
                .as_str()
                .filter(|k| !k.is_empty())
                .map(str::to_owned);
            msg.ack = rm["ackId"].as_str().map(str::to_owned);
            if let Some(a) = m["attributes"].as_object() {
                for (k, v) in a {
                    if let Some(v) = v.as_str() {
                        msg.headers.push((k.clone(), v.to_owned()));
                    }
                }
            }
            if let Some(t) = m["publishTime"].as_str() {
                msg.headers.push(("publishTime".into(), t.to_owned()));
            }
            out.push(msg);
        }
        Ok(out)
    }

    /// Acknowledge messages by ack id.
    pub async fn acknowledge(&self, subscription: &str, ack_ids: &[String]) -> Result<()> {
        if ack_ids.is_empty() {
            return Ok(());
        }
        let sub = self.sub_path(subscription);
        self.post(&format!("{sub}:acknowledge"), json!({ "ackIds": ack_ids }))
            .await
            .map(drop)
    }

    /// A [`BatchReceive`] over `subscription` that acknowledges what it pulls.
    pub fn consumer(&self, subscription: &str) -> PubSubConsumer {
        PubSubConsumer {
            client: self.clone(),
            subscription: subscription.to_owned(),
            ack: true,
        }
    }
}

/// Pulls one subscription; plug into [`crate::BatchSource`].
#[derive(Debug)]
pub struct PubSubConsumer {
    client: PubSubClient,
    subscription: String,
    /// Acknowledge messages after pulling them.
    pub ack: bool,
}

impl BatchReceive for PubSubConsumer {
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async move {
            // `pull` has no wait-time parameter; bound it so the caller's deadline is honored.
            let msgs = match tokio::time::timeout(
                wait.max(Duration::from_secs(1)),
                self.client.pull(&self.subscription, 10),
            )
            .await
            {
                Ok(r) => r?,
                Err(_) => return Ok(Vec::new()),
            };
            let ids: Vec<String> = msgs.iter().filter_map(|m| m.ack.clone()).collect();
            if self.ack {
                self.client.acknowledge(&self.subscription, &ids).await?;
            }
            Ok(msgs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A throwaway 2048-bit RSA key generated for these tests only.
    const TEST_KEY: &str = include_str!("../tests/test_rsa_key.pem");

    fn sa(token_uri: &str) -> ServiceAccount {
        ServiceAccount {
            client_email: "svc@proj.iam.gserviceaccount.com".into(),
            private_key: TEST_KEY.into(),
            private_key_id: Some("kid-1".into()),
            token_uri: Some(token_uri.into()),
            project_id: None,
        }
    }

    fn fixed() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn decode_part(jwt: &str, i: usize) -> Value {
        let p = jwt.split('.').nth(i).unwrap();
        serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(p)
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn debug_never_shows_keys_or_tokens() {
        let s = sa("http://x");
        let c = PubSubClient::new("p", PubSubAuth::ServiceAccount(s)).unwrap();
        let d = format!("{c:?} {:?}", PubSubAuth::Bearer("ya29.secret".into()));
        assert!(!d.contains("BEGIN") && !d.contains("ya29.secret"), "{d}");
    }

    #[test]
    fn assertion_has_the_documented_claims() {
        let jwt = sa("https://oauth2.googleapis.com/token")
            .assertion(1_700_000_000)
            .unwrap();
        let header = decode_part(&jwt, 0);
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["kid"], "kid-1");
        let c = decode_part(&jwt, 1);
        assert_eq!(c["iss"], "svc@proj.iam.gserviceaccount.com");
        assert_eq!(c["scope"], SCOPE);
        assert_eq!(c["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(c["iat"], 1_700_000_000u64);
        assert_eq!(c["exp"], 1_700_003_600u64);
    }

    #[tokio::test]
    async fn publish_exchanges_the_jwt_once_and_sends_the_bearer_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"access_token": "ya29.test", "expires_in": 3600, "token_type": "Bearer"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/projects/proj/topics/orders:publish"))
            .and(header("authorization", "Bearer ya29.test"))
            .and(body_json(json!({"messages": [
                {"data": "aGk=", "attributes": {"k": "v"}, "orderingKey": "o"}
            ]})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"messageIds": ["11", "12"]})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let c = PubSubClient::new(
            "proj",
            PubSubAuth::ServiceAccount(sa(&format!("{}/token", server.uri()))),
        )
        .unwrap()
        .endpoint(server.uri())
        .clock(fixed);
        let m = PubSubPublish {
            data: b"hi".to_vec(),
            attributes: vec![("k".into(), "v".into())],
            ordering_key: Some("o".into()),
        };
        assert_eq!(
            c.publish("orders", std::slice::from_ref(&m)).await.unwrap(),
            ["11", "12"]
        );
        c.publish("orders", &[m]).await.unwrap(); // second call reuses the cached token

        let reqs = server.received_requests().await.unwrap();
        let form: Vec<(String, String)> = url::form_urlencoded::parse(&reqs[0].body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            form[0],
            (
                "grant_type".into(),
                "urn:ietf:params:oauth:grant-type:jwt-bearer".into()
            )
        );
        let claims = decode_part(&form[1].1, 1);
        assert_eq!(claims["aud"], format!("{}/token", server.uri()));
        assert_eq!(claims["iat"], 1_700_000_000u64);
    }

    #[tokio::test]
    async fn pull_decodes_and_consumer_acknowledges() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:pull"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"receivedMessages": [{
                    "ackId": "ack-1",
                    "message": {"data": "eyJhIjoxfQ==", "messageId": "m1", "attributes": {"t": "x"},
                                "orderingKey": "k", "publishTime": "2024-01-01T00:00:00Z"}
                }]})),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:acknowledge"))
            .and(body_json(json!({"ackIds": ["ack-1"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let c = PubSubClient::new("proj", PubSubAuth::None)
            .unwrap()
            .endpoint(server.uri());
        let mut src = crate::BatchSource::new(c.consumer("s1"), Duration::from_secs(1));
        let m = crate::wait_for_message(
            &mut src,
            &crate::MessageFilter {
                json_path: Some(("$.a".into(), json!(1))),
                header: Some(("t".into(), Some("x".into()))),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(m.id.as_deref(), Some("m1"));
        assert_eq!(m.key.as_deref(), Some("k"));
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.headers.get("authorization").is_none())
        );
    }

    #[tokio::test]
    async fn api_errors_surface_the_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_json(
                json!({"error": {"code": 404, "message": "Resource not found (resource=orders)."}}),
            ))
            .mount(&server)
            .await;
        let c = PubSubClient::new("proj", PubSubAuth::Bearer("t".into()))
            .unwrap()
            .endpoint(server.uri());
        let e = c
            .publish("orders", &[PubSubPublish::default()])
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("Resource not found"), "{e}");
    }
}
