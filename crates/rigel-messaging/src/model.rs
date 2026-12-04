//! Saved messaging requests: `*.mqtt.toml`, `*.amqp.toml`, `*.nats.toml`.
//!
//! Like the realtime and Kafka files these live next to a collection and are loaded by the
//! CLI/desktop. Every string field may hold `{{variables}}`; call `resolve` with the engine's
//! interpolation (`|s| rigel_engine::interpolate(s, &scopes)`) before building a config.
//! Secrets are meant to be `{{var}}` references; `Debug` redacts them regardless.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::amqp::{AmqpConfig, AmqpConsume, AmqpPublish, Binding, QueueDeclare};
use crate::mqtt::{MqttConfig, MqttWill};
use crate::nats::{JetStreamConsumer, NatsAckPolicy, NatsAuth, NatsConfig, NatsDeliver};
use crate::payload::PayloadFormat;
use crate::tls::TlsOptions;
use crate::{MessagingError, Result, secret};

/// A name/value pair (header or property).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    /// Name.
    pub name: String,
    /// Value.
    pub value: String,
}

fn d_true() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn d_mqtt_port() -> u16 {
    1883
}
fn d_amqp_port() -> u16 {
    5672
}
fn d_keep_alive() -> u16 {
    30
}
fn d_vhost() -> String {
    "/".into()
}
fn tls_is_default(t: &TlsOptions) -> bool {
    *t == TlsOptions::default()
}

fn apply_tls(t: &mut TlsOptions, f: &dyn Fn(&str) -> String) {
    for p in [&mut t.ca_file, &mut t.client_cert, &mut t.client_key]
        .into_iter()
        .flatten()
    {
        *p = PathBuf::from(f(&p.to_string_lossy()));
    }
}

fn apply_pairs(v: &mut [Pair], f: &dyn Fn(&str) -> String) {
    for p in v {
        p.name = f(&p.name);
        p.value = f(&p.value);
    }
}

fn apply_opt(v: &mut Option<String>, f: &dyn Fn(&str) -> String) {
    if let Some(s) = v {
        *s = f(s);
    }
}

fn pairs(v: &[Pair]) -> Vec<(String, String)> {
    v.iter()
        .map(|p| (p.name.clone(), p.value.clone()))
        .collect()
}

/// Last will for a saved MQTT request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WillSpec {
    /// Topic.
    pub topic: String,
    /// Payload text.
    #[serde(default)]
    pub payload: String,
    /// QoS 0-2.
    #[serde(default)]
    pub qos: u8,
    /// Retain.
    #[serde(default)]
    pub retain: bool,
}

/// A saved MQTT request (`*.mqtt.toml`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MqttRequest {
    /// Display name.
    pub name: String,
    /// Broker host.
    pub host: String,
    /// Broker port.
    #[serde(default = "d_mqtt_port")]
    pub port: u16,
    /// Client id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Clean session.
    #[serde(default = "d_true", skip_serializing_if = "is_true")]
    pub clean_session: bool,
    /// Keep-alive seconds.
    #[serde(default = "d_keep_alive")]
    pub keep_alive_secs: u16,
    /// Username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password (use `{{var}}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// TLS.
    #[serde(default, skip_serializing_if = "tls_is_default")]
    pub tls: TlsOptions,
    /// Last will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub will: Option<WillSpec>,
    /// Topic to publish to, or filter to subscribe to.
    #[serde(default)]
    pub topic: String,
    /// Payload to publish.
    #[serde(default)]
    pub payload: String,
    /// Payload format.
    #[serde(default)]
    pub format: PayloadFormat,
    /// QoS 0-2.
    #[serde(default)]
    pub qos: u8,
    /// Retain flag.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retain: bool,
}

impl std::fmt::Debug for MqttRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttRequest")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &secret(&self.password))
            .field("topic", &self.topic)
            .field("qos", &self.qos)
            .finish_non_exhaustive()
    }
}

