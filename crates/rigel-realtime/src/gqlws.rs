//! GraphQL subscriptions over the `graphql-transport-ws` protocol.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use crate::log::{Direction, EntryKind, MessageLog, Payload};
use crate::ws::{WsStream, open, send_bounded};
use crate::{RealtimeError, Result};

/// The WebSocket subprotocol name.
pub const SUBPROTOCOL: &str = "graphql-transport-ws";

/// Connection options.
#[derive(Clone)]
pub struct GqlWsOptions {
    /// Handshake headers.
    pub headers: Vec<(String, String)>,
    /// Payload for `connection_init` (e.g. auth tokens).
    pub init_payload: Option<Value>,
    /// Skip TLS verification.
    pub insecure: bool,
    /// Deadline for connect plus `connection_ack`.
    pub connect_timeout: Duration,
    /// Log capacity.
    pub log_capacity: usize,
}

impl std::fmt::Debug for GqlWsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GqlWsOptions")
            .field("headers", &crate::redact::header_names(&self.headers))
            .field("init_payload", &crate::redact::secret(&self.init_payload))
            .field("insecure", &self.insecure)
            .field("connect_timeout", &self.connect_timeout)
            .field("log_capacity", &self.log_capacity)
            .finish()
    }
}

impl Default for GqlWsOptions {
    fn default() -> Self {
        Self {
            headers: vec![],
            init_payload: None,
            insecure: false,
            connect_timeout: Duration::from_secs(10),
            log_capacity: 1000,
        }
    }
}

/// One item delivered to a subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum GqlEvent {
    /// A `next` payload (`{data, errors?}`).
    Next(Value),
    /// An `error` message (array of GraphQL errors).
    Error(Value),
    /// The server completed the operation.
    Complete,
}

/// Queue depth for commands and per-subscription events.
const QUEUE: usize = 4096;

enum Cmd {
    Subscribe(String, Value, mpsc::Sender<GqlEvent>),
    Complete(String),
}

/// A connected, acknowledged graphql-transport-ws session.
pub struct GqlWsClient {
    tx: mpsc::Sender<Cmd>,
    next_id: AtomicU64,
    log: Arc<MessageLog>,
}

/// A running subscription.
pub struct Subscription {
    id: String,
    rx: mpsc::Receiver<GqlEvent>,
    tx: mpsc::Sender<Cmd>,
}

impl Subscription {
    /// Operation id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Next event; `None` once the operation or connection ended.
    pub async fn recv(&mut self) -> Option<GqlEvent> {
        self.rx.recv().await
    }

    /// Stop the operation (sends `complete`).
    pub fn cancel(&self) {
        let _ = self.tx.try_send(Cmd::Complete(self.id.clone()));
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn parse(text: &str) -> Option<(String, Value)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let ty = v.get("type")?.as_str()?.to_owned();
    Some((ty, v))
}

impl GqlWsClient {
    /// Connect, send `connection_init` and wait for `connection_ack`.
    pub async fn connect(url: &str, opts: GqlWsOptions) -> Result<GqlWsClient> {
        let (mut stream, sub) = open(
            url,
            &opts.headers,
            &[SUBPROTOCOL.to_owned()],
            opts.insecure,
            opts.connect_timeout,
        )
        .await?;
        if sub.as_deref() != Some(SUBPROTOCOL) {
            return Err(RealtimeError::Transport(format!(
                "server did not select the {SUBPROTOCOL} subprotocol"
            )));
        }
        let log = Arc::new(MessageLog::new(opts.log_capacity));
        let mut init = json!({"type": "connection_init"});
        if let Some(p) = &opts.init_payload {
            init["payload"] = p.clone();
        }
        send_json(&mut stream, &log, &init).await?;
        let wait_ack = async {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(t))) => {
                        log.push(
                            Direction::Received,
                            EntryKind::Text,
                            Payload::text_clipped(t.as_str()),
                        );
                        match parse(&t) {
                            Some((ty, _)) if ty == "connection_ack" => return Ok(()),
                            Some((ty, _)) if ty == "ping" => {
                                send_json(&mut stream, &log, &json!({"type": "pong"})).await?;
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Close(c))) => {
                        let code = c.map(|f| u16::from(f.code)).unwrap_or(1005);
                        return Err(RealtimeError::Transport(format!(
                            "server closed during init (code {code})"
                        )));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(RealtimeError::Transport(e.to_string())),
                    None => return Err(RealtimeError::Closed),
                }
            }
        };
        timeout(opts.connect_timeout, wait_ack)
            .await
            .map_err(|_| RealtimeError::Timeout("connection_ack".into()))??;
        let (tx, rx) = mpsc::channel(QUEUE);
        tokio::spawn(run(stream, rx, log.clone()));
        Ok(GqlWsClient {
            tx,
            next_id: AtomicU64::new(1),
            log,
        })
    }

    /// The raw protocol message log.
    pub fn log(&self) -> Arc<MessageLog> {
        self.log.clone()
    }

    /// Start a subscription (or any operation).
    pub fn subscribe(
        &self,
        query: &str,
        variables: Option<Value>,
        operation_name: Option<&str>,
    ) -> Result<Subscription> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let mut payload = json!({"query": query});
        if let Some(v) = variables {
            payload["variables"] = v;
        }
        if let Some(n) = operation_name {
            payload["operationName"] = json!(n);
        }
        let (etx, erx) = mpsc::channel(QUEUE);
        self.tx
            .try_send(Cmd::Subscribe(id.clone(), payload, etx))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => {
                    RealtimeError::Transport("subscription queue is full".into())
                }
                mpsc::error::TrySendError::Closed(_) => RealtimeError::Closed,
            })?;
        Ok(Subscription {
            id,
            rx: erx,
            tx: self.tx.clone(),
        })
    }
}

