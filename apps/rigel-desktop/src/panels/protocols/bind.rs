//! Saved protocol items: conversions between a request of a non-HTTP kind
//! and the form types of the protocol views, and starter content for new items.

use rigel_model::{
    GrpcSpec, KafkaSpec, KeyValue, MessageFormat as MFormat, MessageSpec, PublishSpec, Request,
    RequestKind, SavedMessage as MMessage,
};
use rigel_realtime::model::{
    ConnectionKind, MessageFormat as RFormat, RealtimeConnection, SavedMessage as RMessage,
};

use super::messaging::model::Source;

// ---- realtime -------------------------------------------------------------

fn to_rfmt(f: MFormat) -> RFormat {
    match f {
        MFormat::Text => RFormat::Text,
        MFormat::Json => RFormat::Json,
        MFormat::Base64 => RFormat::Base64,
        MFormat::Hex => RFormat::Hex,
    }
}

fn from_rfmt(f: RFormat) -> MFormat {
    match f {
        RFormat::Text => MFormat::Text,
        RFormat::Json => MFormat::Json,
        RFormat::Base64 => MFormat::Base64,
        RFormat::Hex => MFormat::Hex,
    }
}

/// Standard base64 with padding.
fn base64_std(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The `name: value` metadata line an auth setting stands for in a gRPC call
/// (`None` for no auth and for schemes that need a challenge or signing).
pub fn auth_metadata_line(auth: &rigel_model::Auth) -> Option<String> {
    use rigel_model::{ApiKeyLocation, Auth};
    match auth {
        Auth::Bearer { token } if !token.trim().is_empty() => {
            Some(format!("authorization: Bearer {}", token.trim()))
        }
        Auth::Basic { username, password } => {
            let raw = format!("{username}:{password}");
            Some(format!(
                "authorization: Basic {}",
                base64_std(raw.as_bytes())
            ))
        }
        Auth::ApiKey {
            key,
            value,
            location: ApiKeyLocation::Header,
        } if !key.trim().is_empty() => Some(format!("{}: {value}", key.trim().to_lowercase())),
        _ => None,
    }
}

/// A realtime request as the Realtime screen's saved-connection type.
pub fn conn_from_request(r: &Request) -> RealtimeConnection {
    let w = r.websocket.clone().unwrap_or_default();
    let kind = match r.kind {
        RequestKind::Socketio => ConnectionKind::SocketIo,
        RequestKind::Sse => ConnectionKind::Sse,
        RequestKind::GraphqlWs => ConnectionKind::GraphqlWs,
        _ => ConnectionKind::Websocket,
    };
    let url = if w.url.is_empty() { &r.url } else { &w.url };
    let mut c = RealtimeConnection::new(&r.name, kind, url);
    c.insecure = w.insecure;
    c.reconnect = w.reconnect;
    c.subprotocols = w.subprotocols;
    c.namespace = w.namespace;
    c.auth = r.auth.clone();
    c.headers = w.headers;
    c.messages = w
        .messages
        .into_iter()
        .map(|m| RMessage {
            name: m.name,
            format: to_rfmt(m.format),
            body: m.body,
            event: m.event,
        })
        .collect();
    c
}

/// `base` with the realtime screen's connection applied.
pub fn request_from_conn(base: &Request, c: &RealtimeConnection) -> Request {
    let mut r = base.clone();
    r.kind = match c.kind {
        ConnectionKind::Websocket => RequestKind::Websocket,
        ConnectionKind::SocketIo => RequestKind::Socketio,
        ConnectionKind::Sse => RequestKind::Sse,
        ConnectionKind::GraphqlWs => RequestKind::GraphqlWs,
    };
    r.url = c.url.clone();
    r.auth = c.auth.clone();
    let mut w = base.websocket.clone().unwrap_or_default();
    w.url = c.url.clone();
    w.headers = c.headers.clone();
    w.subprotocols = c.subprotocols.clone();
    w.namespace = c.namespace.clone();
    w.insecure = c.insecure;
    w.reconnect = c.reconnect;
    w.messages = c
        .messages
        .iter()
        .map(|m| MMessage {
            name: m.name.clone(),
            format: from_rfmt(m.format),
            body: m.body.clone(),
            event: m.event.clone(),
        })
        .collect();
    r.websocket = Some(w);
    r
}

// ---- messaging ------------------------------------------------------------

/// The `kind:` prefix a messaging source uses in saved items.
pub fn scheme(s: Source) -> &'static str {
    match s {
        Source::Redis => "redis",
        Source::Mqtt => "mqtt",
        Source::Amqp => "amqp",
        Source::Nats => "nats",
        Source::Sqs => "sqs",
        Source::Sns => "sns",
        Source::PubSub => "pubsub",
        Source::ServiceBus => "servicebus",
    }
}

/// The source for a saved item's `kind:` prefix.
pub fn source_of(scheme_name: &str) -> Option<Source> {
    Source::ALL.into_iter().find(|s| scheme(*s) == scheme_name)
}

/// `name: value` lines as header key/values.
pub fn headers_from_lines(text: &str) -> Vec<KeyValue> {
    super::model::parse_pairs(text)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| KeyValue::new(k, v))
        .collect()
}

/// Header key/values as `name: value` lines.
pub fn lines_from_headers(h: &[KeyValue]) -> String {
    h.iter()
        .filter(|h| h.enabled)
        .map(|h| format!("{}: {}", h.key, h.value))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A new saved item of `kind` with starter content.
pub fn starter(name: &str, kind: RequestKind, source: Option<Source>) -> Request {
    let mut r = Request::of_kind(name, kind);
    match kind {
        RequestKind::Websocket
        | RequestKind::Socketio
        | RequestKind::Sse
        | RequestKind::GraphqlWs => {
            if let Some(w) = &mut r.websocket {
                w.url = match kind {
                    RequestKind::Sse => "{{base_url}}/events".into(),
                    _ => "wss://echo.example/ws".into(),
                };
            }
            r.url = r
                .websocket
                .as_ref()
                .map(|w| w.url.clone())
                .unwrap_or_default();
        }
        RequestKind::Grpc => {
            r.grpc = Some(GrpcSpec {
                target: "localhost:50051".into(),
                reflection: true,
                message: "{}".into(),
                ..Default::default()
            });
        }
        RequestKind::Kafka => {
            r.kafka = Some(KafkaSpec {
                value: "{}".into(),
                ..Default::default()
            });
        }
        RequestKind::Message => {
            r.message = Some(MessageSpec {
                source: format!("{}:", scheme(source.unwrap_or(Source::Redis))),
                publish: Some(PublishSpec {
                    value: "{}".into(),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        _ => {}
    }
    r
}

/// A warning when a saved item holds a literal secret (not a `{{variable}}`
/// or a secret reference), so the user knows it lands in the file.
pub fn plaintext_secret_warning(r: &Request) -> Option<String> {
    let literal = |v: &str| {
        let v = v.trim();
        !v.is_empty()
            && !(v.starts_with("{{") && v.ends_with("}}"))
            && !rigel_model::is_reference(v)
    };
    let found = match r.kind {
        RequestKind::Kafka => r.kafka.as_ref().is_some_and(|k| literal(&k.sasl_password)),
        RequestKind::Message => r.message.as_ref().is_some_and(|m| literal(&m.secret)),
        _ => false,
    };
    found.then(|| {
        "the password is saved in the file as typed; use a {{variable}} to keep it out".to_owned()
    })
}
