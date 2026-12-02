//! SIEM sinks: syslog (RFC 5424 over TLS), HTTPS webhook (HMAC-signed), Splunk HEC,
//! OTLP/HTTP logs (JSON) and S3-compatible object batches (SigV4). All hand-written.
//!
//! A sink delivers a batch of event payloads (see [`super::outbox::event_payload`]); every
//! event carries a stable `event_id`, so receivers can de-duplicate the at-least-once stream.

pub mod http;
pub mod mac;
pub mod syslog;

use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Supported sink kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// RFC 5424 over TCP+TLS (RFC 5425 octet-counting framing).
    Syslog,
    /// HMAC-signed HTTPS POST.
    Webhook,
    /// Splunk HTTP Event Collector.
    Splunk,
    /// OpenTelemetry logs over HTTP, JSON encoding.
    Otlp,
    /// S3-compatible object store, one NDJSON object per batch.
    S3,
}

impl Kind {
    /// Parse the stored name.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "syslog" => Kind::Syslog,
            "webhook" => Kind::Webhook,
            "splunk" => Kind::Splunk,
            "otlp" => Kind::Otlp,
            "s3" => Kind::S3,
            _ => return None,
        })
    }

    /// Stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Syslog => "syslog",
            Kind::Webhook => "webhook",
            Kind::Splunk => "splunk",
            Kind::Otlp => "otlp",
            Kind::S3 => "s3",
        }
    }
}

/// A sink ready to deliver (credentials already decrypted).
pub struct SinkSpec {
    /// Kind.
    pub kind: Kind,
    /// Owning org (used in object keys and resource attributes).
    pub org_id: Uuid,
    /// Non-secret configuration.
    pub config: Value,
    /// Decrypted credential (HMAC key, HEC token, bearer token or AWS credentials JSON).
    pub secret: Option<String>,
}

fn str_of<'a>(c: &'a Value, k: &str) -> Option<&'a str> {
    c.get(k).and_then(Value::as_str)
}

fn text(c: &Value, k: &str, max: usize) -> Result<Option<String>, String> {
    match c.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= max && !s.chars().any(char::is_control) => {
            Ok(Some(s.clone()))
        }
        _ => Err(format!("{k} must be a short string")),
    }
}

fn int(c: &Value, k: &str, lo: i64, hi: i64) -> Result<Option<i64>, String> {
    match c.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|n| (lo..=hi).contains(n))
            .map(Some)
            .ok_or_else(|| format!("{k} must be an integer from {lo} to {hi}")),
    }
}

fn url_field(c: &Value, k: &str) -> Result<String, String> {
    let s = str_of(c, k).ok_or_else(|| format!("{k} is required"))?;
    let u = url::Url::parse(s).map_err(|_| format!("{k} is not a valid URL"))?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(format!(
            "{k} must be an http(s) URL without credentials, query or fragment"
        ));
    }
    Ok(s.trim_end_matches('/').to_string())
}

fn host_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

/// Validate a sink definition and return the normalised, secret-free configuration.
/// Unknown keys are dropped so nothing secret can ride along in `config`.
pub fn validate(kind: Kind, config: &Value, secret: Option<&str>) -> Result<Value, String> {
    if !config.is_object() {
        return Err("config must be an object".into());
    }
    let mut out = Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            out.insert(k.to_string(), v);
        }
    };
    match kind {
        Kind::Webhook => {
            put("url", Some(json!(url_field(config, "url")?)));
            put("retries", int(config, "retries", 0, 5)?.map(|n| json!(n)));
            put(
                "retry_base_ms",
                int(config, "retry_base_ms", 1, 5000)?.map(|n| json!(n)),
            );
            if secret.is_none_or(|s| s.len() < 16 || s.len() > 512) {
                return Err("webhook needs a signing secret of 16 to 512 characters".into());
            }
        }
        Kind::Splunk => {
            put("url", Some(json!(url_field(config, "url")?)));
            for k in ["index", "source", "sourcetype", "host"] {
                put(k, text(config, k, 128)?.map(Value::from));
            }
            if secret.is_none_or(|s| s.is_empty() || s.len() > 512) {
                return Err("splunk needs a HEC token".into());
            }
        }
        Kind::Otlp => {
            put("url", Some(json!(url_field(config, "url")?)));
            if secret.is_some_and(|s| s.len() > 2048) {
                return Err("bearer token too long".into());
            }
        }
        Kind::S3 => {
            put("endpoint", Some(json!(url_field(config, "endpoint")?)));
            let region = str_of(config, "region").unwrap_or("");
            if region.is_empty()
                || region.len() > 32
                || !region
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err("region is required".into());
            }
            put("region", Some(json!(region)));
            let bucket = str_of(config, "bucket").unwrap_or("");
            if bucket.len() < 3
                || bucket.len() > 63
                || !bucket
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.'))
            {
                return Err("bucket is required".into());
            }
            put("bucket", Some(json!(bucket)));
            if let Some(p) = text(config, "prefix", 128)? {
                let p = p.trim_start_matches('/').to_string();
                if p.contains("..")
                    || !p
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
                {
                    return Err("prefix may only contain letters, digits and / _ . -".into());
                }
                put("prefix", Some(json!(p)));
            }
            let creds: Value = serde_json::from_str(secret.unwrap_or("")).unwrap_or(Value::Null);
            if str_of(&creds, "access_key_id").is_none()
                || str_of(&creds, "secret_access_key").is_none()
            {
                return Err(
                    "s3 needs credentials JSON with access_key_id and secret_access_key".into(),
                );
            }
        }
        Kind::Syslog => {
            let host = str_of(config, "host").unwrap_or("");
            if !host_ok(host) {
                return Err("host is required".into());
            }
            put("host", Some(json!(host)));
            put(
                "port",
                Some(json!(int(config, "port", 1, 65535)?.unwrap_or(6514))),
            );
            put(
                "facility",
                Some(json!(int(config, "facility", 0, 23)?.unwrap_or(13))),
            );
            put("hostname", text(config, "hostname", 255)?.map(Value::from));
            if let Some(pem) = text(config, "ca_pem", 16 * 1024)? {
                if !pem.contains("BEGIN CERTIFICATE") {
                    return Err("ca_pem must be a PEM certificate".into());
                }
                put("ca_pem", Some(json!(pem)));
            }
        }
    }
    Ok(Value::Object(out))
}