async fn send_json(s: &mut WsStream, log: &MessageLog, v: &Value) -> Result<()> {
    let t = v.to_string();
    log.push(Direction::Sent, EntryKind::Text, Payload::Text(t.clone()));
    s.send(Message::text(t))
        .await
        .map_err(|e| RealtimeError::Transport(e.to_string()))
}

async fn run(stream: WsStream, mut rx: mpsc::Receiver<Cmd>, log: Arc<MessageLog>) {
    let (mut sink, mut rd) = stream.split();
    let mut subs: HashMap<String, mpsc::Sender<GqlEvent>> = HashMap::new();
    macro_rules! send {
        ($v:expr) => {{
            let t = $v.to_string();
            log.push(Direction::Sent, EntryKind::Text, Payload::Text(t.clone()));
            send_bounded(&mut sink, Message::text(t)).await.is_ok()
        }};
    }
    loop {
        tokio::select! {
            cmd = rx.recv() => match cmd {
                None => { let _ = send_bounded(&mut sink, Message::Close(None)).await; return; }
                Some(Cmd::Subscribe(id, payload, etx)) => {
                    subs.insert(id.clone(), etx);
                    if !send!(json!({"id": id, "type": "subscribe", "payload": payload})) { return; }
                }
                Some(Cmd::Complete(id)) => {
                    if subs.remove(&id).is_some()
                        && !send!(json!({"id": id, "type": "complete"})) { return; }
                }
            },
            frame = rd.next() => match frame {
                Some(Ok(Message::Text(t))) => {
                    log.push(Direction::Received, EntryKind::Text, Payload::text_clipped(t.as_str()));
                    let Some((ty, v)) = parse(&t) else { continue };
                    let id = v.get("id").and_then(Value::as_str).map(str::to_owned);
                    match ty.as_str() {
                        "ping" => { if !send!(json!({"type": "pong"})) { return; } }
                        "next" | "error" | "complete" => {
                            let Some(id) = id else { continue };
                            let payload = v.get("payload").cloned().unwrap_or(Value::Null);
                            let ev = match ty.as_str() {
                                "next" => GqlEvent::Next(payload),
                                "error" => GqlEvent::Error(payload),
                                _ => GqlEvent::Complete,
                            };
                            let done = !matches!(ev, GqlEvent::Next(_));
                            let mut overflow = false;
                            if let Some(s) = subs.get(&id) {
                                overflow = s.try_send(ev).is_err();
                            }
                            if done { subs.remove(&id); }
                            else if overflow {
                                // Slow consumer: end this subscription instead of buffering.
                                subs.remove(&id);
                                if !send!(json!({"id": id, "type": "complete"})) { return; }
                            }
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            }
        }
    }
}
