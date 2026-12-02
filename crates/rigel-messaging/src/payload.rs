//! Payload encoding for publishing and rendering for display.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{MessagingError, Result};

/// How a payload string is turned into bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadFormat {
    /// UTF-8 text as is.
    #[default]
    Text,
    /// JSON text (validated, sent as is).
    Json,
    /// Base64-encoded binary.
    Base64,
}

impl std::str::FromStr for PayloadFormat {
    type Err = MessagingError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "base64" | "binary" => Ok(Self::Base64),
            other => Err(MessagingError::Config(format!(
                "unknown payload format `{other}` (text, json, base64)"
            ))),
        }
    }
}

/// Encode `body` per `format`.
pub fn encode(body: &str, format: PayloadFormat) -> Result<Vec<u8>> {
    match format {
        PayloadFormat::Text => Ok(body.as_bytes().to_vec()),
        PayloadFormat::Json => {
            serde_json::from_str::<Value>(body)
                .map_err(|e| MessagingError::Config(format!("payload is not valid JSON: {e}")))?;
            Ok(body.as_bytes().to_vec())
        }
        PayloadFormat::Base64 => STANDARD
            .decode(body.trim())
            .map_err(|e| MessagingError::Config(format!("payload is not valid base64: {e}"))),
    }
}

/// A message received from a broker, protocol-neutral.
#[derive(Debug, Clone, PartialEq)]
pub struct Received {
    /// Topic, routing key or subject.
    pub destination: String,
    /// Raw payload.
    pub payload: Vec<u8>,
    /// Headers / user properties in order.
    pub headers: Vec<(String, String)>,
    /// Reply-to subject or queue, if any.
    pub reply_to: Option<String>,
    /// Protocol-specific details (qos, retain, exchange, redelivered, stream sequence, ...).
    pub info: Vec<(String, String)>,
}

impl Received {
    /// Payload as text when it is valid UTF-8.
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.payload).ok()
    }

    /// JSON rendering: text payloads as `payload`, binary as `payload_base64`.
    pub fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("destination".into(), json!(self.destination));
        match self.text() {
            Some(t) => o.insert("payload".into(), json!(t)),
            None => o.insert(
                "payload_base64".into(),
                json!(STANDARD.encode(&self.payload)),
            ),
        };
        o.insert("size".into(), json!(self.payload.len()));
        if !self.headers.is_empty() {
            let h = self
                .headers
                .iter()
                .map(|(k, v)| json!({"name": k, "value": v}))
                .collect();
            o.insert("headers".into(), Value::Array(h));
        }
        if let Some(r) = &self.reply_to {
            o.insert("reply_to".into(), json!(r));
        }
        for (k, val) in &self.info {
            o.insert(k.clone(), json!(val));
        }
        Value::Object(o)
    }
}

/// Parse `Name: value` / `name=value` header arguments.
pub fn parse_header(s: &str) -> Result<(String, String)> {
    let (k, v) = s
        .split_once(':')
        .or_else(|| s.split_once('='))
        .ok_or_else(|| MessagingError::Config(format!("header `{s}` must be `Name: value`")))?;
    Ok((k.trim().to_owned(), v.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes() {
        assert_eq!(encode("hi", PayloadFormat::Text).unwrap(), b"hi");
        assert!(encode("{", PayloadFormat::Json).is_err());
        assert_eq!(encode("AAEC", PayloadFormat::Base64).unwrap(), [0, 1, 2]);
        assert!(encode("!!", PayloadFormat::Base64).is_err());
        assert_eq!(
            "binary".parse::<PayloadFormat>().unwrap(),
            PayloadFormat::Base64
        );
    }

    #[test]
    fn renders_binary_as_base64() {
        let r = Received {
            destination: "t".into(),
            payload: vec![0xff, 0x00],
            headers: vec![],
            reply_to: None,
            info: vec![("qos".into(), "1".into())],
        };
        let j = r.to_json();
        assert_eq!(j["payload_base64"], "/wA=");
        assert_eq!(j["qos"], "1");
    }

    #[test]
    fn headers() {
        assert_eq!(parse_header("A: b").unwrap(), ("A".into(), "b".into()));
        assert!(parse_header("nope").is_err());
    }
}
