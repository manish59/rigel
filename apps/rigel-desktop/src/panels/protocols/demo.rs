//! Loopback servers for tests and the `RIGEL_PROTOCOL_DEMO` screenshots: a
//! WebSocket echo with a ticker and a Server-Sent Events stream. Never started
//! in normal use.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// Start a WebSocket server on a free loopback port. It greets, echoes every
/// message as `{"echo": <text>, "n": <count>}` and sends a `tick` every
/// `tick_ms` (0 disables the ticker).
pub async fn ws_echo(tick_ms: u64) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(ws) = tokio_tungstenite::accept_async(sock).await else {
                    return;
                };
                let (mut tx, mut rx) = ws.split();
                let _ = tx
                    .send(Message::text(r#"{"type":"welcome","server":"rigel-echo"}"#))
                    .await;
                let mut n = 0u64;
                let mut ticks = 0u64;
                let mut timer = tokio::time::interval(Duration::from_millis(tick_ms.max(1)));
                loop {
                    tokio::select! {
                        m = rx.next() => match m {
                            Some(Ok(Message::Text(t))) => {
                                n += 1;
                                let body = serde_json::json!({"echo": t.as_str(), "n": n});
                                if tx.send(Message::text(body.to_string())).await.is_err() { break; }
                            }
                            Some(Ok(Message::Binary(b))) => {
                                if tx.send(Message::Binary(b)).await.is_err() { break; }
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            Some(Ok(_)) => {}
                        },
                        _ = timer.tick(), if tick_ms > 0 => {
                            ticks += 1;
                            let body = serde_json::json!({"type":"tick","seq":ticks,"price":100.0 + ticks as f64 * 0.25});
                            if tx.send(Message::text(body.to_string())).await.is_err() { break; }
                        }
                    }
                }
            });
        }
    });
    Ok(addr)
}

/// Start an SSE server: every connection receives `count` numbered `update`
/// events, `every_ms` apart.
pub async fn sse_ticker(count: u32, every_ms: u64) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n: hello\n\n";
                if sock.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                for i in 1..=count {
                    let ev = format!("id: {i}\nevent: update\ndata: {{\"n\":{i}}}\n\n");
                    if sock.write_all(ev.as_bytes()).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(every_ms)).await;
                }
            });
        }
    });
    Ok(addr)
}
