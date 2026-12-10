//! Captured items: mail, webhook requests and SMS/push messages.

use serde::{Deserialize, Serialize};

/// Which kind of thing was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    /// An e-mail received by the SMTP catcher.
    Mail,
    /// A request received on `/hooks/**`.
    Webhook,
    /// A Twilio / SNS / FCM message.
    Sms,
}

impl Channel {
    /// Parse `mail`, `webhook` or `sms`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mail" => Some(Self::Mail),
            "webhook" => Some(Self::Webhook),
            "sms" => Some(Self::Sms),
            _ => None,
        }
    }
}

/// `name <address>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    /// Display name, when present.
    pub name: Option<String>,
    /// The address (`user@host`).
    pub address: String,
}

/// A mail attachment (or inline part).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// File name, when the sender gave one.
    pub filename: Option<String>,
    /// MIME type.
    pub content_type: String,
    /// Size in bytes.
    pub size: usize,
    /// The decoded bytes.
    #[serde(with = "b64")]
    pub data: Vec<u8>,
}

/// A parsed e-mail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    /// SMTP `MAIL FROM`.
    pub envelope_from: String,
    /// SMTP `RCPT TO` list (includes Bcc recipients).
    pub envelope_to: Vec<String>,
    /// `From:` header.
    pub from: Vec<Mailbox>,
    /// `To:` header.
    pub to: Vec<Mailbox>,
    /// `Cc:` header.
    pub cc: Vec<Mailbox>,
    /// `Bcc:` header.
    pub bcc: Vec<Mailbox>,
    /// Decoded subject.
    pub subject: String,
    /// `Date:` header (RFC 3339).
    pub date: Option<String>,
    /// Plain-text body.
    pub text: Option<String>,
    /// HTML body.
    pub html: Option<String>,
    /// All headers, decoded, in order.
    pub headers: Vec<(String, String)>,
    /// Attachments.
    pub attachments: Vec<Attachment>,
    /// Distinct http(s) links found in the text and HTML bodies.
    pub links: Vec<String>,
    /// Size of the raw message.
    pub size: usize,
    /// The raw message as received (lossy UTF-8), for the Raw view.
    #[serde(default)]
    pub raw: String,
}

/// A request received by the webhook catcher.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Webhook {
    /// HTTP method.
    pub method: String,
    /// Request path.
    pub path: String,
    /// Raw query string (no `?`).
    pub query: String,
    /// Headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    #[serde(with = "b64")]
    pub body: Vec<u8>,
}

/// A captured SMS or push notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sms {
    /// `twilio`, `sns` or `fcm`.
    pub provider: String,
    /// Phone number, topic ARN, device token or topic.
    pub to: String,
    /// Sender, when the API has one.
    pub from: Option<String>,
    /// Message text.
    pub body: String,
    /// The provider's request fields as received.
    pub raw: serde_json::Value,
}

/// The payload of a captured item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "channel", rename_all = "lowercase")]
pub enum Payload {
    /// E-mail.
    Mail(Box<Mail>),
    /// Webhook request.
    Webhook(Webhook),
    /// SMS / push.
    Sms(Sms),
}

/// One stored item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// Increasing id, unique within the store (and across restarts when persisted).
    pub id: u64,
    /// Run the item belongs to (from the address, URL path or header).
    pub run_id: Option<String>,
    /// Receive time, milliseconds since the Unix epoch.
    pub received_ms: u64,
    /// Content.
    #[serde(flatten)]
    pub payload: Payload,
}

impl Item {
    /// The item's channel.
    pub fn channel(&self) -> Channel {
        match self.payload {
            Payload::Mail(_) => Channel::Mail,
            Payload::Webhook(_) => Channel::Webhook,
            Payload::Sms(_) => Channel::Sms,
        }
    }

    /// Approximate memory use, for the store's byte accounting.
    pub fn size(&self) -> usize {
        match &self.payload {
            // The raw text plus the parsed copy.
            Payload::Mail(m) => (m.size * 2).max(256),
            Payload::Webhook(w) => w.body.len() + 256,
            Payload::Sms(s) => s.body.len() + 256,
        }
    }
}

/// Serde helper: bytes as base64.
mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}

/// Run id from an address like `run-abc+signup@example.test` -> `abc`.
pub fn run_id_from_address(addr: &str) -> Option<String> {
    let local = addr.rsplit_once('@').map_or(addr, |(l, _)| l);
    let rest = local.strip_prefix("run-")?;
    let id = rest.split('+').next()?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// Run id from a segment like `run-abc` -> `abc`.
pub fn run_id_from_segment(seg: &str) -> Option<String> {
    let id = seg.strip_prefix("run-")?;
    (!id.is_empty()).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids() {
        assert_eq!(
            run_id_from_address("run-a1+signup@x.test").as_deref(),
            Some("a1")
        );
        assert_eq!(run_id_from_address("run-a1@x.test").as_deref(), Some("a1"));
        assert_eq!(run_id_from_address("bob@x.test"), None);
        assert_eq!(run_id_from_segment("run-9").as_deref(), Some("9"));
        assert_eq!(run_id_from_segment("stripe"), None);
    }
}
