//! Socket.IO v4 over the Engine.IO v4 WebSocket transport (no polling).
//! Namespaces, event emit/listen, acknowledgements. Binary attachments are
//! not supported.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::log::{Direction, EntryKind, MessageLog, Payload};
use crate::ws::{WsStream, open, send_bounded};
use crate::{RealtimeError, Result};

/// A decoded Socket.IO packet.
#[derive(Debug, Clone, PartialEq)]
pub struct SioPacket {
    /// Packet type (0 connect, 1 disconnect, 2 event, 3 ack, 4 connect error,
    /// 5 binary event, 6 binary ack).
    pub ty: u8,
    /// Namespace (`/` for the default one).
    pub ns: String,
    /// Acknowledgement id.
    pub id: Option<u64>,
    /// JSON payload.
    pub data: Option<Value>,
}

/// Encode a Socket.IO packet.
pub fn encode_packet(p: &SioPacket) -> String {
    let mut s = p.ty.to_string();
    if p.ns != "/" {
        s.push_str(&p.ns);
        if p.data.is_some() || p.id.is_some() {
            s.push(',');
        }
    }
    if let Some(id) = p.id {
        s.push_str(&id.to_string());
    }
    if let Some(d) = &p.data {
        s.push_str(&d.to_string());
    }
    s
}

/// Decode a Socket.IO packet.
pub fn decode_packet(s: &str) -> Result<SioPacket> {
    let bad = || RealtimeError::Transport(format!("malformed Socket.IO packet: {s:.80}"));
    let ty = s
        .as_bytes()
        .first()
        .filter(|b| b.is_ascii_digit())
        .ok_or_else(bad)?
        - b'0';
    if ty > 6 {
        return Err(bad());
    }
    let mut rest = &s[1..];
    if ty >= 5 {
        // "<n>-" attachment count
        let dash = rest.find('-').ok_or_else(bad)?;
        rest = &rest[dash + 1..];
    }
    let mut ns = "/".to_owned();
    if rest.starts_with('/') {
        let end = rest.find(',').unwrap_or(rest.len());
        ns = rest[..end].to_owned();
        rest = rest.get(end + 1..).unwrap_or("");
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let id = if digits > 0 {
        Some(rest[..digits].parse::<u64>().map_err(|_| bad())?)
    } else {
        None
    };
    rest = &rest[digits..];
    let data = if rest.is_empty() {
        None
    } else {
        Some(serde_json::from_str(rest).map_err(|_| bad())?)
    };
    Ok(SioPacket { ty, ns, id, data })
}

/// Socket.IO connection options.
#[derive(Clone)]
pub struct SioOptions {
    /// Namespace to join.
    pub namespace: String,
    /// Auth payload sent with CONNECT.
    pub auth: Option<Value>,
    /// Handshake headers.
    pub headers: Vec<(String, String)>,
    /// Skip TLS verification.
    pub insecure: bool,
    /// Engine.IO path.
    pub path: String,
    /// Connect deadline (WebSocket + Socket.IO handshake).
    pub connect_timeout: Duration,
    /// Log capacity.
    pub log_capacity: usize,
}

impl std::fmt::Debug for SioOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SioOptions")
            .field("namespace", &self.namespace)
            .field("auth", &crate::redact::secret(&self.auth))
            .field("headers", &crate::redact::header_names(&self.headers))
            .field("insecure", &self.insecure)
            .field("path", &self.path)
            .field("connect_timeout", &self.connect_timeout)
            .field("log_capacity", &self.log_capacity)
            .finish()
    }
}

impl Default for SioOptions {
    fn default() -> Self {
        Self {
            namespace: "/".into(),
            auth: None,
            headers: vec![],
            insecure: false,
            path: "/socket.io/".into(),
            connect_timeout: Duration::from_secs(10),
            log_capacity: 1000,
        }
    }
}

/// What the client reports to the application.
#[derive(Debug, Clone, PartialEq)]
pub enum SioEvent {
    /// A named event from the server. Reply with [`SocketIo::ack`] when
    /// `ack_id` is set.
    Event {
        /// Event name.
        name: String,
        /// Event arguments.
        args: Vec<Value>,
        /// Acknowledgement id the server wants answered.
        ack_id: Option<u64>,
    },
    /// The connection ended.
    Disconnected(String),
}

