//! TCP reachability probe.

use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::net::TcpStream;

/// Result of a TCP connect attempt.
#[derive(Debug, Clone, Serialize)]
pub struct TcpResult {
    /// Host probed.
    pub host: String,
    /// Port probed.
    pub port: u16,
    /// `open`, `closed` (refused or unreachable) or `timeout`.
    pub status: String,
    /// True when the connection was established.
    pub open: bool,
    /// Address connected to, when open.
    pub address: Option<String>,
    /// Time to connect (or to fail), in milliseconds.
    pub connect_ms: f64,
    /// OS error text for `closed`.
    pub error: Option<String>,
}

/// Try to connect to `host:port` within `timeout`.
pub async fn tcp(host: &str, port: u16, timeout: Duration) -> TcpResult {
    let started = Instant::now();
    let res = tokio::time::timeout(timeout, TcpStream::connect((host, port))).await;
    let connect_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut out = TcpResult {
        host: host.to_owned(),
        port,
        status: "open".into(),
        open: false,
        address: None,
        connect_ms,
        error: None,
    };
    match res {
        Ok(Ok(s)) => {
            out.open = true;
            out.address = s.peer_addr().ok().map(|a| a.to_string());
        }
        Ok(Err(e)) => {
            out.status = "closed".into();
            out.error = Some(e.to_string());
        }
        Err(_) => out.status = "timeout".into(),
    }
    out
}