impl MqttRequest {
    /// New request with defaults for `host`.
    pub fn new(name: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: d_mqtt_port(),
            client_id: None,
            clean_session: true,
            keep_alive_secs: d_keep_alive(),
            username: None,
            password: None,
            tls: TlsOptions::default(),
            will: None,
            topic: String::new(),
            payload: String::new(),
            format: PayloadFormat::Text,
            qos: 0,
            retain: false,
        }
    }

    /// Apply `f` to every string field (variable substitution).
    pub fn resolve(&mut self, f: &dyn Fn(&str) -> String) {
        self.name = f(&self.name);
        self.host = f(&self.host);
        self.topic = f(&self.topic);
        self.payload = f(&self.payload);
        for o in [&mut self.client_id, &mut self.username, &mut self.password] {
            apply_opt(o, f);
        }
        apply_tls(&mut self.tls, f);
        if let Some(w) = &mut self.will {
            w.topic = f(&w.topic);
            w.payload = f(&w.payload);
        }
    }

    /// Connection settings for this request.
    pub fn config(&self) -> MqttConfig {
        MqttConfig {
            host: self.host.clone(),
            port: self.port,
            client_id: self.client_id.clone(),
            clean_session: self.clean_session,
            keep_alive_secs: self.keep_alive_secs,
            username: self.username.clone(),
            password: self.password.clone(),
            tls: self.tls.clone(),
            will: self.will.as_ref().map(|w| MqttWill {
                topic: w.topic.clone(),
                payload: w.payload.clone().into_bytes(),
                qos: w.qos,
                retain: w.retain,
            }),
            ..Default::default()
        }
    }
}

/// A saved AMQP request (`*.amqp.toml`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AmqpRequest {
    /// Display name.
    pub name: String,
    /// Broker host.
    pub host: String,
    /// Broker port.
    #[serde(default = "d_amqp_port")]
    pub port: u16,
    /// Virtual host.
    #[serde(default = "d_vhost")]
    pub vhost: String,
    /// Username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password (use `{{var}}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// TLS.
    #[serde(default, skip_serializing_if = "tls_is_default")]
    pub tls: TlsOptions,
    /// Exchange to publish to (empty = default exchange).
    #[serde(default)]
    pub exchange: String,
    /// Routing key.
    #[serde(default)]
    pub routing_key: String,
    /// Return unroutable messages as errors.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mandatory: bool,
    /// Persistent delivery.
    #[serde(default, skip_serializing_if = "is_false")]
    pub persistent: bool,
    /// Content type property.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Application headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<Pair>,
    /// Payload to publish.
    #[serde(default)]
    pub payload: String,
    /// Payload format.
    #[serde(default)]
    pub format: PayloadFormat,
    /// Queue to consume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub queue: String,
    /// Declare the queue before consuming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declare: Option<QueueDeclare>,
    /// Queue bindings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<Binding>,
    /// Consumer prefetch.
    #[serde(default)]
    pub prefetch: u16,
}

impl std::fmt::Debug for AmqpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmqpRequest")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("vhost", &self.vhost)
            .field("username", &self.username)
            .field("password", &secret(&self.password))
            .field("exchange", &self.exchange)
            .field("routing_key", &self.routing_key)
            .finish_non_exhaustive()
    }
}

