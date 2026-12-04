//! Azure Service Bus over its REST API: send, peek-lock receive, complete and abandon, with
//! Shared Access Signature (SAS) tokens. Queues use the entity name `queue`; topic
//! subscriptions use `topic/subscriptions/sub`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;

use crate::wait::{BatchReceive, BoxFuture, Browsed, MAX_BROWSE, Message};

/// Percent-encode everything except RFC 3986 unreserved characters.
fn pct(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Build a SAS token for `resource_uri` valid until `expiry` (Unix seconds):
/// `SharedAccessSignature sr=<enc uri>&sig=<enc base64 hmac>&se=<expiry>&skn=<key name>`,
/// where the HMAC-SHA256 (keyed with the raw key string) covers `<enc uri>\n<expiry>`.
pub fn sas_token(resource_uri: &str, key_name: &str, key: &str, expiry: u64) -> String {
    let sr = pct(resource_uri);
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(format!("{sr}\n{expiry}").as_bytes());
    let sig = crate::b64(&mac.finalize().into_bytes());
    format!(
        "SharedAccessSignature sr={sr}&sig={}&se={expiry}&skn={key_name}",
        pct(&sig)
    )
}

/// Namespace address plus SAS key. `Debug` hides the key.
#[derive(Clone, PartialEq, Eq)]
pub struct ServiceBusConfig {
    /// Base URL, e.g. `https://myns.servicebus.windows.net` (or an emulator URL).
    pub endpoint: String,
    /// SAS policy name.
    pub key_name: String,
    /// SAS policy key.
    pub key: String,
}

impl std::fmt::Debug for ServiceBusConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceBusConfig")
            .field("endpoint", &self.endpoint)
            .field("key_name", &self.key_name)
            .field("key", &"***")
            .finish()
    }
}

impl ServiceBusConfig {
    /// Parse `Endpoint=sb://ns.servicebus.windows.net/;SharedAccessKeyName=..;SharedAccessKey=..`.
    pub fn from_connection_string(cs: &str) -> Result<Self> {
        let (mut ep, mut name, mut key) = (None, None, None);
        for part in cs.split(';').filter(|p| !p.trim().is_empty()) {
            let (k, v) = part
                .split_once('=')
                .context("malformed connection string")?;
            match k.trim() {
                "Endpoint" => ep = Some(v.trim().to_owned()),
                "SharedAccessKeyName" => name = Some(v.trim().to_owned()),
                // The key is base64 and may itself contain `=`; split_once keeps them.
                "SharedAccessKey" => key = Some(v.trim().to_owned()),
                _ => {}
            }
        }
        let ep = ep.context("connection string has no Endpoint")?;
        let endpoint = match ep.strip_prefix("sb://") {
            Some(h) => format!("https://{}", h.trim_end_matches('/')),
            None => ep.trim_end_matches('/').to_owned(),
        };
        Ok(Self {
            endpoint,
            key_name: name.context("connection string has no SharedAccessKeyName")?,
            key: key.context("connection string has no SharedAccessKey")?,
        })
    }

    /// Replace the endpoint (emulator).
    pub fn with_endpoint(mut self, url: &str) -> Self {
        self.endpoint = url.trim_end_matches('/').to_owned();
        self
    }
}

/// A Service Bus REST client.
#[derive(Clone, Debug)]
pub struct ServiceBusClient {
    cfg: ServiceBusConfig,
    http: reqwest::Client,
    clock: fn() -> SystemTime,
}

/// A message to send.
#[derive(Debug, Clone, Default)]
pub struct ServiceBusSend {
    /// Body.
    pub body: Vec<u8>,
    /// `Content-Type` of the body (default `text/plain`).
    pub content_type: Option<String>,
    /// Broker message id.
    pub message_id: Option<String>,
    /// Session id (session-enabled entities).
    pub session_id: Option<String>,
    /// Label / subject.
    pub label: Option<String>,
    /// Custom string properties.
    pub properties: Vec<(String, String)>,
}

/// Response headers that are transport details, not message properties.
const TRANSPORT_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "date",
    "server",
    "transfer-encoding",
    "location",
    "brokerproperties",
    "strict-transport-security",
    "connection",
    "etag",
];

impl ServiceBusClient {
    /// A client for the namespace in `cfg`.
    pub fn new(cfg: ServiceBusConfig) -> Result<Self> {
        Ok(Self {
            cfg,
            http: crate::http()?,
            clock: SystemTime::now,
        })
    }

    /// Replace the clock (tests).
    pub fn clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    fn auth(&self, entity: &str) -> String {
        let now = (self.clock)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let uri = format!("{}/{entity}", self.cfg.endpoint);
        sas_token(&uri, &self.cfg.key_name, &self.cfg.key, now + 3600)
    }

