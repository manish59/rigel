//! Request kinds beyond plain HTTP and their per-kind sections.
//!
//! A `*.req.toml` file may set `kind = "websocket"` (and so on) and carry the
//! matching table (`[websocket]`, `[grpc]`, `[kafka]`, `[message]`, `[db]`).
//! A file without `kind` is HTTP, so every older file loads unchanged.

use serde::{Deserialize, Serialize};

use crate::KeyValue;

/// What a saved request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestKind {
    /// Plain HTTP (the default).
    #[default]
    Http,
    /// GraphQL over HTTP (uses `body = graphql`).
    Graphql,
    /// WebSocket (`[websocket]`).
    Websocket,
    /// Socket.IO v4 (`[websocket]`).
    Socketio,
    /// Server-Sent Events (`[websocket]`).
    Sse,
    /// GraphQL subscriptions over graphql-transport-ws (`[websocket]`).
    GraphqlWs,
    /// gRPC call (`[grpc]`).
    Grpc,
    /// Kafka produce or consume (`[kafka]`).
    Kafka,
    /// Queue/topic publish or wait (`[message]`).
    Message,
    /// Database query (`[db]`).
    Db,
    /// Send an e-mail through an SMTP connection (`[mail]`).
    Mail,
    /// A step a person performs and records by hand (`*.manual.toml`); never sent.
    Manual,
}

impl RequestKind {
    /// True for plain HTTP.
    pub fn is_http(&self) -> bool {
        *self == Self::Http
    }

    /// True when the kind is sent over HTTP by the regular request pipeline.
    pub fn is_http_like(&self) -> bool {
        matches!(self, Self::Http | Self::Graphql)
    }

    /// Short badge for the sidebar (`WS`, `SSE`, `gRPC`, ...); `None` for HTTP kinds.
    pub fn badge(&self) -> Option<&'static str> {
        Some(match self {
            Self::Http | Self::Graphql => return None,
            Self::Websocket => "WS",
            Self::Socketio => "SIO",
            Self::Sse => "SSE",
            Self::GraphqlWs => "GQL-WS",
            Self::Grpc => "gRPC",
            Self::Kafka => "KAFKA",
            Self::Message => "MSG",
            Self::Db => "DB",
            Self::Mail => "MAIL",
            Self::Manual => "MANUAL",
        })
    }

    /// The name used in files and on the command line.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Graphql => "graphql",
            Self::Websocket => "websocket",
            Self::Socketio => "socketio",
            Self::Sse => "sse",
            Self::GraphqlWs => "graphql-ws",
            Self::Grpc => "grpc",
            Self::Kafka => "kafka",
            Self::Message => "message",
            Self::Db => "db",
            Self::Mail => "mail",
            Self::Manual => "manual",
        }
    }

    /// True for the four kinds that use the `[websocket]` section.
    pub fn is_realtime(&self) -> bool {
        matches!(
            self,
            Self::Websocket | Self::Socketio | Self::Sse | Self::GraphqlWs
        )
    }
}

/// How a saved message body is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFormat {
    /// Text frame.
    #[default]
    Text,
    /// JSON text frame.
    Json,
    /// Base64 binary.
    Base64,
    /// Hex binary.
    Hex,
}

/// A message sent after connecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMessage {
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Body format.
    #[serde(default)]
    pub format: MessageFormat,
    /// Body (Socket.IO: JSON array of arguments; GraphQL: the query).
    pub body: String,
    /// Socket.IO event name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}
fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// `[websocket]`: WebSocket, Socket.IO, SSE and graphql-ws connections.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebsocketSpec {
    /// URL (may contain `{{variables}}`).
    #[serde(default)]
    pub url: String,
    /// Handshake headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Messages sent in order after connecting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<SavedMessage>,
    /// Requested subprotocols.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subprotocols: Vec<String>,
    /// Socket.IO namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Skip TLS verification.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insecure: bool,
    /// Auto-reconnect (desktop).
    #[serde(default, skip_serializing_if = "is_false")]
    pub reconnect: bool,
    /// Runner: seconds to keep listening after the last send (default 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collect_secs: Option<u32>,
    /// Runner: stop early once this many messages arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_messages: Option<u32>,
}

