//! Redis pub/sub + streams and cloud queue clients (SQS, SNS, Google Pub/Sub, Azure
//! Service Bus) over plain HTTP, with no cloud SDKs, plus [`wait::wait_for_message`] for
//! end-to-end assertions. Secrets are never printed: every config type has a redacting
//! `Debug`.

pub mod aws;
pub mod pubsub;
pub mod redis_client;
pub mod redrive;
pub mod search;
pub mod servicebus;
pub mod sns;
pub mod sqs;
pub mod wait;

pub use wait::{
    BatchReceive, BatchSource, Browsed, MAX_BROWSE, Message, MessageFilter, MessageSource,
    WaitError, wait_for_message,
};

use base64::Engine as _;

pub(crate) fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

pub(crate) fn unb64(s: &str) -> anyhow::Result<Vec<u8>> {
    Ok(base64::engine::general_purpose::STANDARD.decode(s.trim())?)
}

/// `***` for a present secret, `None` otherwise (for `Debug` impls).
pub(crate) fn redact(s: &Option<String>) -> Option<&'static str> {
    s.as_ref().map(|_| "***")
}

/// Shared HTTP client for the cloud queue clients.
pub(crate) fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("rigel/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// First 300 characters of a response body, for error messages.
pub(crate) fn excerpt(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(300).collect()
}