/// URL to vet against the egress policy before connecting (`https://host:port/` for syslog).
pub fn egress_url(kind: Kind, config: &Value, allow_insecure: bool) -> Option<String> {
    match kind {
        Kind::Syslog => {
            let scheme = if allow_insecure { "http" } else { "https" };
            Some(format!(
                "{scheme}://{}:{}/",
                str_of(config, "host")?,
                config.get("port").and_then(Value::as_u64).unwrap_or(6514)
            ))
        }
        Kind::S3 => str_of(config, "endpoint").map(String::from),
        _ => str_of(config, "url").map(String::from),
    }
}

/// Apply the server's outbound rules (public hosts only unless the operator allows more).
pub async fn check_egress(
    kind: Kind,
    config: &Value,
    allow_insecure: bool,
    allow: &[String],
) -> Result<(), String> {
    let target = egress_url(kind, config, allow_insecure).ok_or("sink has no destination")?;
    let base = url::Url::parse(&target).map_err(|_| "unparsable destination".to_string())?;
    crate::oidc::check_outbound(&target, &base, allow_insecure, allow)
        .await
        .map_err(|e| format!("destination not allowed: {e}"))
}

/// Deliver one batch. Errors never contain credentials.
pub async fn deliver(
    client: &openidconnect::reqwest::Client,
    spec: &SinkSpec,
    events: &[Value],
) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    match spec.kind {
        Kind::Webhook => http::webhook(client, spec, events).await,
        Kind::Splunk => http::splunk(client, spec, events).await,
        Kind::Otlp => http::otlp(client, spec, events).await,
        Kind::S3 => http::s3(client, spec, events).await,
        Kind::Syslog => syslog::send(spec, events).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_normalises_and_rejects() {
        let ok = validate(
            Kind::Webhook,
            &json!({"url": "https://siem.example/hook", "evil": "x", "retries": 2}),
            Some("0123456789abcdef"),
        )
        .unwrap();
        assert_eq!(
            ok,
            json!({"url": "https://siem.example/hook", "retries": 2})
        );
        for (kind, cfg, sec) in [
            (
                Kind::Webhook,
                json!({"url": "https://siem.example"}),
                Some("short"),
            ),
            (
                Kind::Webhook,
                json!({"url": "ftp://x"}),
                Some("0123456789abcdef"),
            ),
            (
                Kind::Webhook,
                json!({"url": "https://u:p@x.example"}),
                Some("0123456789abcdef"),
            ),
            (Kind::Splunk, json!({"url": "https://h"}), None),
            (
                Kind::S3,
                json!({"endpoint": "https://s3.example", "region": "us-east-1", "bucket": "b"}),
                Some("{}"),
            ),
            (
                Kind::S3,
                json!({"endpoint": "https://s3.example", "region": "us-east-1", "bucket": "logs", "prefix": "../x"}),
                Some(r#"{"access_key_id":"a","secret_access_key":"b"}"#),
            ),
            (Kind::Syslog, json!({"host": "bad host"}), None),
            (Kind::Syslog, json!({"host": "h", "ca_pem": "nope"}), None),
        ] {
            assert!(validate(kind, &cfg, sec).is_err(), "{cfg}");
        }
        assert!(
            validate(
                Kind::Otlp,
                &json!({"url": "https://otel.example:4318"}),
                None
            )
            .is_ok()
        );
        let sy = validate(Kind::Syslog, &json!({"host": "log.example"}), None).unwrap();
        assert_eq!(sy["port"], 6514);
    }
}
