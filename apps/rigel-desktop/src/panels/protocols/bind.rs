//! Saved protocol items: requests of a non-HTTP kind opened in their screen,
//! edited there and saved back (⌘S) to the same `*.req.toml`.

use gpui::{Context, Window};
use rigel_model::{
    GrpcSpec, KafkaSpec, KeyValue, MessageFormat as MFormat, MessageSpec, PublishSpec, Request,
    RequestKind, SavedMessage as MMessage,
};
use rigel_realtime::model::{
    ConnectionKind, MessageFormat as RFormat, RealtimeConnection, SavedMessage as RMessage,
};

use super::messaging::model::Source;
use crate::app::AppView;
use crate::panels::host::Tool;

/// A saved item bound to an open protocol screen.
pub struct Bound {
    /// Path of the `*.req.toml`, relative to the collection root.
    pub path: String,
    /// Which screen shows it.
    pub tool: Tool,
    /// The request as last saved (the screen's edits are compared to it).
    pub saved: Request,
}

/// The screen that edits requests of `kind`.
pub fn tool_for(kind: RequestKind) -> Option<Tool> {
    Some(match kind {
        RequestKind::Websocket
        | RequestKind::Socketio
        | RequestKind::Sse
        | RequestKind::GraphqlWs => Tool::Realtime,
        RequestKind::Grpc => Tool::Grpc,
        RequestKind::Kafka => Tool::Kafka,
        RequestKind::Message => Tool::Messaging,
        RequestKind::Db => Tool::Database,
        RequestKind::Http | RequestKind::Graphql => return None,
    })
}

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

// ---- app glue -------------------------------------------------------------

impl AppView {
    /// Open the screen for a saved protocol item, bound to `path`.
    pub fn open_saved_protocol(
        &mut self,
        path: &str,
        req: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tool) = tool_for(req.kind) else {
            return;
        };
        self.close_tool(cx);
        self.git_panel = None;
        if tool == Tool::Database {
            // The Database window has no per-item binding yet; open it.
            self.toggle_tool(tool, window, cx);
            return;
        }
        self.open_protocol(tool, window, cx);
        let p = &mut self.tools.protocols;
        match tool {
            Tool::Realtime => {
                if let Some(v) = p.realtime_view() {
                    v.update(cx, |v, cx| v.load_request(&req, window, cx));
                }
            }
            Tool::Grpc => {
                if let Some(v) = p.grpc_view() {
                    v.update(cx, |v, cx| v.load_request(&req, window, cx));
                }
            }
            Tool::Kafka => {
                if let Some(v) = p.kafka_view() {
                    v.update(cx, |v, cx| v.load_request(&req, window, cx));
                }
            }
            Tool::Messaging => {
                if let Some(v) = p.messaging_view() {
                    v.update(cx, |v, cx| v.load_request(&req, window, cx));
                }
            }
            _ => {}
        }
        self.tools.protocols.bound = Some(Bound {
            path: path.to_owned(),
            tool,
            saved: req,
        });
        cx.notify();
    }

    /// The request the bound screen currently describes.
    fn bound_current(&self, cx: &gpui::App) -> Option<Request> {
        let b = self.tools.protocols.bound.as_ref()?;
        let base = b.saved.clone();
        let p = &self.tools.protocols;
        match b.tool {
            Tool::Realtime => Some(p.realtime_view()?.read(cx).to_request(&base, cx)),
            Tool::Grpc => Some(p.grpc_view()?.read(cx).to_request(&base, cx)),
            Tool::Kafka => Some(p.kafka_view()?.read(cx).to_request(&base, cx)),
            Tool::Messaging => Some(p.messaging_view()?.read(cx).to_request(&base, cx)),
            _ => None,
        }
    }

    /// True when the bound screen has unsaved edits.
    pub fn bound_dirty(&self, cx: &gpui::App) -> bool {
        match (self.bound_current(cx), &self.tools.protocols.bound) {
            (Some(now), Some(b)) => now != b.saved,
            _ => false,
        }
    }

    /// Save the bound item (⌘S in a protocol screen). `false` when none is open.
    pub fn save_bound(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.tools.open;
        let Some(b) = self.tools.protocols.bound.as_ref() else {
            return false;
        };
        if open != Some(b.tool) {
            return false;
        }
        let (Some(root), Some(now)) = (self.root().map(|r| r.to_owned()), self.bound_current(cx))
        else {
            return false;
        };
        let path = self
            .tools
            .protocols
            .bound
            .as_ref()
            .map(|b| b.path.clone())
            .unwrap_or_default();
        let now_for_warn = now.clone();
        match rigel_model::fs::save_request(&root.join(&path), &now) {
            Ok(()) => {
                if let Some(b) = &mut self.tools.protocols.bound {
                    b.saved = now;
                }
                match plaintext_secret_warning(&now_for_warn) {
                    Some(w) => self.toast(format!("Saved, but {w}"), cx),
                    None => self.toast("Saved".to_owned(), cx),
                }
                self.revalidate(cx);
            }
            Err(e) => self.toast(format!("Could not save: {e}"), cx),
        }
        cx.notify();
        true
    }
}