/// `[grpc]`: one gRPC call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrpcSpec {
    /// `host:port` (or URL).
    #[serde(default)]
    pub target: String,
    /// Fully-qualified service name.
    #[serde(default)]
    pub service: String,
    /// Method name.
    #[serde(default)]
    pub method: String,
    /// `.proto` file (relative to the collection) used instead of reflection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto: Option<String>,
    /// Discover the schema with server reflection.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reflection: bool,
    /// Call metadata (headers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metadata: Vec<KeyValue>,
    /// Request message as JSON (streaming: one JSON value per line).
    #[serde(default)]
    pub message: String,
    /// Use TLS.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tls: bool,
    /// Skip TLS verification.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insecure: bool,
    /// Deadline in milliseconds (0: default).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timeout_ms: u64,
}

/// A message filter shared by Kafka consume and message wait.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageMatch {
    /// Exact key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Body must contain this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_contains: Option<String>,
    /// JSON path (`$.a.b`) the body must equal `json_value` at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_path: Option<String>,
    /// Expected value at `json_path` (JSON text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_value: Option<String>,
    /// Name of a header the message must have (case-insensitive). Alone: it only has to exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// With `header`: its value must equal this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_equals: Option<String>,
    /// With `header`: its value must contain this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_contains: Option<String>,
    /// Regular expression the key must match (unanchored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_regex: Option<String>,
    /// Regular expression the body must match (unanchored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_regex: Option<String>,
}

/// Where a Kafka consume starts and what it keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumeSpec {
    /// `earliest`, `latest` or an offset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Message filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<MessageMatch>,
    /// Messages to collect (default 1).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub limit: u32,
    /// Give up after this many milliseconds (0: default).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timeout_ms: u64,
    /// `""` / `"match"`: a matching message must arrive. `"none"`: the item passes only
    /// when no matching message arrives within `timeout_ms` (the window).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expect: String,
}

/// `[kafka]`: produce (`topic`, `key`, `value`, `headers`) or consume (`consume`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KafkaSpec {
    /// Named connection (`messaging/<connection>.toml`, `kind = "kafka"`); wins over
    /// `profile`. Empty: `profile`, else `messaging/kafka.toml`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub connection: String,
    /// Messaging profile (`messaging/<profile>.toml`); empty: `kafka`. Older name of
    /// `connection`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// Bootstrap servers (`host:9092,host2:9092`); `{{variables}}` allowed,
    /// resolved against the active environment when connecting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brokers: String,
    /// Client id sent to the brokers.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// SASL mechanism: `plain`, `scram-sha-256`, `scram-sha-512` or
    /// `oauthbearer`; empty: no SASL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sasl_mechanism: String,
    /// SASL user name (`{{variables}}` allowed).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sasl_username: String,
    /// SASL password or OAuth token: a `{{variable}}` or a secret reference
    /// (`vault://...`). The desktop refuses to save a literal.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sasl_password: String,
    /// Connect over TLS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tls: bool,
    /// Topic.
    #[serde(default)]
    pub topic: String,
    /// Record key (produce).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Record value (produce).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// Record headers (produce).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// When set the item consumes instead of producing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consume: Option<ConsumeSpec>,
}

/// `[message].publish`: send one message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishSpec {
    /// Payload.
    #[serde(default)]
    pub value: String,
    /// Key (where the system has one).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Headers / attributes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Payload format chosen in the editor: `text`, `json` or `base64`.
    /// Empty (older items): detected from the payload.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
}

/// `[message].wait`: wait for a matching message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSpec {
    /// Where to start reading (`earliest` / `latest`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<MessageMatch>,
    /// Give up after this many milliseconds (0: default).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timeout_ms: u64,
    /// `""` / `"match"`: a matching message must arrive. `"none"`: the item passes only
    /// when no matching message arrives within `timeout_ms` (the window).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expect: String,
}

