//! Infrastructure checks (DNS, TCP, TLS, HTTP health) and auth-security tests.
//!
//! The probes are plain async functions used by `rigel check`, and are also
//! reachable from scripts as `pm.dns`, `pm.tcp` and `pm.tls` through
//! [`probe`], which consults the run's [`SendGuard`] first so policy
//! restrictions apply to them as they do to requests.

pub mod authsec;
pub mod dns;
pub mod health;
pub mod jwt;
pub mod tcp;
pub mod tls;

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

pub use dns::{DnsRecord, DnsResult, dns};
pub use health::{HealthExpect, HealthResult, http_health};
pub use tcp::{TcpResult, tcp};
pub use tls::{CertInfo, TlsOptions, TlsResult, tls};

use crate::single::SendGuard;

/// Default probe timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Run one script probe: `arg` is `{op: "dns"|"tcp"|"tls", ...}`; the reply is
/// the result as JSON. `remaining` caps the probe's own timeout.
pub async fn probe(
    arg: Value,
    guard: Option<&Arc<dyn SendGuard>>,
    remaining: Duration,
) -> Result<Value, String> {
    let text = |k: &str| arg.get(k).and_then(Value::as_str);
    let timeout = arg
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_TIMEOUT)
        .min(remaining);
    let port = || -> Result<u16, String> {
        arg.get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .ok_or_else(|| "port must be a number between 0 and 65535".to_owned())
    };
    let host = || {
        text("host")
            .filter(|h| !h.is_empty())
            .ok_or("host is required")
    };
    let check = |method: &str, url: String| -> Result<(), String> {
        match guard {
            Some(g) => g.check(method, &url),
            None => Ok(()),
        }
    };
    let json = |v: Result<Value, serde_json::Error>| v.map_err(|e| e.to_string());
    match text("op").unwrap_or("") {
        "dns" => {
            let name = text("name")
                .filter(|n| !n.is_empty())
                .ok_or("name is required")?;
            check("DNS", format!("dns://{name}/"))?;
            let r = dns(name, text("type").unwrap_or("A"), text("resolver"), timeout).await?;
            json(serde_json::to_value(r))
        }
        "tcp" => {
            let (h, p) = (host()?, port()?);
            check("TCP", format!("tcp://{h}:{p}/"))?;
            json(serde_json::to_value(tcp(h, p, timeout).await))
        }
        "tls" => {
            let (h, p) = (host()?, port()?);
            check("TLS", format!("tls://{h}:{p}/"))?;
            let opts = TlsOptions {
                sni: text("sni").map(str::to_owned),
                timeout: Some(timeout),
                extra_roots: vec![],
            };
            json(serde_json::to_value(tls(h, p, &opts).await?))
        }
        other => Err(format!("unknown probe {other:?}")),
    }
}