impl AmqpRequest {
    /// New request with defaults for `host`.
    pub fn new(name: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: d_amqp_port(),
            vhost: d_vhost(),
            username: None,
            password: None,
            tls: TlsOptions::default(),
            exchange: String::new(),
            routing_key: String::new(),
            mandatory: false,
            persistent: false,
            content_type: None,
            headers: vec![],
            payload: String::new(),
            format: PayloadFormat::Text,
            queue: String::new(),
            declare: None,
            bindings: vec![],
            prefetch: 0,
        }
    }

    /// Apply `f` to every string field (variable substitution).
    pub fn resolve(&mut self, f: &dyn Fn(&str) -> String) {
        for s in [
            &mut self.name,
            &mut self.host,
            &mut self.vhost,
            &mut self.exchange,
            &mut self.routing_key,
            &mut self.payload,
            &mut self.queue,
        ] {
            *s = f(s);
        }
        for o in [
            &mut self.username,
            &mut self.password,
            &mut self.content_type,
        ] {
            apply_opt(o, f);
        }
        apply_tls(&mut self.tls, f);
        apply_pairs(&mut self.headers, f);
        for b in &mut self.bindings {
            b.exchange = f(&b.exchange);
            b.routing_key = f(&b.routing_key);
        }
    }

    /// Connection settings for this request.
    pub fn config(&self) -> AmqpConfig {
        let d = AmqpConfig::default();
        AmqpConfig {
            host: self.host.clone(),
            port: self.port,
            vhost: self.vhost.clone(),
            username: self.username.clone().unwrap_or(d.username),
            password: self.password.clone().or(d.password),
            tls: self.tls.clone(),
            ..Default::default()
        }
    }

    /// Publish settings for this request.
    pub fn publish_spec(&self) -> AmqpPublish {
        AmqpPublish {
            exchange: self.exchange.clone(),
            routing_key: self.routing_key.clone(),
            mandatory: self.mandatory,
            persistent: self.persistent,
            content_type: self.content_type.clone(),
            headers: pairs(&self.headers),
            ..Default::default()
        }
    }

    /// Consume settings for this request.
    pub fn consume_spec(&self) -> AmqpConsume {
        AmqpConsume {
            queue: self.queue.clone(),
            declare: self.declare.clone(),
            bindings: self.bindings.clone(),
            prefetch: self.prefetch,
            ..Default::default()
        }
    }

    /// Like [`consume_spec`](Self::consume_spec), but only looks: nothing is acked, so the
    /// queue keeps its messages (the broker requeues them when the channel closes).
    pub fn peek_spec(&self) -> AmqpConsume {
        AmqpConsume {
            peek: true,
            ..self.consume_spec()
        }
    }
}

/// How a saved NATS request authenticates.
#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NatsAuthSpec {
    /// No credentials.
    #[default]
    None,
    /// Username/password.
    UserPass {
        /// Username.
        user: String,
        /// Password (use `{{var}}`).
        password: String,
    },
    /// Token (use `{{var}}`).
    Token {
        /// Token.
        token: String,
    },
    /// NKey seed (use `{{var}}`).
    Nkey {
        /// Seed.
        seed: String,
    },
    /// A `.creds` file path.
    Creds {
        /// File path.
        file: PathBuf,
    },
}

impl std::fmt::Debug for NatsAuthSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::UserPass { user, .. } => write!(f, "UserPass({user}, <redacted>)"),
            Self::Token { .. } => f.write_str("Token(<redacted>)"),
            Self::Nkey { .. } => f.write_str("Nkey(<redacted>)"),
            Self::Creds { file } => write!(f, "Creds({})", file.display()),
        }
    }
}

/// A saved NATS request (`*.nats.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NatsRequest {
    /// Display name.
    pub name: String,
    /// Server URLs.
    pub servers: Vec<String>,
    /// Authentication.
    #[serde(default)]
    pub auth: NatsAuthSpec,
    /// TLS.
    #[serde(default, skip_serializing_if = "tls_is_default")]
    pub tls: TlsOptions,
    /// Subject to publish to / subscribe on.
    #[serde(default)]
    pub subject: String,
    /// Reply subject for publishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// Queue group for subscriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    /// Headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<Pair>,
    /// Payload.
    #[serde(default)]
    pub payload: String,
    /// Payload format.
    #[serde(default)]
    pub format: PayloadFormat,
    /// JetStream stream (publish with ack / consume when set with `consumer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// Durable consumer name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<String>,
    /// JetStream ack policy.
    #[serde(default)]
    pub ack_policy: NatsAckPolicy,
    /// JetStream deliver policy.
    #[serde(default)]
    pub deliver: NatsDeliver,
}

