//! WebSocket client: headers, subprotocols, TLS toggle, bounded log,
//! ping/pong, close codes and optional auto-reconnect.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Message, handshake::client::Response};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};

use crate::log::{Direction, EntryKind, LogEntry, MessageLog, Payload};
use crate::{RealtimeError, Result, tls};

/// Largest WebSocket message or frame accepted from a peer.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// How long a single outgoing frame may take to be written before the
/// connection is considered stalled.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Write one message, failing if the peer stops reading for too long.
pub(crate) async fn send_bounded<S>(sink: &mut S, m: Message) -> std::result::Result<(), String>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    match timeout(SEND_TIMEOUT, sink.send(m)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("send timed out (peer stopped reading)".to_owned()),
    }
}

/// A connected WebSocket stream.
pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Auto-reconnect policy.
#[derive(Debug, Clone)]
pub struct Reconnect {
    /// Give up after this many consecutive failed attempts.
    pub max_attempts: u32,
    /// Base delay; doubles per attempt up to 30 s.
    pub delay: Duration,
}

impl Default for Reconnect {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            delay: Duration::from_millis(500),
        }
    }
}

/// Connection options.
#[derive(Clone)]
pub struct WsOptions {
    /// Extra handshake headers.
    pub headers: Vec<(String, String)>,
    /// Requested subprotocols, in preference order.
    pub subprotocols: Vec<String>,
    /// Skip TLS certificate verification.
    pub insecure: bool,
    /// Extra trusted CA certificates (PEM bundles) for `wss://`, on top of the OS store.
    pub ca_pem: Vec<Vec<u8>>,
    /// Reconnect after abnormal disconnects.
    pub reconnect: Option<Reconnect>,
    /// Message log capacity.
    pub log_capacity: usize,
    /// Handshake deadline.
    pub connect_timeout: Duration,
}

