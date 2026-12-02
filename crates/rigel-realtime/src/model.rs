//! Saved realtime connections (`*.ws.toml`). Minimal on purpose; moves to
//! `rigel-model` later.

use std::path::Path;

use rigel_model::{Auth, KeyValue};
use serde::{Deserialize, Serialize};

/// Which protocol a saved connection speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    /// Plain WebSocket.
    #[default]
    Websocket,
    /// Server-Sent Events.
    Sse,
    /// Socket.IO v4.
    SocketIo,
    /// GraphQL subscriptions (graphql-transport-ws).
    GraphqlWs,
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

/// A message saved with a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMessage {
    /// Display name.
    pub name: String,
    /// Body format.
    #[serde(default)]
    pub format: MessageFormat,
    /// Body (for Socket.IO: JSON array of arguments; for GraphQL: the query).
    pub body: String,
    /// Socket.IO event name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

/// A saved connection definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealtimeConnection {
    /// Display name.
    pub name: String,
    /// Protocol.
    #[serde(default)]
    pub kind: ConnectionKind,
    /// URL (may contain `{{variables}}`).
    pub url: String,
    /// Skip TLS verification.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insecure: bool,
    /// Auto-reconnect.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reconnect: bool,
    /// Requested subprotocols.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subprotocols: Vec<String>,
    /// Socket.IO namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Authentication.
    #[serde(default, skip_serializing_if = "Auth::is_inherit")]
    pub auth: Auth,
    /// Handshake headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Saved messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<SavedMessage>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl RealtimeConnection {
    /// New connection with defaults.
    pub fn new(name: impl Into<String>, kind: ConnectionKind, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            url: url.into(),
            insecure: false,
            reconnect: false,
            subprotocols: vec![],
            namespace: None,
            auth: Auth::Inherit,
            headers: vec![],
            messages: vec![],
        }
    }
}

/// Error loading or saving a connection file.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// I/O failure.
    #[error("{path}: {source}")]
    Io {
        /// File path.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// Parse failure.
    #[error("{path}: {message}")]
    Parse {
        /// File path.
        path: String,
        /// Description.
        message: String,
    },
}

/// Load a `*.ws.toml` file.
pub fn load(path: &Path) -> Result<RealtimeConnection, ModelError> {
    let text = std::fs::read_to_string(path).map_err(|source| ModelError::Io {
        path: path.display().to_string(),
        source,
    })?;
    toml::from_str(&text).map_err(|e| ModelError::Parse {
        path: path.display().to_string(),
        message: e.to_string(),
    })
}

/// Save a connection as TOML.
pub fn save(path: &Path, conn: &RealtimeConnection) -> Result<(), ModelError> {
    let text = toml::to_string_pretty(conn).map_err(|e| ModelError::Parse {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    std::fs::write(path, text).map_err(|source| ModelError::Io {
        path: path.display().to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut c = RealtimeConnection::new("chat", ConnectionKind::SocketIo, "{{host}}/chat");
        c.namespace = Some("/chat".into());
        c.reconnect = true;
        c.subprotocols = vec!["v1".into()];
        c.auth = Auth::Bearer {
            token: "{{t}}".into(),
        };
        c.headers = vec![KeyValue::new("X-A", "1")];
        c.messages = vec![SavedMessage {
            name: "hello".into(),
            format: MessageFormat::Json,
            body: "[1]".into(),
            event: Some("greet".into()),
        }];
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chat.ws.toml");
        save(&p, &c).unwrap();
        assert_eq!(load(&p).unwrap(), c);
    }

    #[test]
    fn minimal_file() {
        let c: RealtimeConnection = toml::from_str("name='x'\nurl='ws://h'\n").unwrap();
        assert_eq!(c.kind, ConnectionKind::Websocket);
    }
}
