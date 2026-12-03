//! Realtime view-model: the connection form, message composition and the
//! "expect a message" assertion. Pure logic, unit tested.

use std::path::{Path, PathBuf};

use rigel_model::{Auth, KeyValue};
use rigel_realtime::model::{ConnectionKind, MessageFormat, RealtimeConnection, SavedMessage};
use rigel_realtime::ws::PayloadFormat;
use serde_json::Value;

use crate::panels::protocols::model::{header_secrets, parse_pairs};

/// Which protocol the tab speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    /// Plain WebSocket.
    #[default]
    WebSocket,
    /// Socket.IO v4.
    SocketIo,
    /// Server-Sent Events.
    Sse,
    /// GraphQL subscriptions over graphql-transport-ws.
    GraphQl,
}

impl Kind {
    /// All kinds in tab order.
    pub const ALL: [Kind; 4] = [Kind::WebSocket, Kind::SocketIo, Kind::Sse, Kind::GraphQl];

    /// Button caption.
    pub fn name(self) -> &'static str {
        match self {
            Kind::WebSocket => "WebSocket",
            Kind::SocketIo => "Socket.IO",
            Kind::Sse => "SSE",
            Kind::GraphQl => "GraphQL",
        }
    }

    /// True when the compose box can send anything.
    pub fn can_send(self) -> bool {
        self != Kind::Sse
    }

    /// The saved-file kind.
    pub fn connection_kind(self) -> ConnectionKind {
        match self {
            Kind::WebSocket => ConnectionKind::Websocket,
            Kind::SocketIo => ConnectionKind::SocketIo,
            Kind::Sse => ConnectionKind::Sse,
            Kind::GraphQl => ConnectionKind::GraphqlWs,
        }
    }

    /// From the saved-file kind.
    pub fn from_connection(k: ConnectionKind) -> Self {
        match k {
            ConnectionKind::Websocket => Kind::WebSocket,
            ConnectionKind::SocketIo => Kind::SocketIo,
            ConnectionKind::Sse => Kind::Sse,
            ConnectionKind::GraphqlWs => Kind::GraphQl,
        }
    }
}

/// How the handshake is authenticated.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AuthKind {
    /// No auth.
    #[default]
    None,
    /// `Authorization: Bearer`.
    Bearer,
    /// `Authorization: Basic`.
    Basic,
}

/// A snapshot of the connection form.
#[derive(Clone, Debug, Default)]
pub struct Form {
    /// Protocol.
    pub kind: Kind,
    /// URL, may hold `{{variables}}`.
    pub url: String,
    /// `Name: value` lines.
    pub headers: String,
    /// Auth type.
    pub auth: AuthKind,
    /// Bearer token or basic user.
    pub token: String,
    /// Basic password.
    pub password: String,
    /// Socket.IO namespace.
    pub namespace: String,
    /// Comma separated WebSocket subprotocols.
    pub subprotocols: String,
    /// GraphQL `connection_init` payload (JSON).
    pub init_payload: String,
    /// Skip TLS verification.
    pub insecure: bool,
    /// Reconnect after drops.
    pub reconnect: bool,
    /// The item's Authorization from the HTTP auth panel; wins over `auth`.
    pub full_auth: Option<Auth>,
}

/// What the background session needs to connect.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Protocol.
    pub kind: Kind,
    /// URL before variable resolution.
    pub url: String,
    /// Headers before variable resolution.
    pub headers: Vec<KeyValue>,
    /// Auth (variables unresolved).
    pub auth: Auth,
    /// Skip TLS verification.
    pub insecure: bool,
    /// Reconnect after drops.
    pub reconnect: bool,
    /// Requested subprotocols.
    pub subprotocols: Vec<String>,
    /// Socket.IO namespace (`/` default).
    pub namespace: String,
    /// GraphQL init payload.
    pub init_payload: Option<Value>,
}