/// `[message]`: publish to or wait on a queue/topic (`kind:target`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSpec {
    /// `kafka:orders`, `sqs:queue`, `redis:chan`, `mqtt:topic`, ...
    #[serde(default)]
    pub source: String,
    /// Named connection (`messaging/<connection>.toml`); wins over `profile`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub connection: String,
    /// Messaging profile; empty: the source kind. Older name of `connection`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// Address, URL or servers of the source (`{{variables}}` allowed,
    /// resolved against the active environment when connecting).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
    /// User name or profile (`{{variables}}` allowed).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Password, token or connection string: a `{{variable}}` or a secret
    /// reference. The desktop refuses to save a literal.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub secret: String,
    /// The source's extra field (database, vhost, region, ...).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extra: String,
    /// Connect over TLS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tls: bool,
    /// Skip certificate verification.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
    /// Redis stream consumer group (`redis:stream:<name>`): read through the group with
    /// XREADGROUP and acknowledge. Needs `consumer`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Consumer name inside `group`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub consumer: String,
    /// Publish a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PublishSpec>,
    /// Wait for a message (used when `publish` is absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitSpec>,
}

fn redacted(v: &str) -> &'static str {
    if v.is_empty() { "" } else { "<redacted>" }
}

impl KafkaSpec {
    /// The connection name to use: `connection`, else `profile` (empty: the default).
    pub fn connection_name(&self) -> &str {
        if self.connection.is_empty() {
            &self.profile
        } else {
            &self.connection
        }
    }
}

impl MessageSpec {
    /// The connection name to use: `connection`, else `profile` (empty: the source kind).
    pub fn connection_name(&self) -> &str {
        if self.connection.is_empty() {
            &self.profile
        } else {
            &self.connection
        }
    }
}

impl std::fmt::Debug for KafkaSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KafkaSpec")
            .field("connection", &self.connection)
            .field("profile", &self.profile)
            .field("brokers", &self.brokers)
            .field("client_id", &self.client_id)
            .field("sasl_mechanism", &self.sasl_mechanism)
            .field("sasl_username", &self.sasl_username)
            .field("sasl_password", &redacted(&self.sasl_password))
            .field("tls", &self.tls)
            .field("topic", &self.topic)
            .field("key", &self.key)
            .field("value_len", &self.value.len())
            .field("headers", &self.headers.len())
            .field("consume", &self.consume)
            .finish()
    }
}

impl std::fmt::Debug for MessageSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageSpec")
            .field("source", &self.source)
            .field("connection", &self.connection)
            .field("profile", &self.profile)
            .field("address", &crate::connection::redact_url(&self.address))
            .field("user", &self.user)
            .field("secret", &redacted(&self.secret))
            .field("extra", &self.extra)
            .field("tls", &self.tls)
            .field("insecure", &self.insecure)
            .field("group", &self.group)
            .field("consumer", &self.consumer)
            .field("publish", &self.publish.as_ref().map(|p| p.value.len()))
            .field("wait", &self.wait)
            .finish()
    }
}

/// Credentials typed literally into a message or Kafka item (a password that is not a
/// `{{variable}}` or reference, or a URL with a password). Empty when there are none.
pub fn item_credentials(kafka: Option<&KafkaSpec>, message: Option<&MessageSpec>) -> Vec<String> {
    use crate::connection::{is_reference, url_password};
    let mut out = Vec::new();
    if let Some(k) = kafka
        && !is_reference(&k.sasl_password)
    {
        out.push("[kafka].sasl_password holds a literal password".to_owned());
    }
    if let Some(m) = message {
        if !is_reference(&m.secret) {
            out.push("[message].secret holds a literal password".to_owned());
        }
        if url_password(&m.address).is_some_and(|p| !is_reference(p)) {
            out.push("[message].address has a password in the URL".to_owned());
        }
    }
    out
}

/// Split `a@x, "B, C" <b@x>; c@x` into mailboxes (commas inside quotes or `<>` stay).
pub fn split_addresses(s: &str) -> Vec<String> {
    let (mut out, mut cur) = (Vec::new(), String::new());
    let (mut quoted, mut angle) = (false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted => {
                angle = true;
                cur.push(c);
            }
            '>' if !quoted => {
                angle = false;
                cur.push(c);
            }
            ',' | ';' | '\n' if !quoted && !angle => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty())
        .collect()
}

