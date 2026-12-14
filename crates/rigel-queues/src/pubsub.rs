//! Google Cloud Pub/Sub over REST v1 (publish, pull, acknowledge, modifyAckDeadline).
//! Authentication is an OAuth2 service-account JWT-bearer exchange using the engine's JWT
//! signer, a static bearer token, or nothing (emulator).

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::wait::{BatchReceive, BoxFuture, Browsed, MAX_BROWSE, Message};

/// OAuth2 scope requested for the access token.
pub const SCOPE: &str = "https://www.googleapis.com/auth/pubsub";
pub use rigel_engine::auth::cloud::ServiceAccount;
const DEFAULT_ENDPOINT: &str = "https://pubsub.googleapis.com";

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

    /// The URL every call goes to, for host checks before the first call.
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint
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
        let assertion = sa.assertion(SCOPE, now)?;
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

    /// modifyAckDeadline: set the ack deadline of the given messages to `seconds`. `0` is a
    /// negative acknowledgement: the messages are redelivered at once.
    pub async fn modify_ack_deadline(
        &self,
        subscription: &str,
        ack_ids: &[String],
        seconds: u32,
    ) -> Result<()> {
        if ack_ids.is_empty() {
            return Ok(());
        }
        let sub = self.sub_path(subscription);
        // The API takes at most 2500 ack ids per call; stay well under it.
        for chunk in ack_ids.chunks(500) {
            self.post(
                &format!("{sub}:modifyAckDeadline"),
                json!({ "ackIds": chunk, "ackDeadlineSeconds": seconds }),
            )
            .await
            .context("Pub/Sub could not release the messages")?;
        }
        Ok(())
    }

    /// "Receive N": pull up to `n` messages (at most [`MAX_BROWSE`]), each pull bounded by
    /// `wait`, then release them all at once (`modifyAckDeadline` 0). Nothing is
    /// acknowledged, but every pull counts as a delivery attempt toward a dead-letter policy.
    pub async fn receive_n(&self, subscription: &str, n: u32, wait: Duration) -> Result<Browsed> {
        let n = n.clamp(1, MAX_BROWSE) as usize;
        let mut out = Browsed::default();
        while out.messages.len() < n {
            let want = u32::try_from(n - out.messages.len()).unwrap_or(1);
            let pulled = tokio::time::timeout(
                wait.max(Duration::from_secs(1)),
                self.pull(subscription, want),
            )
            .await;
            match pulled {
                // Nothing arrived in time: the subscription is (for now) empty.
                Err(_) => break,
                Ok(Ok(b)) if b.is_empty() => break,
                Ok(Ok(b)) => out.messages.extend(b),
                Ok(Err(e)) if out.messages.is_empty() => return Err(e),
                Ok(Err(e)) => {
                    out.receive_error = Some(format!("{e:#}"));
                    break;
                }
            }
        }
        let ids: Vec<String> = out.messages.iter().filter_map(|m| m.ack.clone()).collect();
        out.release_error = self
            .modify_ack_deadline(subscription, &ids, 0)
            .await
            .err()
            .map(|e| format!("{e:#}"));
        Ok(out)
    }

    /// A [`BatchReceive`] over `subscription` for waits: when a wait ends, the matching
    /// message is acknowledged (`ack`, the default) and every other message it pulled is
    /// released at once (`modifyAckDeadline` 0).
    pub fn consumer(&self, subscription: &str) -> PubSubConsumer {
        PubSubConsumer {
            client: self.clone(),
            subscription: subscription.to_owned(),
            ack: true,
            held: Vec::new(),
        }
    }
}

/// Pulls one subscription for waits; plug into [`crate::BatchSource`].
#[derive(Debug)]
pub struct PubSubConsumer {
    client: PubSubClient,
    subscription: String,
    /// Acknowledge the matching message when a wait ends. Others are always released.
    pub ack: bool,
    /// Pulled and not settled yet (ack ids).
    held: Vec<String>,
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
            self.held.extend(msgs.iter().filter_map(|m| m.ack.clone()));
            Ok(msgs)
        })
    }

    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let matched = matched.and_then(|m| m.ack.clone());
        Box::pin(async move {
            let mut held = std::mem::take(&mut self.held);
            let mut acked = Ok(());
            if self.ack
                && let Some(a) = matched
                && let Some(ix) = held.iter().position(|h| *h == a)
            {
                held.remove(ix);
                acked = self.client.acknowledge(&self.subscription, &[a]).await;
            }
            let released = self
                .client
                .modify_ack_deadline(&self.subscription, &held, 0)
                .await;
            acked.and(released)
        })
    }

    fn releases_unread(&self) -> bool {
        true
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
            .assertion(SCOPE, 1_700_000_000)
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

    fn two() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"receivedMessages": [
            {"ackId": "ack-a", "message": {"data": "bm90IG1pbmU=", "messageId": "a"}},
            {"ackId": "ack-b", "message": {"data": "b3JkZXIgNw==", "messageId": "b"}}
        ]}))
    }

    fn emulator(server: &MockServer) -> PubSubClient {
        PubSubClient::new("proj", PubSubAuth::None)
            .unwrap()
            .endpoint(server.uri())
    }

    #[tokio::test]
    async fn receive_n_releases_with_deadline_zero_and_never_acks() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:pull"))
            .respond_with(two())
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:pull"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:modifyAckDeadline"))
            .and(body_json(
                json!({"ackIds": ["ack-a", "ack-b"], "ackDeadlineSeconds": 0}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:acknowledge"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(0)
            .mount(&server)
            .await;
        let b = emulator(&server)
            .receive_n("s1", 10, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(b.messages.len(), 2);
        assert_eq!(b.messages[1].text(), "order 7");
        assert!(b.release_error.is_none(), "{:?}", b.release_error);
    }

    #[tokio::test]
    async fn receive_n_reports_a_failed_release() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:pull"))
            .respond_with(two())
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:modifyAckDeadline"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_json(json!({"error": {"message": "permission denied"}})),
            )
            .mount(&server)
            .await;
        let b = emulator(&server)
            .receive_n("s1", 2, Duration::from_secs(1))
            .await
            .unwrap();
        let e = b.release_error.unwrap();
        assert!(e.contains("permission denied"), "{e}");
    }

    #[tokio::test]
    async fn a_wait_acks_only_the_match_and_releases_the_rest() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:pull"))
            .respond_with(two())
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:acknowledge"))
            .and(body_json(json!({"ackIds": ["ack-b"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/projects/proj/subscriptions/s1:modifyAckDeadline"))
            .and(body_json(
                json!({"ackIds": ["ack-a"], "ackDeadlineSeconds": 0}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let mut src =
            crate::BatchSource::new(emulator(&server).consumer("s1"), Duration::from_secs(1));
        let f = crate::MessageFilter {
            body_contains: Some("order".into()),
            ..Default::default()
        };
        let m = crate::wait_for_message(&mut src, &f, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(m.id.as_deref(), Some("b"));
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