/// Queue depth for commands to, and events from, the driver task.
const QUEUE: usize = 4096;

/// Upper bound on the liveness window taken from the server's open packet.
const MAX_LIVENESS_MS: u64 = 5 * 60 * 1000;

enum Cmd {
    Emit {
        name: String,
        args: Vec<Value>,
        ack: Option<oneshot::Sender<Vec<Value>>>,
    },
    Ack(u64, Vec<Value>),
    Disconnect,
}

/// A connected Socket.IO client.
pub struct SocketIo {
    tx: mpsc::Sender<Cmd>,
    events: tokio::sync::Mutex<mpsc::Receiver<SioEvent>>,
    sid: String,
    log: Arc<MessageLog>,
}

fn ws_url(url: &str, path: &str) -> Result<String> {
    let mut u =
        reqwest::Url::parse(url).map_err(|e| RealtimeError::Invalid(format!("bad URL: {e}")))?;
    let scheme = match u.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        s => return Err(RealtimeError::Invalid(format!("unsupported scheme {s}"))),
    };
    u.set_scheme(scheme)
        .map_err(|()| RealtimeError::Invalid("cannot set scheme".into()))?;
    if u.path() == "/" || u.path().is_empty() {
        u.set_path(path);
    }
    u.query_pairs_mut()
        .append_pair("EIO", "4")
        .append_pair("transport", "websocket");
    Ok(u.to_string())
}

async fn next_text(s: &mut WsStream) -> Result<String> {
    loop {
        match s.next().await {
            Some(Ok(Message::Text(t))) => return Ok(t.to_string()),
            Some(Ok(Message::Close(_))) | None => return Err(RealtimeError::Closed),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(RealtimeError::Transport(e.to_string())),
        }
    }
}

