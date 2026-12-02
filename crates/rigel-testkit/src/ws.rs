//! Realtime fixtures: WebSocket echo, Server-Sent Events, Socket.IO and a
//! `graphql-transport-ws` subscription server. Each records what it received.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::Serve;
use crate::http::read_request;

/// What a WebSocket server saw during the handshake.
#[derive(Clone, Debug, Default)]
pub struct Handshake {
    /// Request path and query.
    pub target: String,
    /// Headers as received.
    pub headers: Vec<(String, String)>,
}

impl Handshake {
    /// First header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A running realtime server with its recorded traffic.
pub struct WsServer {
    server: Serve,
    /// Handshakes in order.
    pub handshakes: Arc<Mutex<Vec<Handshake>>>,
    /// Frames received from clients (`text:...`, `bin:<hex>`).
    pub received: Arc<Mutex<Vec<String>>>,
}

impl WsServer {
    /// `ws://127.0.0.1:port`.
    pub fn ws_url(&self) -> String {
        format!("ws://{}", self.server.addr)
    }
    /// `http://127.0.0.1:port` (Socket.IO and SSE clients start from HTTP).
    pub fn http_url(&self) -> String {
        format!("http://{}", self.server.addr)
    }
    /// Frames received so far.
    pub fn received(&self) -> Vec<String> {
        self.received.lock().unwrap().clone()
    }
    /// Handshakes so far.
    pub fn handshakes(&self) -> Vec<Handshake> {
        self.handshakes.lock().unwrap().clone()
    }
}

type Shared = (Arc<Mutex<Vec<Handshake>>>, Arc<Mutex<Vec<String>>>);

fn capture(hs: &Arc<Mutex<Vec<Handshake>>>, req: &Request) -> Vec<String> {
    let headers = req
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let target = req
        .uri()
        .path_and_query()
        .map(ToString::to_string)
        .unwrap_or_default();
    hs.lock().unwrap().push(Handshake { target, headers });
    req.headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').map(|s| s.trim().to_owned()).collect())
        .unwrap_or_default()
}

fn serve_ws<F, Fut>(f: F) -> WsServer
where
    F: Fn(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>, Shared, Vec<String>) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let hs: Arc<Mutex<Vec<Handshake>>> = Arc::default();
    let rx: Arc<Mutex<Vec<String>>> = Arc::default();
    let (h2, r2) = (hs.clone(), rx.clone());
    let f = Arc::new(f);
    let server = crate::spawn_accept(move |sock| {
        let (hs, rx, f) = (h2.clone(), r2.clone(), f.clone());
        async move {
            let protos = Arc::new(Mutex::new(Vec::<String>::new()));
            let p2 = protos.clone();
            let hs2 = hs.clone();
            let cb = move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
                let offered = capture(&hs2, req);
                if let Some(first) = offered.first()
                    && let Ok(v) = HeaderValue::from_str(first)
                {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", v);
                }
                *p2.lock().unwrap() = offered;
                Ok(resp)
            };
            let Ok(ws) = tokio_tungstenite::accept_hdr_async(sock, cb).await else {
                return;
            };
            let offered = protos.lock().unwrap().clone();
            f(ws, (hs, rx), offered).await;
        }
    });
    WsServer {
        server,
        handshakes: hs,
        received: rx,
    }
}