/// `[mail]`: one e-mail sent through an SMTP connection (`messaging/<name>.toml`, kind
/// `smtp`). Every string may hold `{{variables}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailSpec {
    /// Named SMTP connection; empty: `smtp`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub connection: String,
    /// Sender (`a@x.test` or `Name <a@x.test>`).
    #[serde(default)]
    pub from: String,
    /// Recipients.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    /// Carbon copies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<String>,
    /// Blind carbon copies (envelope only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bcc: Vec<String>,
    /// Subject line.
    #[serde(default)]
    pub subject: String,
    /// Body.
    #[serde(default)]
    pub body: String,
    /// The body is HTML (default: plain text).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub html: bool,
    /// Extra headers (`Reply-To`, `X-Request-Id`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Files to attach, relative to the project folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

impl MailSpec {
    /// The connection to use (empty: the one named `smtp`).
    pub fn connection_name(&self) -> &str {
        if self.connection.is_empty() {
            "smtp"
        } else {
            &self.connection
        }
    }
}

/// `[db]`: one query against a connection from `databases/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbSpec {
    /// Connection name (`databases/<name>.toml`).
    #[serde(default)]
    pub connection: String,
    /// Statement.
    #[serde(default)]
    pub sql: String,
    /// Positional parameters (strings; `{{variables}}` allowed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
}

// ---------------------------------------------------------------------------
// Legacy `*.ws.toml`
// ---------------------------------------------------------------------------

/// The earlier `*.ws.toml` connection file, read for compatibility.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LegacyConnection {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub insecure: bool,
    #[serde(default)]
    pub reconnect: bool,
    #[serde(default)]
    pub subprotocols: Vec<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub auth: crate::Auth,
    #[serde(default)]
    pub headers: Vec<KeyValue>,
    #[serde(default)]
    pub messages: Vec<SavedMessage>,
}