    /// Send a message.
    pub async fn send(&self, entity: &str, m: &ServiceBusSend) -> Result<()> {
        let url = format!("{}/{entity}/messages", self.cfg.endpoint);
        let mut bp = Map::new();
        if let Some(v) = &m.message_id {
            bp.insert("MessageId".into(), v.clone().into());
        }
        if let Some(v) = &m.session_id {
            bp.insert("SessionId".into(), v.clone().into());
        }
        if let Some(v) = &m.label {
            bp.insert("Label".into(), v.clone().into());
        }
        let mut rb = self
            .http
            .post(&url)
            .header("Authorization", self.auth(entity))
            .header(
                "Content-Type",
                m.content_type.as_deref().unwrap_or("text/plain"),
            )
            .body(m.body.clone());
        if !bp.is_empty() {
            rb = rb.header("BrokerProperties", Value::Object(bp).to_string());
        }
        for (k, v) in &m.properties {
            // Custom properties are JSON-encoded header values.
            rb = rb.header(k.as_str(), Value::String(v.clone()).to_string());
        }
        let resp = rb.send().await.with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!(
                "Service Bus send failed ({status}): {}",
                crate::excerpt(&resp.bytes().await?)
            );
        }
        Ok(())
    }

    /// Peek-lock one message, waiting up to `wait` on the server. `None` when the entity is
    /// empty. The message's `ack` is `"<messageId>/<lockToken>"`; pass it to [`Self::complete`].
    pub async fn receive(&self, entity: &str, wait: Duration) -> Result<Option<Message>> {
        let url = format!(
            "{}/{entity}/messages/head?timeout={}",
            self.cfg.endpoint,
            wait.as_secs().max(1)
        );
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth(entity))
            .header("Content-Length", "0")
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if status.as_u16() == 204 {
            return Ok(None);
        }
        let headers = resp.headers().clone();
        let body = resp.bytes().await?;
        if !status.is_success() {
            bail!(
                "Service Bus receive failed ({status}): {}",
                crate::excerpt(&body)
            );
        }
        let props: Value = headers
            .get("brokerproperties")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let mut msg = Message::new(entity, body);
        msg.id = props["MessageId"].as_str().map(str::to_owned);
        msg.key = props["SessionId"].as_str().map(str::to_owned);
        if let (Some(id), Some(lock)) = (props["MessageId"].as_str(), props["LockToken"].as_str()) {
            msg.ack = Some(format!("{id}/{lock}"));
        }
        if let Some(o) = props.as_object() {
            for (k, v) in o {
                if k == "LockToken" {
                    continue;
                }
                let s = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                msg.headers.push((k.clone(), s));
            }
        }
        for (k, v) in &headers {
            if TRANSPORT_HEADERS.contains(&k.as_str()) {
                continue;
            }
            if let Ok(s) = v.to_str() {
                let s = serde_json::from_str::<String>(s).unwrap_or_else(|_| s.to_owned());
                msg.headers.push((k.as_str().to_owned(), s));
            }
        }
        if let Some(ct) = headers.get("content-type").and_then(|v| v.to_str().ok()) {
            msg.headers.push(("Content-Type".into(), ct.to_owned()));
        }
        Ok(Some(msg))
    }

    /// Complete (delete) a peek-locked message using its `ack` value.
    pub async fn complete(&self, entity: &str, ack: &str) -> Result<()> {
        let url = format!("{}/{entity}/messages/{ack}", self.cfg.endpoint);
        let resp = self
            .http
            .delete(&url)
            .header("Authorization", self.auth(entity))
            .send()
            .await
            .with_context(|| format!("DELETE {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!(
                "Service Bus complete failed ({status}): {}",
                crate::excerpt(&resp.bytes().await?)
            );
        }
        Ok(())
    }

    /// Abandon (unlock) a peek-locked message using its `ack` value: it becomes available
    /// to other receivers at once. Its delivery count was already raised by the receive.
    pub async fn abandon(&self, entity: &str, ack: &str) -> Result<()> {
        let url = format!("{}/{entity}/messages/{ack}", self.cfg.endpoint);
        let resp = self
            .http
            .put(&url)
            .header("Authorization", self.auth(entity))
            .header("Content-Length", "0")
            .send()
            .await
            .with_context(|| format!("PUT {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!(
                "Service Bus abandon failed ({status}): {}",
                crate::excerpt(&resp.bytes().await?)
            );
        }
        Ok(())
    }

    /// Abandon every message in `acks`; fails listing the ones that could not be unlocked.
    async fn abandon_all(&self, entity: &str, acks: &[String]) -> Result<()> {
        let mut failed = Vec::new();
        for a in acks {
            if let Err(e) = self.abandon(entity, a).await {
                let id = a.split('/').next().unwrap_or(a);
                failed.push(format!("{id}: {e:#}"));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            bail!("Service Bus could not release {}", failed.join("; "))
        }
    }

    /// "Receive N": peek-lock up to `n` messages (at most [`MAX_BROWSE`]), then abandon
    /// them all at once. Nothing is completed, but each receive raises the message's
    /// delivery count (the REST API has no browse-only peek), which counts toward
    /// `MaxDeliveryCount` and the dead-letter queue.
    pub async fn receive_n(&self, entity: &str, n: u32, wait: Duration) -> Result<Browsed> {
        let n = n.clamp(1, MAX_BROWSE) as usize;
        let mut out = Browsed::default();
        while out.messages.len() < n {
            match self.receive(entity, wait).await {
                Ok(Some(m)) => out.messages.push(m),
                Ok(None) => break,
                Err(e) if out.messages.is_empty() => return Err(e),
                Err(e) => {
                    out.receive_error = Some(format!("{e:#}"));
                    break;
                }
            }
        }
        let acks: Vec<String> = out.messages.iter().filter_map(|m| m.ack.clone()).collect();
        out.release_error = self
            .abandon_all(entity, &acks)
            .await
            .err()
            .map(|e| format!("{e:#}"));
        Ok(out)
    }

    /// A [`BatchReceive`] over `entity` for waits: when a wait ends, the matching message
    /// is completed (`complete`, the default) and every other message it locked is
    /// abandoned at once, so it stays on the entity for the app.
    pub fn consumer(&self, entity: &str) -> ServiceBusConsumer {
        ServiceBusConsumer {
            client: self.clone(),
            entity: entity.to_owned(),
            complete: true,
            held: Vec::new(),
        }
    }
}