impl Form {
    /// Validate the form and build the connection plan.
    pub fn plan(&self) -> Result<Plan, String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err("Enter a URL".into());
        }
        let headers = parse_pairs(&self.headers)?
            .into_iter()
            .map(|(k, v)| KeyValue::new(k, v))
            .collect();
        let auth = match self.auth {
            _ if self.full_auth.is_some() => match self.full_auth.clone() {
                Some(Auth::Inherit) | None => Auth::None,
                Some(a) => a,
            },
            AuthKind::None => Auth::None,
            AuthKind::Bearer if self.token.trim().is_empty() => {
                return Err("Bearer auth needs a token".into());
            }
            AuthKind::Bearer => Auth::Bearer {
                token: self.token.trim().to_owned(),
            },
            AuthKind::Basic => Auth::Basic {
                username: self.token.trim().to_owned(),
                password: self.password.clone(),
            },
        };
        let init_payload = match self.init_payload.trim() {
            "" => None,
            t => Some(
                serde_json::from_str::<Value>(t)
                    .map_err(|e| format!("connection_init payload is not JSON: {e}"))?,
            ),
        };
        let ns = self.namespace.trim();
        Ok(Plan {
            kind: self.kind,
            url: url.to_owned(),
            headers,
            auth,
            insecure: self.insecure,
            reconnect: self.reconnect,
            subprotocols: self
                .subprotocols
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            namespace: if ns.is_empty() {
                "/".into()
            } else {
                ns.to_owned()
            },
            init_payload,
        })
    }

    /// Values that must never appear in the log.
    pub fn secrets(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(pairs) = parse_pairs(&self.headers) {
            out.extend(header_secrets(&pairs));
        }
        match &self.full_auth {
            Some(Auth::Bearer { token }) => out.push(token.trim().to_owned()),
            Some(Auth::Basic { password, .. }) => out.push(password.clone()),
            Some(Auth::ApiKey { value, .. }) => out.push(value.clone()),
            _ => {}
        }
        match self.auth {
            AuthKind::Bearer => out.push(self.token.trim().to_owned()),
            AuthKind::Basic => out.push(self.password.clone()),
            AuthKind::None => {}
        }
        out.retain(|s| s.len() >= 4);
        out
    }

    /// The saved-file form of this connection (variables kept unresolved).
    pub fn to_connection(&self, name: &str, messages: &[SavedMessage]) -> RealtimeConnection {
        let mut c = RealtimeConnection::new(name, self.kind.connection_kind(), self.url.trim());
        c.insecure = self.insecure;
        c.reconnect = self.reconnect;
        c.subprotocols = self
            .subprotocols
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let ns = self.namespace.trim();
        c.namespace = (!ns.is_empty() && ns != "/").then(|| ns.to_owned());
        c.headers = parse_pairs(&self.headers)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| KeyValue::new(k, v))
            .collect();
        c.auth = match self.auth {
            _ if self.full_auth.is_some() => self.full_auth.clone().unwrap_or_default(),
            AuthKind::None => Auth::Inherit,
            AuthKind::Bearer => Auth::Bearer {
                token: self.token.trim().to_owned(),
            },
            AuthKind::Basic => Auth::Basic {
                username: self.token.trim().to_owned(),
                password: self.password.clone(),
            },
        };
        c.messages = messages.to_vec();
        c
    }

    /// The form for a saved connection.
    pub fn from_connection(c: &RealtimeConnection) -> Self {
        let (auth, token, password) = match &c.auth {
            Auth::Bearer { token } => (AuthKind::Bearer, token.clone(), String::new()),
            Auth::Basic { username, password } => {
                (AuthKind::Basic, username.clone(), password.clone())
            }
            _ => (AuthKind::None, String::new(), String::new()),
        };
        Form {
            kind: Kind::from_connection(c.kind),
            url: c.url.clone(),
            headers: c
                .headers
                .iter()
                .filter(|h| h.enabled)
                .map(|h| format!("{}: {}", h.key, h.value))
                .collect::<Vec<_>>()
                .join("\n"),
            auth,
            token,
            password,
            namespace: c.namespace.clone().unwrap_or_default(),
            subprotocols: c.subprotocols.join(", "),
            init_payload: String::new(),
            insecure: c.insecure,
            reconnect: c.reconnect,
            full_auth: Some(c.auth.clone()),
        }
    }
}

/// How the compose box is interpreted for WebSocket.
pub const FORMATS: [(&str, MessageFormat); 4] = [
    ("Text", MessageFormat::Text),
    ("JSON", MessageFormat::Json),
    ("Hex", MessageFormat::Hex),
    ("Base64", MessageFormat::Base64),
];

