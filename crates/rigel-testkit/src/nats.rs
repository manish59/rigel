//! A tiny in-process NATS server: INFO, CONNECT, PING, SUB, PUB, HPUB, MSG
//! (wildcards `*` and `>`); every PUB is delivered to matching subscriptions.

use std::net::SocketAddr;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;

use crate::Serve;

/// A running fake NATS server.
pub struct FakeNats {
    server: Serve,
}

impl FakeNats {
    /// Start on a free port.
    pub fn start() -> Self {
        let (bus, _) = broadcast::channel::<(String, Vec<u8>)>(256);
        let server = crate::spawn_accept(move |sock| {
            let bus = bus.clone();
            async move {
                let _ = serve(sock, bus).await;
            }
        });
        Self { server }
    }
    /// Address `127.0.0.1:port` (what `url` / `servers` expect).
    pub fn addr(&self) -> SocketAddr {
        self.server.addr
    }
}

/// Whether NATS subject `subject` matches `pattern` (`*` one token, `>` the rest).
pub fn subject_matches(pattern: &str, subject: &str) -> bool {
    let mut p = pattern.split('.');
    let mut s = subject.split('.');
    loop {
        match (p.next(), s.next()) {
            (Some(">"), Some(_)) => return true,
            (Some("*"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

async fn serve(
    sock: tokio::net::TcpStream,
    bus: broadcast::Sender<(String, Vec<u8>)>,
) -> std::io::Result<()> {
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    let mut rx = bus.subscribe();
    let mut subs: Vec<(String, String)> = Vec::new();
    wr.write_all(
        b"INFO {\"server_id\":\"demo\",\"server_name\":\"demo\",\"version\":\"2.10.0\",\"proto\":1,\"headers\":true,\"max_payload\":1048576}\r\n",
    )
    .await?;
    let mut line = String::new();
    loop {
        line.clear();
        tokio::select! {
            n = rd.read_line(&mut line) => {
                if n? == 0 { return Ok(()); }
                let parts: Vec<&str> = line.split_whitespace().collect();
                match parts.first().map(|c| c.to_ascii_uppercase()).as_deref() {
                    Some("PING") => wr.write_all(b"PONG\r\n").await?,
                    Some("SUB") if parts.len() >= 3 => {
                        subs.push((parts[1].to_owned(), parts[parts.len() - 1].to_owned()));
                    }
                    Some(cmd @ ("PUB" | "HPUB")) => {
                        let Some(total) = parts.last().and_then(|n| n.parse::<usize>().ok()) else { continue };
                        let mut buf = vec![0u8; total + 2];
                        rd.read_exact(&mut buf).await?;
                        buf.truncate(total);
                        if cmd == "HPUB" {
                            let hdr = parts
                                .get(parts.len().saturating_sub(2))
                                .and_then(|n| n.parse::<usize>().ok())
                                .unwrap_or(0);
                            buf.drain(..hdr.min(buf.len()));
                        }
                        let _ = bus.send((parts[1].to_owned(), buf));
                    }
                    _ => {}
                }
            }
            m = rx.recv() => {
                let Ok((subject, body)) = m else { continue };
                for (pat, sid) in &subs {
                    if subject_matches(pat, &subject) {
                        wr.write_all(format!("MSG {subject} {sid} {}\r\n", body.len()).as_bytes()).await?;
                        wr.write_all(&body).await?;
                        wr.write_all(b"\r\n").await?;
                    }
                }
            }
        }
    }
}