/// WebSocket echo: sends `{"type":"welcome"}` on connect, echoes text and
/// binary frames unchanged, closes with code 4001 `bye` on the text `!close`,
/// and answers `!json` with a JSON frame. Negotiates the first offered subprotocol.
pub fn ws_echo() -> WsServer {
    serve_ws(|ws, (_, rx), _| async move {
        let (mut tx, mut r) = ws.split();
        let _ = tx.send(Message::text(r#"{"type":"welcome"}"#)).await;
        while let Some(Ok(m)) = r.next().await {
            match m {
                Message::Text(t) => {
                    rx.lock().unwrap().push(format!("text:{t}"));
                    if t.as_str() == "!close" {
                        let _ = tx
                            .send(Message::Close(Some(CloseFrame {
                                code: CloseCode::Library(4001),
                                reason: "bye".into(),
                            })))
                            .await;
                        break;
                    }
                    let out = if t.as_str() == "!json" {
                        Message::text(json!({"kind": "json", "n": 1}).to_string())
                    } else {
                        Message::Text(t)
                    };
                    if tx.send(out).await.is_err() {
                        break;
                    }
                }
                Message::Binary(b) => {
                    rx.lock().unwrap().push(format!("bin:{}", hex::encode(&b)));
                    if tx.send(Message::Binary(b)).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    })
}

/// Socket.IO (Engine.IO v4 over WebSocket): welcomes with a `welcome` event,
/// echoes every event back under the same name, acks events that ask for one,
/// answers pings, and rejects a connect whose auth contains `"deny":true`.
pub fn socketio() -> WsServer {
    serve_ws(|ws, (_, rx), _| async move {
        let (mut tx, mut r) = ws.split();
        let _ = tx
            .send(Message::text(
                r#"0{"sid":"eio1","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":1000000}"#,
            ))
            .await;
        while let Some(Ok(m)) = r.next().await {
            let Message::Text(t) = m else { continue };
            let t = t.as_str().to_owned();
            rx.lock().unwrap().push(t.clone());
            if t == "2" {
                let _ = tx.send(Message::text("3")).await;
            } else if let Some(rest) = t.strip_prefix("40") {
                let (ns, auth) = match rest.split_once(',') {
                    Some((ns, a)) => (ns.to_owned(), a.to_owned()),
                    None if rest.starts_with('/') => (rest.to_owned(), String::new()),
                    None => (String::new(), rest.to_owned()),
                };
                let prefix = if ns.is_empty() {
                    String::new()
                } else {
                    format!("{ns},")
                };
                if auth.contains("\"deny\":true") {
                    let _ = tx
                        .send(Message::text(format!(
                            "44{prefix}{{\"message\":\"denied\"}}"
                        )))
                        .await;
                    continue;
                }
                let _ = tx
                    .send(Message::text(format!("40{prefix}{{\"sid\":\"sio1\"}}")))
                    .await;
                let _ = tx
                    .send(Message::text(format!(
                        "42{prefix}[\"welcome\",{{\"auth\":{}}}]",
                        if auth.is_empty() { "null" } else { &auth }
                    )))
                    .await;
            } else if let Some(rest) = t.strip_prefix("42") {
                // 42[/ns,][id]["event", ...args]
                let (ns, rest) = match rest.split_once(',') {
                    Some((ns, r)) if ns.starts_with('/') => (format!("{ns},"), r),
                    _ => (String::new(), rest),
                };
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                let body = &rest[digits.len()..];
                if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(body) {
                    let _ = tx
                        .send(Message::text(format!("42{ns}{}", Value::Array(a.clone()))))
                        .await;
                    if !digits.is_empty() {
                        let args = Value::Array(a.into_iter().skip(1).collect());
                        let _ = tx
                            .send(Message::text(format!("43{ns}{digits}{args}")))
                            .await;
                    }
                }
            } else if t.starts_with("41") {
                break;
            }
        }
    })
}

/// `graphql-transport-ws` server. `subscribe` answers with `count` (variable,
/// default 3) `next` messages `{"data":{"tick":i}}`, then `complete`. A query
/// containing `fail` gets an `error` message instead.
pub fn graphql_ws() -> WsServer {
    serve_ws(|ws, (_, rx), protos| async move {
        let (mut tx, mut r) = ws.split();
        if !protos.iter().any(|p| p == "graphql-transport-ws") {
            let _ = tx.send(Message::Close(None)).await;
            return;
        }
        while let Some(Ok(m)) = r.next().await {
            let Message::Text(t) = m else { continue };
            rx.lock().unwrap().push(t.as_str().to_owned());
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                continue;
            };
            match v["type"].as_str() {
                Some("connection_init") => {
                    let _ = tx.send(Message::text(r#"{"type":"connection_ack"}"#)).await;
                }
                Some("ping") => {
                    let _ = tx.send(Message::text(r#"{"type":"pong"}"#)).await;
                }
                Some("subscribe") => {
                    let id = v["id"].clone();
                    let q = v["payload"]["query"].as_str().unwrap_or("");
                    if q.contains("fail") {
                        let _ = tx
                            .send(Message::text(
                                json!({"type":"error","id":id,"payload":[{"message":"boom"}]})
                                    .to_string(),
                            ))
                            .await;
                        continue;
                    }
                    let n = v["payload"]["variables"]["count"].as_u64().unwrap_or(3);
                    for i in 1..=n {
                        let msg = json!({"type":"next","id":id,"payload":{"data":{"tick":i}}});
                        if tx.send(Message::text(msg.to_string())).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    let _ = tx
                        .send(Message::text(
                            json!({"type":"complete","id":id}).to_string(),
                        ))
                        .await;
                }
                _ => {}
            }
        }
    })
}

/// Server-Sent Events. `GET /?count=N&every_ms=M&drop=K&status=S&ct=T`:
/// sends events `1..=N` (`id`, `event: update`, JSON `data`), one comment line
/// and a `retry:` hint. With `drop=K` the first connection (no `Last-Event-ID`)
/// is cut after K events; a reconnect resumes after the given id.
/// Event 2 has multi-line data. Handshakes record the headers (including `Last-Event-ID`).
pub fn sse() -> WsServer {
    let hs: Arc<Mutex<Vec<Handshake>>> = Arc::default();
    let h2 = hs.clone();
    let server = crate::spawn_accept(move |mut sock| {
        let hs = h2.clone();
        async move {
            let mut buf = Vec::new();
            let Some(req) = read_request(&mut sock, &mut buf).await else {
                return;
            };
            hs.lock().unwrap().push(Handshake {
                target: req.target.clone(),
                headers: req.headers.clone(),
            });
            let num = |k: &str, d: u64| req.q(k).and_then(|v| v.parse().ok()).unwrap_or(d);
            let status = num("status", 200);
            let ct = req.q("ct").unwrap_or_else(|| "text/event-stream".into());
            let head = format!(
                "HTTP/1.1 {status} Status\r\nContent-Type: {ct}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            );
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            if status != 200 {
                return;
            }
            let last: u64 = req
                .header("last-event-id")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let (count, every, drop) = (num("count", 3), num("every_ms", 20), num("drop", 0));
            let _ = sock.write_all(b": hello\nretry: 50\n\n").await;
            let mut sent = 0;
            for i in (last + 1)..=count {
                if drop > 0 && last == 0 && sent >= drop {
                    return;
                }
                let data = if i == 2 {
                    format!("data: line one\ndata: {{\"n\":{i}}}\n")
                } else {
                    format!("data: {{\"n\":{i}}}\n")
                };
                let ev = format!("id: {i}\nevent: update\n{data}\n");
                if sock.write_all(ev.as_bytes()).await.is_err() {
                    return;
                }
                sent += 1;
                tokio::time::sleep(Duration::from_millis(every)).await;
            }
        }
    });
    WsServer {
        server,
        handshakes: hs,
        received: Arc::default(),
    }
}