/// The engine's payload format for a saved-message format.
pub fn payload_format(f: MessageFormat) -> PayloadFormat {
    match f {
        MessageFormat::Text => PayloadFormat::Text,
        MessageFormat::Json => PayloadFormat::Json,
        MessageFormat::Hex => PayloadFormat::Hex,
        MessageFormat::Base64 => PayloadFormat::Base64,
    }
}

/// A command for the running session.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// Send a WebSocket frame.
    Send {
        /// Interpretation of `text`.
        fmt: PayloadFormat,
        /// The message as typed.
        text: String,
    },
    /// Emit a Socket.IO event.
    Emit {
        /// Event name.
        event: String,
        /// Arguments.
        args: Vec<Value>,
    },
    /// Start a GraphQL operation.
    Subscribe {
        /// Query text.
        query: String,
        /// Variables.
        variables: Option<Value>,
    },
    /// Close the connection.
    Close,
}

/// Build the command for the compose box. `extra` is the Socket.IO event name
/// or the GraphQL variables JSON.
pub fn build_cmd(
    kind: Kind,
    format: MessageFormat,
    body: &str,
    extra: &str,
) -> Result<Cmd, String> {
    match kind {
        Kind::Sse => Err("SSE is receive-only".into()),
        Kind::WebSocket => {
            if body.is_empty() {
                return Err("Write a message first".into());
            }
            Ok(Cmd::Send {
                fmt: payload_format(format),
                text: body.to_owned(),
            })
        }
        Kind::SocketIo => {
            let event = extra.trim();
            if event.is_empty() {
                return Err("Enter an event name".into());
            }
            let args = match body.trim() {
                "" => Vec::new(),
                t => match serde_json::from_str::<Value>(t)
                    .map_err(|e| format!("arguments are not JSON: {e}"))?
                {
                    Value::Array(a) => a,
                    other => vec![other],
                },
            };
            Ok(Cmd::Emit {
                event: event.to_owned(),
                args,
            })
        }
        Kind::GraphQl => {
            if body.trim().is_empty() {
                return Err("Write a subscription query".into());
            }
            let variables = match extra.trim() {
                "" => None,
                t => Some(
                    serde_json::from_str::<Value>(t)
                        .map_err(|e| format!("variables are not JSON: {e}"))?,
                ),
            };
            Ok(Cmd::Subscribe {
                query: body.to_owned(),
                variables,
            })
        }
    }
}

/// True when `body` is JSON with a value at `path` (equal to `equals` when
/// given). An empty path with `equals` is a plain substring test.
pub fn line_matches(body: &str, path: &str, equals: Option<&str>) -> bool {
    let path = path.trim();
    if path.is_empty() {
        return equals.is_some_and(|e| !e.is_empty() && body.contains(e));
    }
    let Ok(doc) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let Some(found) = rigel_queues::wait::json_at(&doc, path) else {
        return false;
    };
    match equals {
        None => true,
        Some(want) => {
            let want_v = serde_json::from_str::<Value>(want)
                .unwrap_or_else(|_| Value::String(want.to_owned()));
            found == want_v || found.as_str().is_some_and(|s| s == want)
        }
    }
}

/// Outcome of an expectation.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum ExpectStatus {
    /// Not started.
    #[default]
    Idle,
    /// Waiting for a matching message.
    Waiting,
    /// A message matched (its log sequence number is not tracked across eviction).
    Passed,
    /// Nothing matched in time.
    Failed(String),
}

/// "Expect a message matching JSONPath within N seconds".
#[derive(Clone, Debug, Default)]
pub struct Expect {
    /// JSONPath (or empty with `equals` for a substring).
    pub path: String,
    /// Required value.
    pub equals: Option<String>,
    /// Deadline in epoch ms while waiting.
    pub deadline_ms: u64,
    /// Current outcome.
    pub status: ExpectStatus,
}

impl Expect {
    /// Start waiting at `now_ms` for up to `secs` seconds.
    pub fn start(path: &str, equals: &str, secs: f64, now_ms: u64) -> Result<Self, String> {
        let path = path.trim();
        let equals = (!equals.trim().is_empty()).then(|| equals.trim().to_owned());
        if path.is_empty() && equals.is_none() {
            return Err("Enter a JSONPath (and optionally a value)".into());
        }
        if !(secs.is_finite() && secs > 0.0) {
            return Err("Timeout must be a positive number of seconds".into());
        }
        Ok(Expect {
            path: path.to_owned(),
            equals,
            deadline_ms: now_ms + (secs.min(3600.0) * 1000.0) as u64,
            status: ExpectStatus::Waiting,
        })
    }