impl std::fmt::Debug for WsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsOptions")
            .field("headers", &crate::redact::header_names(&self.headers))
            .field("subprotocols", &self.subprotocols)
            .field("insecure", &self.insecure)
            .field("ca_bundles", &self.ca_pem.len())
            .field("reconnect", &self.reconnect)
            .field("log_capacity", &self.log_capacity)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl Default for WsOptions {
    fn default() -> Self {
        Self {
            headers: vec![],
            subprotocols: vec![],
            insecure: false,
            ca_pem: vec![],
            reconnect: None,
            log_capacity: 1000,
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// How to interpret user-supplied message input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadFormat {
    /// Send as a text frame.
    Text,
    /// Validate as JSON, then send as a text frame.
    Json,
    /// Decode base64, send as a binary frame.
    Base64,
    /// Decode hex, send as a binary frame.
    Hex,
}

/// Turn user input into a WebSocket message.
pub fn encode_payload(fmt: PayloadFormat, input: &str) -> Result<Message> {
    match fmt {
        PayloadFormat::Text => Ok(Message::text(input)),
        PayloadFormat::Json => {
            serde_json::from_str::<serde::de::IgnoredAny>(input)
                .map_err(|e| RealtimeError::Invalid(format!("not valid JSON: {e}")))?;
            Ok(Message::text(input))
        }
        PayloadFormat::Base64 => {
            let compact: String = input.split_whitespace().collect();
            base64::engine::general_purpose::STANDARD
                .decode(compact)
                .map(|b| Message::Binary(Bytes::from(b)))
                .map_err(|e| RealtimeError::Invalid(format!("bad base64: {e}")))
        }
        PayloadFormat::Hex => {
            let compact: String = input.split_whitespace().collect();
            let compact = compact.strip_prefix("0x").unwrap_or(&compact);
            hex::decode(compact)
                .map(|b| Message::Binary(Bytes::from(b)))
                .map_err(|e| RealtimeError::Invalid(format!("bad hex: {e}")))
        }
    }
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseInfo {
    /// Close code (1006 when the connection dropped without a close frame).
    pub code: u16,
    /// Close reason text.
    pub reason: String,
}

/// Open a WebSocket (TLS via rustls for `wss://`). Returns the stream and the
/// subprotocol the server selected.
pub async fn open(
    url: &str,
    headers: &[(String, String)],
    subprotocols: &[String],
    insecure: bool,
    connect_timeout: Duration,
) -> Result<(WsStream, Option<String>)> {
    open_with_ca(url, headers, subprotocols, insecure, &[], connect_timeout).await
}

/// Like [`open`], additionally trusting the given PEM CA bundles for `wss://`.
pub async fn open_with_ca(
    url: &str,
    headers: &[(String, String)],
    subprotocols: &[String],
    insecure: bool,
    ca_pem: &[Vec<u8>],
    connect_timeout: Duration,
) -> Result<(WsStream, Option<String>)> {
    let mut req = url
        .into_client_request()
        .map_err(|e| RealtimeError::Invalid(format!("bad WebSocket URL: {e}")))?;
    let h = req.headers_mut();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|e| RealtimeError::Invalid(format!("bad header name {k:?}: {e}")))?;
        let value = HeaderValue::from_str(v)
            .map_err(|e| RealtimeError::Invalid(format!("bad header value for {k}: {e}")))?;
        h.append(name, value);
    }
    if !subprotocols.is_empty() {
        let v = HeaderValue::from_str(&subprotocols.join(", "))
            .map_err(|e| RealtimeError::Invalid(format!("bad subprotocol: {e}")))?;
        h.insert("sec-websocket-protocol", v);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let connector = if url.starts_with("wss:") {
        Some(Connector::Rustls(tls::client_config_with_ca(
            insecure, ca_pem,
        )?))
    } else {
        None
    };
    let (stream, resp): (WsStream, Response) = timeout(
        connect_timeout,
        connect_async_tls_with_config(req, Some(config), false, connector),
    )
    .await
    .map_err(|_| RealtimeError::Timeout(format!("connecting to {url}")))?
    .map_err(|e| RealtimeError::Transport(format!("WebSocket connect failed: {e}")))?;
    let sub = resp
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok((stream, sub))
}

enum Cmd {
    Send(Message),
    Close(u16, String),
}

struct Shared {
    log: Arc<MessageLog>,
    events: broadcast::Sender<LogEntry>,
}

impl Shared {
    fn rec(&self, dir: Direction, kind: EntryKind, payload: Payload) {
        let e = self.log.push(dir, kind, payload);
        let _ = self.events.send(e);
    }
    fn info(&self, text: impl Into<String>) {
        self.rec(Direction::Info, EntryKind::Info, Payload::Text(text.into()));
    }
    fn sent(&self, m: &Message) {
        match m {
            Message::Text(t) => self.rec(
                Direction::Sent,
                EntryKind::Text,
                Payload::text_clipped(t.as_str()),
            ),
            Message::Binary(b) => self.rec(
                Direction::Sent,
                EntryKind::Binary,
                Payload::Binary(b.clone()),
            ),
            Message::Ping(b) => {
                self.rec(Direction::Sent, EntryKind::Ping, Payload::Binary(b.clone()))
            }
            Message::Pong(b) => {
                self.rec(Direction::Sent, EntryKind::Pong, Payload::Binary(b.clone()))
            }
            Message::Close(c) => self.rec(
                Direction::Sent,
                EntryKind::Close,
                Payload::Text(close_text(c.as_ref())),
            ),
            Message::Frame(_) => {}
        }
    }
}

fn close_text(c: Option<&CloseFrame>) -> String {
    match c {
        Some(f) => format!("{} {}", u16::from(f.code), f.reason)
            .trim_end()
            .to_owned(),
        None => "1005".to_owned(),
    }
}

/// A live WebSocket connection driven by a background task.
pub struct WsClient {
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Shared>,
    subprotocol: Option<String>,
    task: JoinHandle<CloseInfo>,
}

impl WsClient {
    /// Connect and start the background task.
    pub async fn connect(url: &str, opts: WsOptions) -> Result<WsClient> {
        let (stream, subprotocol) = open_with_ca(
            url,
            &opts.headers,
            &opts.subprotocols,
            opts.insecure,
            &opts.ca_pem,
            opts.connect_timeout,
        )
        .await?;
        let (events, _) = broadcast::channel(128);
        let shared = Arc::new(Shared {
            log: Arc::new(MessageLog::new(opts.log_capacity)),
            events,
        });
        shared.info(format!("connected to {url}"));
        let (tx, rx) = mpsc::channel(256);
        let task = tokio::spawn(run(stream, url.to_owned(), opts, rx, shared.clone()));
        Ok(WsClient {
            tx,
            shared,
            subprotocol,
            task,
        })
    }

    /// The bounded message log.
    pub fn log(&self) -> Arc<MessageLog> {
        self.shared.log.clone()
    }

    /// Subscribe to new log entries as they arrive.
    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.shared.events.subscribe()
    }

    /// Subprotocol selected by the server on the first connection.
    pub fn subprotocol(&self) -> Option<&str> {
        self.subprotocol.as_deref()
    }

    async fn cmd(&self, c: Cmd) -> Result<()> {
        self.tx.send(c).await.map_err(|_| RealtimeError::Closed)
    }

    /// Send a text frame.
    pub async fn send_text(&self, text: impl Into<String>) -> Result<()> {
        self.cmd(Cmd::Send(Message::text(text.into()))).await
    }

    /// Validate `json` and send it as a text frame.
    pub async fn send_json(&self, json: &str) -> Result<()> {
        self.cmd(Cmd::Send(encode_payload(PayloadFormat::Json, json)?))
            .await
    }

    /// Send a binary frame.
    pub async fn send_binary(&self, data: impl Into<Bytes>) -> Result<()> {
        self.cmd(Cmd::Send(Message::Binary(data.into()))).await
    }

    /// Send user input interpreted per `fmt`.
    pub async fn send_input(&self, fmt: PayloadFormat, input: &str) -> Result<()> {
        self.cmd(Cmd::Send(encode_payload(fmt, input)?)).await
    }

    /// Send a ping (payload at most 125 bytes).
    pub async fn ping(&self, payload: impl Into<Bytes>) -> Result<()> {
        let payload = payload.into();
        if payload.len() > 125 {
            return Err(RealtimeError::Invalid("ping payload over 125 bytes".into()));
        }
        self.cmd(Cmd::Send(Message::Ping(payload))).await
    }

    /// Start a close handshake.
    pub async fn close(&self, code: u16, reason: impl Into<String>) -> Result<()> {
        self.cmd(Cmd::Close(code, reason.into())).await
    }

    /// Wait for the connection (including any reconnects) to finish.
    pub async fn join(self) -> CloseInfo {
        let info = self.task.await.unwrap_or(CloseInfo {
            code: 1006,
            reason: "client task failed".into(),
        });
        drop(self.tx);
        info
    }

    /// True once the background task has finished.
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

enum Outcome {
    /// We or the server finished a clean close.
    Done(CloseInfo),
    /// Connection ended abnormally or with a retryable code.
    Retry(CloseInfo),
    /// All client handles dropped.
    Gone,
}

fn retryable(code: u16) -> bool {
    matches!(code, 1001 | 1006 | 1011..=1014)
}

async fn run(
    stream: WsStream,
    url: String,
    opts: WsOptions,
    mut rx: mpsc::Receiver<Cmd>,
    sh: Arc<Shared>,
) -> CloseInfo {
    let mut stream = Some(stream);
    let mut attempts = 0u32;
    loop {
        let s = match stream.take() {
            Some(s) => s,
            None => {
                let Some(policy) = &opts.reconnect else {
                    return CloseInfo {
                        code: 1006,
                        reason: "dropped".into(),
                    };
                };
                attempts += 1;
                if attempts > policy.max_attempts {
                    sh.info("reconnect: giving up");
                    return CloseInfo {
                        code: 1006,
                        reason: "reconnect attempts exhausted".into(),
                    };
                }
                let wait = policy
                    .delay
                    .saturating_mul(1u32 << (attempts - 1).min(10))
                    .min(Duration::from_secs(30));
                sh.info(format!(
                    "reconnecting in {} ms (attempt {attempts})",
                    wait.as_millis()
                ));
                sleep(wait).await;
                match open_with_ca(
                    &url,
                    &opts.headers,
                    &opts.subprotocols,
                    opts.insecure,
                    &opts.ca_pem,
                    opts.connect_timeout,
                )
                .await
                {
                    Ok((s, _)) => {
                        attempts = 0;
                        sh.info(format!("reconnected to {url}"));
                        s
                    }
                    Err(e) => {
                        sh.info(format!("reconnect failed: {e}"));
                        continue;
                    }
                }
            }
        };
        match drive(s, &mut rx, &sh).await {
            Outcome::Done(info) => return info,
            Outcome::Gone => {
                return CloseInfo {
                    code: 1000,
                    reason: "client dropped".into(),
                };
            }
            Outcome::Retry(info) => {
                if opts.reconnect.is_none() {
                    return info;
                }
            }
        }
    }
}

async fn drive(stream: WsStream, rx: &mut mpsc::Receiver<Cmd>, sh: &Shared) -> Outcome {
    let (mut sink, mut rd) = stream.split();
    let mut close_deadline: Option<Instant> = None;
    let mut user_closed: Option<CloseInfo> = None;
    loop {
        tokio::select! {
            cmd = rx.recv(), if close_deadline.is_none() => match cmd {
                None => {
                    let _ = send_bounded(&mut sink, Message::Close(None)).await;
                    return Outcome::Gone;
                }
                Some(Cmd::Send(m)) => {
                    sh.sent(&m);
                    if let Err(e) = send_bounded(&mut sink, m).await {
                        sh.info(format!("send failed: {e}"));
                        return Outcome::Retry(CloseInfo { code: 1006, reason: e });
                    }
                }
                Some(Cmd::Close(code, reason)) => {
                    let m = Message::Close(Some(CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.clone().into(),
                    }));
                    sh.sent(&m);
                    let _ = send_bounded(&mut sink, m).await;
                    user_closed = Some(CloseInfo { code, reason });
                    close_deadline = Some(Instant::now() + Duration::from_secs(2));
                }
            },
            _ = async { sleep_until(close_deadline.unwrap_or_else(Instant::now)).await }, if close_deadline.is_some() => {
                return Outcome::Done(user_closed.unwrap_or(CloseInfo { code: 1006, reason: "close timeout".into() }));
            }
            frame = rd.next() => match frame {
                Some(Ok(Message::Text(t))) => sh.rec(Direction::Received, EntryKind::Text, Payload::text_clipped(t.as_str())),
                Some(Ok(Message::Binary(b))) => sh.rec(Direction::Received, EntryKind::Binary, Payload::Binary(b)),
                Some(Ok(Message::Ping(b))) => sh.rec(Direction::Received, EntryKind::Ping, Payload::Binary(b)),
                Some(Ok(Message::Pong(b))) => sh.rec(Direction::Received, EntryKind::Pong, Payload::Binary(b)),
                Some(Ok(Message::Close(c))) => {
                    sh.rec(Direction::Received, EntryKind::Close, Payload::Text(close_text(c.as_ref())));
                    let info = c.map_or(CloseInfo { code: 1005, reason: String::new() }, |f| CloseInfo {
                        code: u16::from(f.code),
                        reason: f.reason.to_string(),
                    });
                    if let Some(u) = user_closed {
                        return Outcome::Done(u);
                    }
                    return if retryable(info.code) { Outcome::Retry(info) } else { Outcome::Done(info) };
                }
                Some(Ok(Message::Frame(_))) => {}
                Some(Err(e)) => {
                    sh.info(format!("connection error: {e}"));
                    return match user_closed {
                        Some(u) => Outcome::Done(u),
                        None => Outcome::Retry(CloseInfo { code: 1006, reason: e.to_string() }),
                    };
                }
                None => {
                    sh.info("connection dropped");
                    return match user_closed {
                        Some(u) => Outcome::Done(u),
                        None => Outcome::Retry(CloseInfo { code: 1006, reason: "dropped".into() }),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_encoding() {
        assert_eq!(
            encode_payload(PayloadFormat::Text, "hi").unwrap(),
            Message::text("hi")
        );
        assert!(encode_payload(PayloadFormat::Json, "{oops").is_err());
        assert_eq!(
            encode_payload(PayloadFormat::Hex, "0x de ad").unwrap(),
            Message::Binary(Bytes::from_static(&[0xde, 0xad]))
        );
        assert_eq!(
            encode_payload(PayloadFormat::Base64, "aGk=").unwrap(),
            Message::Binary(Bytes::from_static(b"hi"))
        );
        assert!(encode_payload(PayloadFormat::Hex, "zz").is_err());
        assert!(encode_payload(PayloadFormat::Base64, "!!").is_err());
    }
}
