//! MQTT, AMQP 0-9-1 (RabbitMQ) and NATS (+ JetStream) clients.
//!
//! Each protocol has a `*Config` (connection settings with a redacting `Debug`), a client that
//! connects, publishes and subscribes, and a bounded [`MessageBuffer`] for received messages.
//! Saved requests live in [`model`] (`*.mqtt.toml`, `*.amqp.toml`, `*.nats.toml`).

pub mod amqp;
pub mod buffer;
pub mod management;
pub mod model;
pub mod mqtt;
pub mod nats;
pub mod payload;
pub mod search;
pub mod smtp;
pub mod tls;
pub mod wildcard;

pub use buffer::MessageBuffer;
pub use payload::{PayloadFormat, Received};
pub use tls::TlsOptions;

/// Errors from the messaging clients.
#[derive(Debug, thiserror::Error)]
pub enum MessagingError {
    /// Bad configuration or input (never contains secrets).
    #[error("{0}")]
    Config(String),
    /// Connection or protocol failure.
    #[error("{0}")]
    Transport(String),
    /// An operation timed out.
    #[error("timed out: {0}")]
    Timeout(&'static str),
    /// File I/O failure.
    #[error("{path}: {source}")]
    Io {
        /// Path involved.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, MessagingError>;

pub(crate) fn transport(e: impl std::fmt::Display) -> MessagingError {
    MessagingError::Transport(e.to_string())
}

/// `<redacted>` / `None` for an optional secret in `Debug` output.
pub(crate) fn secret<T>(v: &Option<T>) -> &'static str {
    if v.is_some() { "<redacted>" } else { "None" }
}