impl LegacyConnection {
    /// Convert to a request in the new format.
    pub(crate) fn into_request(self, fallback_name: &str) -> crate::Request {
        let kind = match self.kind.as_str() {
            "sse" => RequestKind::Sse,
            "socket_io" | "socketio" => RequestKind::Socketio,
            "graphql_ws" | "graphql-ws" => RequestKind::GraphqlWs,
            _ => RequestKind::Websocket,
        };
        let name = if self.name.is_empty() {
            fallback_name.to_owned()
        } else {
            self.name
        };
        crate::Request {
            kind,
            auth: self.auth,
            url: self.url.clone(),
            websocket: Some(WebsocketSpec {
                url: self.url,
                headers: self.headers,
                messages: self.messages,
                subprotocols: self.subprotocols,
                namespace: self.namespace,
                insecure: self.insecure,
                reconnect: self.reconnect,
                ..Default::default()
            }),
            ..crate::Request::new(name, "GET", "")
        }
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;
    use crate::Request;

    #[test]
    fn kafka_connection_round_trips_through_toml() {
        let mut r = Request::of_kind("produce", RequestKind::Kafka);
        r.kafka = Some(KafkaSpec {
            brokers: "{{kafka_brokers}}".into(),
            client_id: "rigel".into(),
            sasl_mechanism: "scram-sha-256".into(),
            sasl_username: "{{kafka_user}}".into(),
            sasl_password: "{{kafka_pass}}".into(),
            tls: true,
            topic: "orders".into(),
            ..Default::default()
        });
        let text = toml::to_string(&r).unwrap();
        let back: Request = toml::from_str(&text).unwrap();
        assert_eq!(back, r);
        assert!(text.contains("brokers = \"{{kafka_brokers}}\""));
    }

    #[test]
    fn message_connection_round_trips_through_toml() {
        let mut r = Request::of_kind("pub", RequestKind::Message);
        r.message = Some(MessageSpec {
            source: "nats:orders".into(),
            address: "{{nats_url}}".into(),
            user: "svc".into(),
            secret: "{{nats_token}}".into(),
            extra: "vh".into(),
            tls: true,
            insecure: true,
            ..Default::default()
        });
        let back: Request = toml::from_str(&toml::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn publish_format_round_trips_and_defaults_to_detect() {
        let mut r = Request::of_kind("pub", RequestKind::Message);
        r.message = Some(MessageSpec {
            source: "mqtt:t".into(),
            publish: Some(PublishSpec {
                value: "aGk=".into(),
                format: "base64".into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        let text = toml::to_string(&r).unwrap();
        assert!(text.contains("format = \"base64\""), "{text}");
        let back: Request = toml::from_str(&text).unwrap();
        assert_eq!(back, r);
        // An older item has no format: it stays empty (auto-detect) and is not written.
        let old = "name = \"m\"\nkind = \"message\"\n\n[message]\nsource = \"redis:q\"\n\n[message.publish]\nvalue = \"{}\"\n";
        let r: Request = toml::from_str(old).unwrap();
        let p = r.message.clone().unwrap().publish.unwrap();
        assert!(p.format.is_empty());
        assert!(!toml::to_string(&r).unwrap().contains("format"));
    }

    #[test]
    fn old_items_without_connection_fields_still_load() {
        let old = "name = \"p\"\nkind = \"kafka\"\n\n[kafka]\ntopic = \"orders\"\nvalue = \"{}\"\n";
        let r: Request = toml::from_str(old).unwrap();
        let k = r.kafka.unwrap();
        assert_eq!(k.topic, "orders");
        assert!(k.brokers.is_empty() && !k.tls && k.sasl_mechanism.is_empty());
        let old = "name = \"m\"\nkind = \"message\"\n\n[message]\nsource = \"redis:q\"\n";
        let r: Request = toml::from_str(old).unwrap();
        let m = r.message.unwrap();
        assert!(m.address.is_empty() && !m.tls);
    }

    #[test]
    fn empty_connection_fields_are_not_written() {
        let mut r = Request::of_kind("p", RequestKind::Kafka);
        r.kafka = Some(KafkaSpec {
            topic: "t".into(),
            ..Default::default()
        });
        let text = toml::to_string(&r).unwrap();
        assert!(!text.contains("brokers") && !text.contains("tls"));
    }
}

#[cfg(test)]
mod named_connection_tests {
    use super::*;

    #[test]
    fn connection_names_round_trip_and_win_over_profile() {
        let m: MessageSpec = toml::from_str(
            "source = \"amqp:orders\"\nconnection = \"orders-rabbit\"\nprofile = \"old\"\n",
        )
        .unwrap();
        assert_eq!(m.connection_name(), "orders-rabbit");
        let back: MessageSpec = toml::from_str(&toml::to_string(&m).unwrap()).unwrap();
        assert_eq!(back, m);
        let old: MessageSpec = toml::from_str("source = \"amqp:q\"\nprofile = \"p\"\n").unwrap();
        assert_eq!(old.connection_name(), "p");
        assert!(!toml::to_string(&old).unwrap().contains("connection"));
        let k: KafkaSpec = toml::from_str("topic = \"t\"\nconnection = \"events\"\n").unwrap();
        assert_eq!(k.connection_name(), "events");
    }

    #[test]
    fn debug_never_prints_passwords() {
        let m = MessageSpec {
            address: "amqp://u:topsecret1@h".into(),
            secret: "topsecret2".into(),
            ..Default::default()
        };
        let k = KafkaSpec {
            sasl_password: "topsecret3".into(),
            ..Default::default()
        };
        let d = format!("{m:?} {k:?}");
        assert!(!d.contains("topsecret"), "{d}");
        assert!(d.contains("<redacted>"));
    }

    #[test]
    fn literal_item_credentials_are_reported() {
        let mut m = MessageSpec {
            secret: "{{PW}}".into(),
            address: "amqp://u@h".into(),
            ..Default::default()
        };
        assert!(item_credentials(None, Some(&m)).is_empty());
        m.secret = "pw".into();
        m.address = "amqp://u:p@h".into();
        assert_eq!(item_credentials(None, Some(&m)).len(), 2);
        let k = KafkaSpec {
            sasl_password: "vault://kv/a#b".into(),
            ..Default::default()
        };
        assert!(item_credentials(Some(&k), None).is_empty());
    }
}