    /// Offer a received message body; true when this call made it pass.
    pub fn feed(&mut self, body: &str, now_ms: u64) -> bool {
        if self.status != ExpectStatus::Waiting {
            return false;
        }
        if line_matches(body, &self.path, self.equals.as_deref()) {
            self.status = ExpectStatus::Passed;
            return true;
        }
        self.tick(now_ms);
        false
    }

    /// Fail when the deadline passed; true when this call made it fail.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        if self.status == ExpectStatus::Waiting && now_ms >= self.deadline_ms {
            self.status = ExpectStatus::Failed(format!(
                "no message matched {} in time",
                if self.path.is_empty() {
                    "the text".to_owned()
                } else {
                    self.path.clone()
                }
            ));
            return true;
        }
        false
    }

    /// One-line description for the log and the pill.
    pub fn describe(&self) -> String {
        let what = if self.path.is_empty() {
            format!("contains {}", self.equals.as_deref().unwrap_or(""))
        } else {
            match &self.equals {
                Some(v) => format!("{} == {v}", self.path),
                None => self.path.clone(),
            }
        };
        match &self.status {
            ExpectStatus::Idle => format!("expect {what}"),
            ExpectStatus::Waiting => format!("waiting for {what}"),
            ExpectStatus::Passed => format!("PASS {what}"),
            ExpectStatus::Failed(why) => format!("FAIL {what}: {why}"),
        }
    }
}

/// Directory holding a collection's saved realtime connections.
pub fn saved_dir(root: &Path) -> PathBuf {
    root.join("realtime")
}