impl SocketIo {
    /// Connect, open the Engine.IO session and join the namespace.
    pub async fn connect(url: &str, opts: SioOptions) -> Result<SocketIo> {
        let deadline = opts.connect_timeout;
        let url = ws_url(url, &opts.path)?;
        let (mut stream, _) = open(&url, &opts.headers, &[], opts.insecure, deadline).await?;
        let log = Arc::new(MessageLog::new(opts.log_capacity));
        let ns = if opts.namespace.starts_with('/') {
            opts.namespace.clone()
        } else {
            format!("/{}", opts.namespace)
        };

        let handshake = async {
            let open_pkt = next_text(&mut stream).await?;
            let body = open_pkt.strip_prefix('0').ok_or_else(|| {
                RealtimeError::Transport(format!(
                    "expected Engine.IO open packet, got {open_pkt:.40}"
                ))
            })?;
            let open: Value = serde_json::from_str(body)
                .map_err(|e| RealtimeError::Transport(format!("bad open packet: {e}")))?;
            let ping_interval = open["pingInterval"].as_u64().unwrap_or(25_000);
            let ping_timeout = open["pingTimeout"].as_u64().unwrap_or(20_000);
            let connect = encode_packet(&SioPacket {
                ty: 0,
                ns: ns.clone(),
                id: None,
                data: opts.auth.clone(),
            });
            log.push(
                Direction::Sent,
                EntryKind::Text,
                Payload::Text(format!("4{connect}")),
            );
            stream
                .send(Message::text(format!("4{connect}")))
                .await
                .map_err(|e| RealtimeError::Transport(e.to_string()))?;
            loop {
                let t = next_text(&mut stream).await?;
                log.push(
                    Direction::Received,
                    EntryKind::Text,
                    Payload::text_clipped(&t),
                );
                match t.as_bytes().first() {
                    Some(b'2') => {
                        stream
                            .send(Message::text("3"))
                            .await
                            .map_err(|e| RealtimeError::Transport(e.to_string()))?;
                    }
                    Some(b'4') => {
                        let p = decode_packet(&t[1..])?;
                        if p.ns != ns {
                            continue;
                        }
                        match p.ty {
                            0 => {
                                let sid = p
                                    .data
                                    .as_ref()
                                    .and_then(|d| d["sid"].as_str())
                                    .unwrap_or_default()
                                    .to_owned();
                                let live = ping_interval
                                    .saturating_add(ping_timeout)
                                    .clamp(1, MAX_LIVENESS_MS);
                                return Ok::<_, RealtimeError>((sid, live));
                            }
                            4 => {
                                let msg = p.data.map(|d| d.to_string()).unwrap_or_default();
                                return Err(RealtimeError::Transport(format!(
                                    "Socket.IO connect error: {msg}"
                                )));
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        };
        let (sid, liveness_ms) = timeout(deadline, handshake)
            .await
            .map_err(|_| RealtimeError::Timeout("Socket.IO handshake".into()))??;

        let (tx, rx) = mpsc::channel(QUEUE);
        let (etx, erx) = mpsc::channel(QUEUE);
        tokio::spawn(run(
            stream,
            ns,
            rx,
            etx,
            log.clone(),
            Duration::from_millis(liveness_ms),
        ));
        Ok(SocketIo {
            tx,
            events: tokio::sync::Mutex::new(erx),
            sid,
            log,
        })
    }

    /// Socket id assigned by the server for this namespace.
    pub fn sid(&self) -> &str {
        &self.sid
    }

    /// The raw packet log (Engine.IO frames as sent/received).
    pub fn log(&self) -> Arc<MessageLog> {
        self.log.clone()
    }

    /// Emit an event without waiting for an acknowledgement.
    pub fn emit(&self, name: &str, args: Vec<Value>) -> Result<()> {
        self.queue(Cmd::Emit {
            name: name.to_owned(),
            args,
            ack: None,
        })
    }

    fn queue(&self, c: Cmd) -> Result<()> {
        self.tx.try_send(c).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => {
                RealtimeError::Transport("Socket.IO send queue is full".into())
            }
            mpsc::error::TrySendError::Closed(_) => RealtimeError::Closed,
        })
    }

    /// Emit an event and wait for the server's acknowledgement arguments.
    pub async fn emit_with_ack(
        &self,
        name: &str,
        args: Vec<Value>,
        wait: Duration,
    ) -> Result<Vec<Value>> {
        let (otx, orx) = oneshot::channel();
        self.queue(Cmd::Emit {
            name: name.to_owned(),
            args,
            ack: Some(otx),
        })?;
        match timeout(wait, orx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(RealtimeError::Closed),
            Err(_) => Err(RealtimeError::Timeout(format!("ack for {name}"))),
        }
    }

    /// Answer a server event that carried an `ack_id`.
    pub fn ack(&self, id: u64, args: Vec<Value>) -> Result<()> {
        self.queue(Cmd::Ack(id, args))
    }

    /// Next event from the server, or `None` once disconnected.
    pub async fn next_event(&self) -> Option<SioEvent> {
        self.events.lock().await.recv().await
    }

    /// Disconnect from the namespace and close the socket.
    pub fn disconnect(&self) {
        let _ = self.tx.try_send(Cmd::Disconnect);
    }
}

async fn run(
    stream: WsStream,
    ns: String,
    mut rx: mpsc::Receiver<Cmd>,
    etx: mpsc::Sender<SioEvent>,
    log: Arc<MessageLog>,
    liveness: Duration,
) {
    let (mut sink, mut rd) = stream.split();
    let mut next_id = 0u64;
    let mut pending: HashMap<u64, oneshot::Sender<Vec<Value>>> = HashMap::new();
    let mut deadline = Instant::now() + liveness;
    let reason = loop {
        tokio::select! {
            cmd = rx.recv() => {
                let pkt = match cmd {
                    None | Some(Cmd::Disconnect) => {
                        let t = format!("4{}", encode_packet(&SioPacket { ty: 1, ns: ns.clone(), id: None, data: None }));
                        log.push(Direction::Sent, EntryKind::Text, Payload::Text(t.clone()));
                        let _ = send_bounded(&mut sink, Message::text(t)).await;
                        let _ = send_bounded(&mut sink, Message::Close(None)).await;
                        break "disconnected by client".to_owned();
                    }
                    Some(Cmd::Emit { name, args, ack }) => {
                        // Forget waiters whose `emit_with_ack` already timed out.
                        pending.retain(|_, w| !w.is_closed());
                        let id = ack.map(|a| { let id = next_id; next_id += 1; pending.insert(id, a); id });
                        let mut arr = vec![Value::String(name)];
                        arr.extend(args);
                        SioPacket { ty: 2, ns: ns.clone(), id, data: Some(Value::Array(arr)) }
                    }
                    Some(Cmd::Ack(id, args)) =>                         SioPacket { ty: 3, ns: ns.clone(), id: Some(id), data: Some(Value::Array(args)) },
                };
                let t = format!("4{}", encode_packet(&pkt));
                log.push(Direction::Sent, EntryKind::Text, Payload::Text(t.clone()));
                if send_bounded(&mut sink, Message::text(t)).await.is_err() {
                    break "send failed".to_owned();
                }
            }
            _ = sleep_until(deadline) => break "ping timeout".to_owned(),
            frame = rd.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Close(_))) | None => break "connection closed".to_owned(),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break format!("connection error: {e}"),
                };
                deadline = Instant::now() + liveness;
                log.push(Direction::Received, EntryKind::Text, Payload::text_clipped(&text));
                match text.as_bytes().first() {
                    Some(b'2') => {
                        if send_bounded(&mut sink, Message::text("3")).await.is_err() {
                            break "send failed".to_owned();
                        }
                    }
                    Some(b'1') => break "server closed the transport".to_owned(),
                    Some(b'4') => {
                        let Ok(p) = decode_packet(&text[1..]) else { continue };
                        if p.ns != ns {
                            continue;
                        }
                        match p.ty {
                            1 => break "server disconnected the namespace".to_owned(),
                            2 => {
                                if let Some(Value::Array(mut a)) = p.data {
                                    if a.is_empty() { continue; }
                                    let name = match a.remove(0) {
                                        Value::String(s) => s,
                                        other => other.to_string(),
                                    };
                                    if etx.try_send(SioEvent::Event { name, args: a, ack_id: p.id }).is_err() {
                                        break "event buffer overflow (consumer too slow)".to_owned();
                                    }
                                }
                            }
                            3 => {
                                if let Some(tx) = p.id.and_then(|i| pending.remove(&i)) {
                                    let args = match p.data {
                                        Some(Value::Array(a)) => a,
                                        Some(v) => vec![v],
                                        None => vec![],
                                    };
                                    let _ = tx.send(args);
                                }
                            }
                            4 => break format!("namespace error: {}", p.data.map(|d| d.to_string()).unwrap_or_default()),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    };
    let _ = etx.try_send(SioEvent::Disconnected(reason));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packet_roundtrip() {
        let cases = [
            (
                "0",
                SioPacket {
                    ty: 0,
                    ns: "/".into(),
                    id: None,
                    data: None,
                },
            ),
            (
                "0/chat,{\"token\":\"t\"}",
                SioPacket {
                    ty: 0,
                    ns: "/chat".into(),
                    id: None,
                    data: Some(json!({"token": "t"})),
                },
            ),
            (
                "2[\"hi\",1]",
                SioPacket {
                    ty: 2,
                    ns: "/".into(),
                    id: None,
                    data: Some(json!(["hi", 1])),
                },
            ),
            (
                "2/chat,12[\"hi\"]",
                SioPacket {
                    ty: 2,
                    ns: "/chat".into(),
                    id: Some(12),
                    data: Some(json!(["hi"])),
                },
            ),
            (
                "312[\"ok\"]",
                SioPacket {
                    ty: 3,
                    ns: "/".into(),
                    id: Some(12),
                    data: Some(json!(["ok"])),
                },
            ),
            (
                "1/chat",
                SioPacket {
                    ty: 1,
                    ns: "/chat".into(),
                    id: None,
                    data: None,
                },
            ),
        ];
        for (s, p) in cases {
            assert_eq!(decode_packet(s).unwrap(), p, "decode {s}");
            assert_eq!(encode_packet(&p), s, "encode {s}");
        }
    }

    #[test]
    fn malformed() {
        assert!(decode_packet("").is_err());
        assert!(decode_packet("x").is_err());
        assert!(decode_packet("9").is_err());
        assert!(decode_packet("2[").is_err());
    }

    #[test]
    fn url_building() {
        assert_eq!(
            ws_url("http://h:1", "/socket.io/").unwrap(),
            "ws://h:1/socket.io/?EIO=4&transport=websocket"
        );
        assert!(ws_url("ftp://h", "/x/").is_err());
    }
}