/// Receives from one queue or subscription for waits; plug into [`crate::BatchSource`].
#[derive(Debug)]
pub struct ServiceBusConsumer {
    client: ServiceBusClient,
    entity: String,
    /// Complete (delete) the matching message when a wait ends. Others are always abandoned.
    pub complete: bool,
    /// Locked and not settled yet (`ack` values).
    held: Vec<String>,
}

impl BatchReceive for ServiceBusConsumer {
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async move {
            let Some(m) = self.client.receive(&self.entity, wait).await? else {
                return Ok(Vec::new());
            };
            if let Some(a) = &m.ack {
                self.held.push(a.clone());
            }
            Ok(vec![m])
        })
    }

    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let matched = matched.and_then(|m| m.ack.clone());
        Box::pin(async move {
            let mut held = std::mem::take(&mut self.held);
            let mut completed = Ok(());
            if self.complete
                && let Some(a) = matched
                && let Some(ix) = held.iter().position(|h| *h == a)
            {
                held.remove(ix);
                completed = self.client.complete(&self.entity, &a).await;
            }
            let released = self.client.abandon_all(&self.entity, &held).await;
            completed.and(released)
        })
    }

    fn releases_unread(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, header_exists, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fixed() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    #[test]
    fn sas_token_matches_an_independently_computed_vector() {
        // Computed with Python's hmac/hashlib/urllib following the algorithm in Microsoft's
        // "Generate SAS token" documentation (quote(uri, safe=''), HMAC-SHA256 over
        // "<enc uri>\n<expiry>", base64, quote).
        let t = sas_token(
            "https://myns.servicebus.windows.net/myqueue",
            "RootManageSharedAccessKey",
            "s3cr3t+key/=",
            1_700_003_600,
        );
        assert_eq!(
            t,
            "SharedAccessSignature sr=https%3A%2F%2Fmyns.servicebus.windows.net%2Fmyqueue\
             &sig=oYQJjOvTwAa86LswYW3%2FBhba5pgXKkPXPoddOY%2FcM%2Fk%3D\
             &se=1700003600&skn=RootManageSharedAccessKey"
        );
    }

    #[test]
    fn connection_string_parses_and_hides_the_key() {
        let c = ServiceBusConfig::from_connection_string(
            "Endpoint=sb://myns.servicebus.windows.net/;SharedAccessKeyName=root;SharedAccessKey=abc+def/ghi=;EntityPath=q",
        )
        .unwrap();
        assert_eq!(c.endpoint, "https://myns.servicebus.windows.net");
        assert_eq!(c.key, "abc+def/ghi=");
        assert!(!format!("{c:?}").contains("abc+def"));
        assert!(ServiceBusConfig::from_connection_string("Endpoint=sb://x/").is_err());
    }

    fn client(server: &MockServer) -> ServiceBusClient {
        ServiceBusClient::new(ServiceBusConfig {
            endpoint: server.uri(),
            key_name: "root".into(),
            key: "key".into(),
        })
        .unwrap()
        .clock(fixed)
    }

    #[tokio::test]
    async fn send_carries_sas_broker_properties_and_custom_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders/messages"))
            .and(header("content-type", "application/json"))
            .and(header("trace", "\"t-1\""))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server)
            .await;
        client(&server)
            .send(
                "orders",
                &ServiceBusSend {
                    body: br#"{"a":1}"#.to_vec(),
                    content_type: Some("application/json".into()),
                    message_id: Some("m-1".into()),
                    properties: vec![("trace".into(), "t-1".into())],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let req = &server.received_requests().await.unwrap()[0];
        let auth = req.headers.get("authorization").unwrap().to_str().unwrap();
        let expect = sas_token(
            &format!("{}/orders", server.uri()),
            "root",
            "key",
            1_700_003_600,
        );
        assert_eq!(auth, expect);
        let bp: Value = serde_json::from_str(
            req.headers
                .get("brokerproperties")
                .unwrap()
                .to_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bp["MessageId"], "m-1");
    }

    #[tokio::test]
    async fn receive_peek_lock_then_complete() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .and(query_param("timeout", "5"))
            .respond_with(
                ResponseTemplate::new(201)
                    .insert_header("BrokerProperties", r#"{"MessageId":"m1","LockToken":"lock-9","SequenceNumber":4,"SessionId":"s"}"#)
                    .insert_header("trace", "\"t-1\"")
                    .insert_header("Content-Type", "text/plain")
                    .set_body_string("payload"),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/orders/messages/m1/lock-9"))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server);
        let m = c
            .receive("orders", Duration::from_secs(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(m.text(), "payload");
        assert_eq!(m.id.as_deref(), Some("m1"));
        assert_eq!(m.key.as_deref(), Some("s"));
        assert_eq!(m.header("trace"), Some("t-1"));
        assert_eq!(m.header("SequenceNumber"), Some("4"));
        assert!(
            m.headers.iter().all(|(_, v)| v != "lock-9"),
            "lock token stays out of headers"
        );
        c.complete("orders", m.ack.as_deref().unwrap())
            .await
            .unwrap();
    }

    fn locked(id: &str, body: &str) -> ResponseTemplate {
        ResponseTemplate::new(201)
            .insert_header(
                "BrokerProperties",
                format!(r#"{{"MessageId":"{id}","LockToken":"lock-{id}","DeliveryCount":2}}"#),
            )
            .set_body_string(body)
    }

    #[tokio::test]
    async fn receive_n_abandons_every_message_and_completes_none() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(locked("a", "one"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(locked("b", "two"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        for id in ["a", "b"] {
            Mock::given(method("PUT"))
                .and(path(format!("/orders/messages/{id}/lock-{id}")))
                .and(header_exists("authorization"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let b = client(&server)
            .receive_n("orders", 10, Duration::from_secs(1))
            .await
            .unwrap();
        let bodies: Vec<_> = b.messages.iter().map(|m| m.text().into_owned()).collect();
        assert_eq!(bodies, ["one", "two"]);
        assert_eq!(b.messages[0].header("DeliveryCount"), Some("2"));
        assert!(b.release_error.is_none(), "{:?}", b.release_error);
    }

    #[tokio::test]
    async fn receive_n_reports_a_failed_abandon() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(locked("a", "one"))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(410).set_body_string("lock lost"))
            .mount(&server)
            .await;
        let b = client(&server)
            .receive_n("orders", 1, Duration::from_secs(1))
            .await
            .unwrap();
        let e = b.release_error.unwrap();
        assert!(e.contains("lock lost") && e.contains("a:"), "{e}");
    }

    #[tokio::test]
    async fn a_wait_completes_only_the_match_and_abandons_the_rest() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(locked("a", "not mine"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/orders/messages/head"))
            .respond_with(locked("b", "order 7"))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/orders/messages/b/lock-b"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/orders/messages/a/lock-a"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let mut src =
            crate::BatchSource::new(client(&server).consumer("orders"), Duration::from_secs(1));
        let f = crate::MessageFilter {
            body_contains: Some("order".into()),
            ..Default::default()
        };
        let m = crate::wait_for_message(&mut src, &f, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(m.text(), "order 7");
    }

    #[tokio::test]
    async fn empty_queue_and_errors() {
        let server = MockServer::start().await;
        Mock::given(path("/q/messages/head"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(path("/bad/messages"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad sas"))
            .mount(&server)
            .await;
        let c = client(&server);
        assert!(
            c.receive("q", Duration::from_secs(1))
                .await
                .unwrap()
                .is_none()
        );
        let e = c
            .send("bad", &ServiceBusSend::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("401") && e.contains("bad sas"), "{e}");
    }
}