/// `*.ws.toml` files under the collection root and its `realtime/` folder.
pub fn list_saved(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [root.to_path_buf(), saved_dir(root)] {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let realtime_req = name.ends_with(".req.toml")
                && rigel_workspace::load_request(&p).is_ok_and(|r| r.kind.is_realtime());
            if name.ends_with(".ws.toml") || realtime_req {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// A safe file stem for a connection name.
pub fn file_stem(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches(|c| c == '-' || c == '.').to_owned();
    if s.is_empty() { "connection".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form {
            url: "ws://h/{{path}}".into(),
            headers: "X-A: 1\nAuthorization: Bearer abcd1234".into(),
            ..Form::default()
        }
    }

    #[test]
    fn plan_maps_form_to_engine_config() {
        let mut f = form();
        f.auth = AuthKind::Bearer;
        f.token = " tok-123 ".into();
        f.subprotocols = "a, b,,".into();
        f.insecure = true;
        let p = f.plan().unwrap();
        assert_eq!(p.headers.len(), 2);
        assert_eq!(p.headers[0].key, "X-A");
        assert!(matches!(p.auth, Auth::Bearer { ref token } if token == "tok-123"));
        assert_eq!(p.subprotocols, ["a", "b"]);
        assert_eq!(p.namespace, "/");
        assert!(p.insecure);
    }

    #[test]
    fn plan_rejects_bad_input() {
        assert!(Form::default().plan().is_err());
        let mut f = form();
        f.headers = "oops".into();
        assert!(f.plan().is_err());
        let mut f = form();
        f.auth = AuthKind::Bearer;
        assert!(f.plan().is_err());
        let mut f = form();
        f.init_payload = "{bad".into();
        assert!(f.plan().is_err());
    }

    #[test]
    fn secrets_cover_headers_and_auth() {
        let mut f = form();
        f.auth = AuthKind::Basic;
        f.token = "user".into();
        f.password = "hunter22".into();
        let s = f.secrets();
        assert!(s.contains(&"abcd1234".to_owned()));
        assert!(s.contains(&"hunter22".to_owned()));
        assert!(!s.contains(&"user".to_owned()));
    }

    #[test]
    fn saved_connection_round_trips_through_the_file_format() {
        let mut f = form();
        f.kind = Kind::SocketIo;
        f.namespace = "/chat".into();
        f.reconnect = true;
        f.auth = AuthKind::Bearer;
        f.token = "t0k3n".into();
        let msgs = vec![SavedMessage {
            name: "hi".into(),
            format: MessageFormat::Json,
            body: "[1]".into(),
            event: Some("join".into()),
        }];
        let dir = tempfile::tempdir().unwrap();
        let path = saved_dir(dir.path()).join("chat.ws.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        rigel_realtime::model::save(&path, &f.to_connection("chat", &msgs)).unwrap();
        assert_eq!(list_saved(dir.path()), vec![path.clone()]);
        let back = rigel_realtime::model::load(&path).unwrap();
        let g = Form::from_connection(&back);
        assert_eq!(g.kind, Kind::SocketIo);
        assert_eq!(g.namespace, "/chat");
        assert!(g.reconnect);
        assert_eq!(g.token, "t0k3n");
        assert_eq!(back.messages, msgs);
    }

    #[test]
    fn compose_builds_commands() {
        let c = build_cmd(Kind::WebSocket, MessageFormat::Hex, "01 02", "").unwrap();
        assert_eq!(
            c,
            Cmd::Send {
                fmt: PayloadFormat::Hex,
                text: "01 02".into()
            }
        );
        assert!(build_cmd(Kind::WebSocket, MessageFormat::Text, "", "").is_err());
        assert!(build_cmd(Kind::Sse, MessageFormat::Text, "x", "").is_err());

        let c = build_cmd(Kind::SocketIo, MessageFormat::Json, "[1,\"a\"]", "join").unwrap();
        assert!(matches!(c, Cmd::Emit { ref args, .. } if args.len() == 2));
        let c = build_cmd(Kind::SocketIo, MessageFormat::Json, "{\"a\":1}", "e").unwrap();
        assert!(matches!(c, Cmd::Emit { ref args, .. } if args.len() == 1));
        assert!(build_cmd(Kind::SocketIo, MessageFormat::Json, "[1]", " ").is_err());
        assert!(build_cmd(Kind::SocketIo, MessageFormat::Json, "[1", "e").is_err());

        let c = build_cmd(
            Kind::GraphQl,
            MessageFormat::Text,
            "subscription{a}",
            "{\"x\":1}",
        )
        .unwrap();
        assert!(matches!(
            c,
            Cmd::Subscribe {
                variables: Some(_),
                ..
            }
        ));
        assert!(build_cmd(Kind::GraphQl, MessageFormat::Text, "q", "{bad").is_err());
    }

    #[test]
    fn matching_uses_jsonpath_and_values() {
        let body = r#"{"data":{"n":3,"tag":"ok"},"items":[{"id":7}]}"#;
        assert!(line_matches(body, "$.data.n", None));
        assert!(line_matches(body, "$.data.n", Some("3")));
        assert!(!line_matches(body, "$.data.n", Some("4")));
        assert!(line_matches(body, "$.data.tag", Some("ok")));
        assert!(line_matches(body, "$.items[0].id", Some("7")));
        assert!(!line_matches(body, "$.missing", None));
        assert!(!line_matches("not json", "$.a", None));
        assert!(line_matches("hello world", "", Some("world")));
    }

    #[test]
    fn expect_passes_or_times_out() {
        let mut e = Expect::start("$.ok", "true", 2.0, 1_000).unwrap();
        assert!(!e.feed("{\"ok\":false}", 1_500));
        assert_eq!(e.status, ExpectStatus::Waiting);
        assert!(e.feed("{\"ok\":true}", 1_900));
        assert_eq!(e.status, ExpectStatus::Passed);
        assert!(e.describe().starts_with("PASS"));

        let mut e = Expect::start("$.ok", "", 1.0, 0).unwrap();
        assert!(!e.tick(999));
        assert!(e.tick(1_000));
        assert!(matches!(e.status, ExpectStatus::Failed(_)));
        assert!(
            !e.feed("{\"ok\":1}", 1_100),
            "a failed expectation stays failed"
        );

        assert!(Expect::start("", "", 1.0, 0).is_err());
        assert!(Expect::start("$.a", "", 0.0, 0).is_err());
    }

    #[test]
    fn file_stems_are_safe() {
        assert_eq!(file_stem("My chat/room"), "My-chat-room");
        assert_eq!(file_stem("  "), "connection");
        assert_eq!(file_stem("../x"), "x");
    }
}