impl NatsRequest {
    /// New request with defaults for `servers`.
    pub fn new(name: impl Into<String>, servers: Vec<String>) -> Self {
        Self {
            name: name.into(),
            servers,
            auth: NatsAuthSpec::None,
            tls: TlsOptions::default(),
            subject: String::new(),
            reply: None,
            queue: None,
            headers: vec![],
            payload: String::new(),
            format: PayloadFormat::Text,
            stream: None,
            durable: None,
            ack_policy: NatsAckPolicy::Explicit,
            deliver: NatsDeliver::New,
        }
    }

    /// Apply `f` to every string field (variable substitution).
    pub fn resolve(&mut self, f: &dyn Fn(&str) -> String) {
        self.name = f(&self.name);
        self.subject = f(&self.subject);
        self.payload = f(&self.payload);
        for s in &mut self.servers {
            *s = f(s);
        }
        for o in [
            &mut self.reply,
            &mut self.queue,
            &mut self.stream,
            &mut self.durable,
        ] {
            apply_opt(o, f);
        }
        apply_tls(&mut self.tls, f);
        apply_pairs(&mut self.headers, f);
        match &mut self.auth {
            NatsAuthSpec::None => {}
            NatsAuthSpec::UserPass { user, password } => {
                *user = f(user);
                *password = f(password);
            }
            NatsAuthSpec::Token { token } => *token = f(token),
            NatsAuthSpec::Nkey { seed } => *seed = f(seed),
            NatsAuthSpec::Creds { file } => *file = PathBuf::from(f(&file.to_string_lossy())),
        }
    }

    /// Connection settings (reads the creds file, if any).
    pub async fn config(&self) -> Result<NatsConfig> {
        let auth = match &self.auth {
            NatsAuthSpec::None => NatsAuth::None,
            NatsAuthSpec::UserPass { user, password } => NatsAuth::UserPass {
                user: user.clone(),
                password: password.clone(),
            },
            NatsAuthSpec::Token { token } => NatsAuth::Token(token.clone()),
            NatsAuthSpec::Nkey { seed } => NatsAuth::Nkey(seed.clone()),
            NatsAuthSpec::Creds { file } => {
                NatsAuth::Creds(tokio::fs::read_to_string(file).await.map_err(|source| {
                    MessagingError::Io {
                        path: file.display().to_string(),
                        source,
                    }
                })?)
            }
        };
        Ok(NatsConfig {
            servers: self.servers.clone(),
            auth,
            tls: self.tls.clone(),
            ..Default::default()
        })
    }

    /// JetStream consumer for this request, when a stream is set.
    pub fn consumer(&self) -> Option<JetStreamConsumer> {
        self.stream.as_ref().map(|s| JetStreamConsumer {
            stream: s.clone(),
            durable: self.durable.clone(),
            filter_subject: (!self.subject.is_empty()).then(|| self.subject.clone()),
            ack_policy: self.ack_policy,
            deliver: self.deliver,
        })
    }
}

/// Load any of the saved request types from a TOML file.
pub fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path).map_err(|source| MessagingError::Io {
        path: path.display().to_string(),
        source,
    })?;
    toml::from_str(&text).map_err(|e| MessagingError::Config(format!("{}: {e}", path.display())))
}

