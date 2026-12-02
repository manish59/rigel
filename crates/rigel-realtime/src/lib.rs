//! Realtime protocol clients: WebSocket, SSE, Socket.IO v4 and GraphQL
//! subscriptions (graphql-transport-ws), plus the saved-connection model.

pub mod gqlws;
pub mod handshake;
pub mod log;
pub mod model;
mod redact;
pub mod socketio;
pub mod sse;
pub mod tls;
pub mod ws;

pub use log::{Direction, EntryKind, LogEntry, MessageLog, Payload};

/// Errors from realtime clients.
#[derive(Debug, thiserror::Error)]
pub enum RealtimeError {
    /// Bad URL, header, payload or option.
    #[error("invalid input: {0}")]
    Invalid(String),
    /// Connection or protocol failure.
    #[error("{0}")]
    Transport(String),
    /// An operation exceeded its deadline.
    #[error("timed out: {0}")]
    Timeout(String),
    /// The connection is closed.
    #[error("connection closed")]
    Closed,
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, RealtimeError>;
