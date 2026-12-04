//! Syslog over TCP+TLS: RFC 5424 messages with RFC 5425 octet-counting framing.
//!
//! The connection is blocking `rustls` run on the blocking pool (one short-lived connection
//! per batch), so no extra async TLS crate is needed.

use std::io::Write;
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::Value;

use super::SinkSpec;

/// Strip everything that is not allowed in an RFC 5424 header token.
fn token(s: &str, max: usize) -> String {
    let t: String = s
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(max)
        .collect();
    if t.is_empty() { "-".into() } else { t }
}

fn sd_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if matches!(c, '"' | '\\' | ']') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// One RFC 5424 message (without framing) for an event payload.
pub fn format_message(config: &Value, event: &Value) -> String {
    let facility = config["facility"].as_u64().unwrap_or(13).min(23);
    let sev = match event["outcome"].as_str() {
        Some("failure") => 3,
        Some("denied") => 4,
        _ => 6,
    };
    let ts = chrono::DateTime::from_timestamp_micros(event["ts_micros"].as_i64().unwrap_or(0))
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let sd = |k: &str| format!("{k}=\"{}\"", sd_escape(event[k].as_str().unwrap_or("")));
    format!(
        "<{}>1 {ts} {} rigel-server - {} [rigel@32473 {} {} {} {} {} seq=\"{}\"] {event}",
        facility * 8 + sev,
        token(config["hostname"].as_str().unwrap_or("-"), 255),
        token(event["event"].as_str().unwrap_or("audit"), 32),
        sd("event_id"),
        sd("org_id"),
        sd("category"),
        sd("outcome"),
        sd("actor"),
        event["seq"],
    )
}

/// Octet-counting frame: `<len> <message>`.
pub fn frame(msg: &str) -> Vec<u8> {
    let mut f = format!("{} ", msg.len()).into_bytes();
    f.extend_from_slice(msg.as_bytes());
    f
}

fn tls_config(config: &Value) -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = config["ca_pem"].as_str() {
        for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            let c = c.map_err(|_| "ca_pem is not valid PEM".to_string())?;
            roots
                .add(c)
                .map_err(|_| "ca_pem has a bad certificate".to_string())?;
        }
    } else {
        for c in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(c);
        }
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "tls setup failed".to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn send_blocking(config: &Value, payload: Vec<u8>) -> Result<(), String> {
    let host = config["host"].as_str().unwrap_or("").to_string();
    let port = config["port"].as_u64().unwrap_or(6514) as u16;
    let tls = tls_config(config)?;
    let name = ServerName::try_from(host.clone()).map_err(|_| "bad host name".to_string())?;
    let addrs: Vec<_> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| "host did not resolve".to_string())?
        .collect();
    let tcp = addrs
        .iter()
        .find_map(|a| std::net::TcpStream::connect_timeout(a, Duration::from_secs(10)).ok())
        .ok_or("connection failed")?;
    tcp.set_read_timeout(Some(Duration::from_secs(10))).ok();
    tcp.set_write_timeout(Some(Duration::from_secs(10))).ok();
    let conn = ClientConnection::new(tls, name).map_err(|_| "tls setup failed".to_string())?;
    let mut s = StreamOwned::new(conn, tcp);
    s.write_all(&payload)
        .and_then(|()| s.flush())
        .map_err(|e| format!("tls write failed: {:?}", e.kind()))?;
    s.conn.send_close_notify();
    let _ = s.flush();
    // Close gracefully: stop writing, then read until the receiver hangs up (or a short
    // timeout). Dropping a socket with unread bytes (TLS 1.3 session tickets) makes Windows
    // send a reset, and the receiver then discards the frames it has not read yet.
    let _ = s.sock.shutdown(std::net::Shutdown::Write);
    s.sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let mut sink = [0u8; 4096];
    while let Ok(n) = std::io::Read::read(&mut s.sock, &mut sink) {
        if n == 0 {
            break;
        }
    }
    Ok(())
}

/// Send a batch as consecutive octet-counted frames on one TLS connection.
pub async fn send(spec: &SinkSpec, events: &[Value]) -> Result<(), String> {
    let mut payload = Vec::new();
    for e in events {
        payload.extend(frame(&format_message(&spec.config, e)));
    }
    let config = spec.config.clone();
    tokio::task::spawn_blocking(move || send_blocking(&config, payload))
        .await
        .map_err(|_| "delivery task failed".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rfc5424_shape_and_framing() {
        let ev = json!({
            "event_id": "e-1", "org_id": "o", "seq": 7, "ts_micros": 1_700_000_000_123_456i64,
            "event": "team.create", "category": "membership", "outcome": "denied",
            "actor": "a\"b]@x.example"
        });
        let m = format_message(&json!({"facility": 13, "hostname": "h1"}), &ev);
        // facility 13 * 8 + warning (4) = 108
        assert!(
            m.starts_with(
                "<108>1 2023-11-14T22:13:20.123456Z h1 rigel-server - team.create [rigel@32473 "
            ),
            "{m}"
        );
        assert!(m.contains(r#"actor="a\"b\]@x.example""#), "{m}");
        assert!(m.contains(r#"seq="7"]"#));
        let f = frame(&m);
        let (len, rest) = std::str::from_utf8(&f).unwrap().split_once(' ').unwrap();
        assert_eq!(len.parse::<usize>().unwrap(), rest.len());
    }
}