/// Save a request as TOML.
pub fn save<T: Serialize>(path: &Path, req: &T) -> Result<()> {
    let text = toml::to_string_pretty(req)
        .map_err(|e| MessagingError::Config(format!("{}: {e}", path.display())))?;
    std::fs::write(path, text).map_err(|source| MessagingError::Io {
        path: path.display().to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(s: &str) -> String {
        s.replace("{{host}}", "broker.local")
            .replace("{{pw}}", "s3cret")
    }

    #[test]
    fn mqtt_roundtrip_minimal_and_resolve() {
        let r: MqttRequest = toml::from_str("name='m'\nhost='{{host}}'\n").unwrap();
        assert_eq!(
            (r.port, r.clean_session, r.keep_alive_secs),
            (1883, true, 30)
        );
        let mut r = MqttRequest {
            password: Some("{{pw}}".into()),
            will: Some(WillSpec {
                topic: "lwt/{{host}}".into(),
                payload: "bye".into(),
                qos: 1,
                retain: true,
            }),
            ..r
        };
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.mqtt.toml");
        save(&p, &r).unwrap();
        let back: MqttRequest = load(&p).unwrap();
        assert_eq!(back, r);
        r.resolve(&up);
        let c = r.config();
        assert_eq!(c.host, "broker.local");
        assert_eq!(c.password.as_deref(), Some("s3cret"));
        assert_eq!(c.will.unwrap().topic, "lwt/broker.local");
        assert!(!format!("{r:?}").contains("s3cret"));
    }

    #[test]
    fn amqp_roundtrip_and_specs() {
        let text = r#"
name = "orders"
host = "{{host}}"
vhost = "/prod"
username = "bob"
password = "{{pw}}"
exchange = "orders"
routing_key = "new.{{host}}"
mandatory = true
queue = "q"
headers = [{ name = "k", value = "{{host}}" }]
[declare]
durable = true
[[bindings]]
exchange = "orders"
routing_key = "new.#"
"#;
        let mut r: AmqpRequest = toml::from_str(text).unwrap();
        r.resolve(&up);
        assert_eq!(r.config().password.as_deref(), Some("s3cret"));
        let p = r.publish_spec();
        assert_eq!(p.routing_key, "new.broker.local");
        assert!(p.mandatory);
        assert_eq!(p.headers, vec![("k".to_owned(), "broker.local".to_owned())]);
        let c = r.consume_spec();
        assert!(c.declare.unwrap().durable);
        assert_eq!(c.bindings.len(), 1);
        let s = toml::to_string_pretty(&r).unwrap();
        let back: AmqpRequest = toml::from_str(&s).unwrap();
        assert_eq!(back, r);
        assert!(!format!("{r:?}").contains("s3cret"));
    }

    #[tokio::test]
    async fn nats_roundtrip_and_creds() {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("u.creds");
        std::fs::write(&creds, "creds-body").unwrap();
        let mut r = NatsRequest {
            name: "n".into(),
            servers: vec!["{{host}}:4222".into()],
            auth: NatsAuthSpec::Creds { file: creds },
            tls: TlsOptions::default(),
            subject: "orders.*".into(),
            reply: None,
            queue: Some("g".into()),
            headers: vec![],
            payload: String::new(),
            format: PayloadFormat::Text,
            stream: Some("ORDERS".into()),
            durable: Some("d".into()),
            ack_policy: NatsAckPolicy::Explicit,
            deliver: NatsDeliver::All,
        };
        let p = dir.path().join("n.nats.toml");
        save(&p, &r).unwrap();
        let back: NatsRequest = load(&p).unwrap();
        assert_eq!(back, r);
        r.resolve(&up);
        let c = r.config().await.unwrap();
        assert_eq!(c.servers, vec!["broker.local:4222"]);
        assert!(matches!(&c.auth, NatsAuth::Creds(b) if b == "creds-body"));
        assert!(!format!("{c:?}").contains("creds-body"));
        let j = r.consumer().unwrap();
        assert_eq!(j.stream, "ORDERS");
        assert_eq!(j.filter_subject.as_deref(), Some("orders.*"));
        r.auth = NatsAuthSpec::Token {
            token: "tok-secret".into(),
        };
        assert!(!format!("{r:?}").contains("tok-secret"));
    }

    #[test]
    fn bad_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.mqtt.toml");
        std::fs::write(&p, "name = 1").unwrap();
        assert!(load::<MqttRequest>(&p).is_err());
        assert!(load::<MqttRequest>(&dir.path().join("missing")).is_err());
    }
}
