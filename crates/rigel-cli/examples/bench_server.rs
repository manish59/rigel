//! A minimal, fast HTTP/1.1 keep-alive server for `scripts/bench-load.sh` and
//! `scripts/bench-scale.sh`.
//!
//! Answers every request with a small JSON body (POST bodies are read and
//! discarded). Prints `listening 127.0.0.1:<port>` on stdout. It exists so the
//! benchmarks measure Rigel, not the target.
//!
//! Two extra routes for the scale benchmark:
//! * `GET /kb/<n>/...` answers with a JSON body of about `n` KiB.
//! * `GET /files/<name>` answers with the file `<name>` from the directory in
//!   `BENCH_FILES_DIR` (a plain file name: no `/`, no `..`).

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const REPLY: &[u8] =
    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}";

fn find_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn content_length(head: &[u8]) -> usize {
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// The request target (`/path?query`) of a request head.
fn target(head: &[u8]) -> &str {
    let line = head.split(|b| *b == b'\r').next().unwrap_or_default();
    std::str::from_utf8(line)
        .ok()
        .and_then(|l| l.split(' ').nth(1))
        .unwrap_or("/")
}

fn json_head(len: usize) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {len}\r\n\r\n")
        .into_bytes()
}

/// `{"ok":true,"pad":"xxxx…"}` of about `kb` KiB.
fn sized(kb: usize) -> Vec<u8> {
    let pad = (kb * 1024).saturating_sub(20);
    let body = format!("{{\"ok\":true,\"pad\":\"{}\"}}", "x".repeat(pad));
    let mut out = json_head(body.len());
    out.extend_from_slice(body.as_bytes());
    out
}

async fn reply_for(t: &str) -> Option<Vec<u8>> {
    let path = t.split('?').next().unwrap_or(t);
    if let Some(rest) = path.strip_prefix("/kb/") {
        let kb = rest.split('/').next()?.parse::<usize>().ok()?;
        return Some(sized(kb.min(64 * 1024)));
    }
    if let Some(name) = path.strip_prefix("/files/") {
        if name.is_empty() || name.contains('/') || name.contains("..") {
            return None;
        }
        let dir = std::env::var_os("BENCH_FILES_DIR")?;
        let body = tokio::fs::read(std::path::Path::new(&dir).join(name))
            .await
            .ok()?;
        let mut out = json_head(body.len());
        out.extend_from_slice(&body);
        return Some(out);
    }
    None
}

#[tokio::main]
async fn main() {
    let port = std::env::args().nth(1).unwrap_or_else(|| "0".into());
    let listener = TcpListener::bind(format!("127.0.0.1:{port}"))
        .await
        .expect("bind");
    println!("listening {}", listener.local_addr().expect("addr"));
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            continue;
        };
        let _ = sock.set_nodelay(true);
        tokio::spawn(async move {
            let mut buf = Vec::with_capacity(8192);
            let mut chunk = [0u8; 8192];
            loop {
                while let Some(end) = find_end(&buf) {
                    let need = end + content_length(&buf[..end]);
                    if buf.len() < need {
                        break;
                    }
                    let extra = reply_for(target(&buf[..end])).await;
                    buf.drain(..need);
                    let out = extra.as_deref().unwrap_or(REPLY);
                    if sock.write_all(out).await.is_err() {
                        return;
                    }
                }
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        });
    }
}
