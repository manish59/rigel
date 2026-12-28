//! AMQP 0-9-1 (RabbitMQ) client over `lapin`.
//!
//! TLS goes through lapin's rustls connector (aws-lc-rs provider, OS roots + the configured CA,
//! mTLS via a PKCS#8 PEM identity). lapin builds that `ClientConfig` itself, so "do not verify"
//! is not available for AMQP.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicGetOptions, BasicNackOptions, BasicPublishOptions,
    BasicQosOptions, ConfirmSelectOptions, ExchangeDeclareOptions, QueueBindOptions,
    QueueDeclareOptions,
};
use lapin::protocol::BasicProperties;
use lapin::tcp::{OwnedIdentity, OwnedTLSConfig};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::uri::{AMQPAuthority, AMQPQueryString, AMQPScheme, AMQPUri, AMQPUserInfo};
use lapin::{Channel, Confirmation, Connection, ConnectionProperties, ExchangeKind};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::buffer::SharedQueue;
use crate::payload::Received;
use crate::tls::TlsOptions;
use crate::{MessagingError, Result, secret, transport};

/// AMQP connection settings.
#[derive(Clone)]
pub struct AmqpConfig {
    /// Broker host.
    pub host: String,
    /// Broker port (5672 plain, 5671 TLS).
    pub port: u16,
    /// Virtual host.
    pub vhost: String,
    /// Username.
    pub username: String,
    /// Password.
    pub password: Option<String>,
    /// TLS / mTLS.
    pub tls: TlsOptions,
    /// Heartbeat interval in seconds (0 disables).
    pub heartbeat_secs: u16,
    /// Maximum buffered messages per consumer.
    pub buffer_size: usize,
    /// Connect timeout.
    pub connect_timeout: Duration,
}

impl Default for AmqpConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: 5672,
            vhost: "/".into(),
            username: "guest".into(),
            password: Some("guest".into()),
            tls: TlsOptions::default(),
            heartbeat_secs: 30,
            buffer_size: 1000,
            connect_timeout: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for AmqpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmqpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("vhost", &self.vhost)
            .field("username", &self.username)
            .field("password", &secret(&self.password))
            .field("tls", &self.tls)
            .finish()
    }
}

impl AmqpConfig {
    /// Parse `amqp[s]://user:pass@host:port/vhost` (percent-encoded vhost, `/` is `%2f`).
    pub fn from_url(url: &str) -> Result<Self> {
        let uri: AMQPUri = url
            .parse()
            .map_err(|e| MessagingError::Config(format!("invalid AMQP URL: {e}")))?;
        let tls = matches!(uri.scheme, AMQPScheme::AMQPS);
        Ok(Self {
            host: uri.authority.host,
            port: uri.authority.port,
            vhost: uri.vhost,
            username: uri.authority.userinfo.username,
            password: Some(uri.authority.userinfo.password),
            tls: TlsOptions {
                enabled: tls,
                ..Default::default()
            },
            heartbeat_secs: uri.query.heartbeat.unwrap_or(30),
            ..Default::default()
        })
    }

    /// The lapin URI for this config (credentials are not rendered into a string).
    pub fn to_uri(&self) -> Result<AMQPUri> {
        if self.host.trim().is_empty() {
            return Err(MessagingError::Config("AMQP host is empty".into()));
        }
        Ok(AMQPUri {
            scheme: if self.tls.enabled {
                AMQPScheme::AMQPS
            } else {
                AMQPScheme::AMQP
            },
            authority: AMQPAuthority {
                userinfo: AMQPUserInfo {
                    username: self.username.clone(),
                    password: self.password.clone().unwrap_or_default(),
                },
                host: self.host.clone(),
                port: self.port,
            },
            vhost: self.vhost.clone(),
            query: AMQPQueryString {
                heartbeat: Some(self.heartbeat_secs),
                connection_timeout: Some(self.connect_timeout.as_millis() as u64),
                ..Default::default()
            },
        })
    }
}

fn tls_config(m: Option<&crate::tls::TlsMaterial>) -> Result<OwnedTLSConfig> {
    let Some(m) = m else {
        return Ok(OwnedTLSConfig::default());
    };
    if m.insecure {
        return Err(MessagingError::Config(
            "AMQP does not support skipping TLS verification; pass --ca-file instead".into(),
        ));
    }
    let identity = match (&m.cert_pem, &m.key_pem) {
        (Some(c), Some(k)) => Some(OwnedIdentity::PKCS8 {
            pem: c.clone(),
            key: k.clone(),
        }),
        _ => None,
    };
    Ok(OwnedTLSConfig {
        identity,
        cert_chain: m
            .ca_pem
            .as_ref()
            .map(|p| String::from_utf8_lossy(p).into_owned()),
    })
}

/// Exchange types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeType {
    /// Exact routing-key match.
    #[default]
    Direct,
    /// Broadcast.
    Fanout,
    /// Pattern match (`*`, `#`).
    Topic,
    /// Header match.
    Headers,
}

impl std::str::FromStr for ExchangeType {
    type Err = MessagingError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "direct" => Ok(Self::Direct),
            "fanout" => Ok(Self::Fanout),
            "topic" => Ok(Self::Topic),
            "headers" => Ok(Self::Headers),
            o => Err(MessagingError::Config(format!(
                "unknown exchange type `{o}` (direct, fanout, topic, headers)"
            ))),
        }
    }
}

/// Options for declaring a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDeclare {
    /// Survive broker restarts.
    #[serde(default)]
    pub durable: bool,
    /// Only this connection may use it; deleted when the connection closes.
    #[serde(default)]
    pub exclusive: bool,
    /// Deleted when the last consumer leaves.
    #[serde(default)]
    pub auto_delete: bool,
}

/// Bind a queue to an exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// Exchange name.
    pub exchange: String,
    /// Declare the exchange first with this type (skip when it already exists).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declare_type: Option<ExchangeType>,
    /// Binding (routing) key or pattern.
    #[serde(default)]
    pub routing_key: String,
}

/// What to publish.
#[derive(Debug, Clone, Default)]
pub struct AmqpPublish {
    /// Exchange (empty = default exchange, routing key is the queue name).
    pub exchange: String,
    /// Routing key.
    pub routing_key: String,
    /// Fail (return) if the message cannot be routed to a queue.
    pub mandatory: bool,
    /// delivery-mode 2.
    pub persistent: bool,
    /// Content type property.
    pub content_type: Option<String>,
    /// Application headers (strings).
    pub headers: Vec<(String, String)>,
    /// reply-to property.
    pub reply_to: Option<String>,
    /// correlation-id property.
    pub correlation_id: Option<String>,
    /// message-id property.
    pub message_id: Option<String>,
    /// Per-message TTL in milliseconds.
    pub expiration_ms: Option<u64>,
    /// Priority 0-255.
    pub priority: Option<u8>,
}

/// What to consume.
#[derive(Debug, Clone, Default)]
pub struct AmqpConsume {
    /// Queue to read.
    pub queue: String,
    /// Declare the queue first.
    pub declare: Option<QueueDeclare>,
    /// Bindings to create (requires `declare` for server-named queues).
    pub bindings: Vec<Binding>,
    /// Prefetch count (0 = unlimited).
    pub prefetch: u16,
    /// Broker does not expect acks (auto-ack: every delivery is removed from the queue).
    pub no_ack: bool,
    /// Look without consuming: deliveries are never acked, so the broker puts them back
    /// on the queue when the channel closes. Overrides `no_ack`. At most `prefetch`
    /// messages (when set) are held at a time.
    pub peek: bool,
    /// Exclusive consumer.
    pub exclusive: bool,
    /// Consumer tag (server generated when empty).
    pub consumer_tag: String,
}

fn field_table(h: &[(String, String)]) -> FieldTable {
    let mut t = FieldTable::default();
    for (k, v) in h {
        t.insert(
            ShortString::from(k.as_str()),
            AMQPValue::LongString(v.as_str().into()),
        );
    }
    t
}

/// Build the message properties for a publish.
pub fn properties(p: &AmqpPublish) -> BasicProperties {
    let mut props = BasicProperties::default();
    if let Some(c) = &p.content_type {
        props = props.with_content_type(c.as_str().into());
    }
    if p.persistent {
        props = props.with_delivery_mode(2);
    }
    if !p.headers.is_empty() {
        props = props.with_headers(field_table(&p.headers));
    }
    if let Some(r) = &p.reply_to {
        props = props.with_reply_to(r.as_str().into());
    }
    if let Some(c) = &p.correlation_id {
        props = props.with_correlation_id(c.as_str().into());
    }
    if let Some(m) = &p.message_id {
        props = props.with_message_id(m.as_str().into());
    }
    if let Some(e) = p.expiration_ms {
        props = props.with_expiration(e.to_string().into());
    }
    if let Some(n) = p.priority {
        props = props.with_priority(n);
    }
    props
}

fn value_text(v: &AMQPValue) -> String {
    match v {
        AMQPValue::LongString(s) => s.to_string(),
        AMQPValue::ShortString(s) => s.to_string(),
        AMQPValue::Boolean(b) => b.to_string(),
        other => format!("{other:?}"),
    }
}

fn convert(d: &lapin::message::Delivery) -> Received {
    let p = &d.properties;
    let headers = p
        .headers()
        .as_ref()
        .map(|t| {
            t.inner()
                .iter()
                .map(|(k, v)| (k.to_string(), value_text(v)))
                .collect()
        })
        .unwrap_or_default();
    let mut info = vec![
        ("exchange".to_owned(), d.exchange.to_string()),
        ("routing_key".into(), d.routing_key.to_string()),
        ("delivery_tag".into(), d.delivery_tag.to_string()),
        ("redelivered".into(), d.redelivered.to_string()),
    ];
    if let Some(c) = p.content_type() {
        info.push(("content_type".into(), c.to_string()));
    }
    if let Some(c) = p.correlation_id() {
        info.push(("correlation_id".into(), c.to_string()));
    }
    if let Some(m) = p.message_id() {
        info.push(("message_id".into(), m.to_string()));
    }
    Received {
        destination: d.routing_key.to_string(),
        payload: d.data.clone(),
        headers,
        reply_to: p.reply_to().as_ref().map(ToString::to_string),
        info,
    }
}

/// A connected AMQP client with one channel.
pub struct AmqpClient {
    conn: Connection,
    channel: Channel,
    confirms: bool,
    buffer_size: usize,
}

impl std::fmt::Debug for AmqpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmqpClient").finish_non_exhaustive()
    }
}

impl AmqpClient {
    /// Connect, open a channel and enable publisher confirms.
    pub async fn connect(cfg: &AmqpConfig) -> Result<Self> {
        let material = if cfg.tls.enabled {
            Some(cfg.tls.load().await?)
        } else {
            None
        };
        let uri = cfg.to_uri()?;
        let tls = tls_config(material.as_ref())?;
        let runtime = lapin::runtime::default_runtime().map_err(transport)?;
        let conn = timeout(
            cfg.connect_timeout,
            Connection::connect_uri_with_config(uri, ConnectionProperties::default(), tls, runtime),
        )
        .await
        .map_err(|_| MessagingError::Timeout("AMQP connect"))?
        .map_err(transport)?;
        let channel = conn.create_channel().await.map_err(transport)?;
        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await
            .map_err(transport)?;
        Ok(Self {
            conn,
            channel,
            confirms: true,
            buffer_size: cfg.buffer_size,
        })
    }

    /// Declare an exchange.
    pub async fn declare_exchange(
        &self,
        name: &str,
        kind: ExchangeType,
        durable: bool,
    ) -> Result<()> {
        let kind = match kind {
            ExchangeType::Direct => ExchangeKind::Direct,
            ExchangeType::Fanout => ExchangeKind::Fanout,
            ExchangeType::Topic => ExchangeKind::Topic,
            ExchangeType::Headers => ExchangeKind::Headers,
        };
        self.channel
            .exchange_declare(
                name.into(),
                kind,
                ExchangeDeclareOptions {
                    durable,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .map_err(transport)
    }

    /// Declare a queue; returns its (possibly server-generated) name.
    pub async fn declare_queue(&self, name: &str, o: &QueueDeclare) -> Result<String> {
        let q = self
            .channel
            .queue_declare(
                name.into(),
                QueueDeclareOptions {
                    durable: o.durable,
                    exclusive: o.exclusive,
                    auto_delete: o.auto_delete,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .map_err(transport)?;
        Ok(q.name().to_string())
    }

    /// Bind a queue to an exchange.
    pub async fn bind(&self, queue: &str, b: &Binding) -> Result<()> {
        if let Some(kind) = b.declare_type {
            self.declare_exchange(&b.exchange, kind, false).await?;
        }
        self.channel
            .queue_bind(
                queue.into(),
                b.exchange.as_str().into(),
                b.routing_key.as_str().into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .map_err(transport)
    }

    /// Publish and wait for the broker's confirm. A `mandatory` message that cannot be
    /// routed is reported as an error.
    pub async fn publish(&self, p: &AmqpPublish, payload: &[u8]) -> Result<()> {
        let confirm = self
            .channel
            .basic_publish(
                p.exchange.as_str().into(),
                p.routing_key.as_str().into(),
                BasicPublishOptions {
                    mandatory: p.mandatory,
                    ..Default::default()
                },
                payload,
                properties(p),
            )
            .await
            .map_err(transport)?;
        if !self.confirms {
            return Ok(());
        }
        match confirm.await.map_err(transport)? {
            Confirmation::Ack(None) | Confirmation::NotRequested => Ok(()),
            Confirmation::Ack(Some(r)) => Err(MessagingError::Transport(format!(
                "message was returned as unroutable: {} {}",
                r.reply_code, r.reply_text
            ))),
            Confirmation::Nack(_) => Err(MessagingError::Transport(
                "broker rejected the message (nack)".into(),
            )),
        }
    }

    /// Start consuming: optional declare + bindings, then a bounded buffer fed by a task.
    /// Messages are acked once buffered unless `no_ack` (broker auto-ack) or `peek`
    /// (never acked; requeued by the broker when the channel closes).
    pub async fn consume(&self, spec: &AmqpConsume) -> Result<AmqpSubscription> {
        let mut queue = spec.queue.clone();
        if let Some(d) = &spec.declare {
            queue = self.declare_queue(&spec.queue, d).await?;
        }
        for b in &spec.bindings {
            self.bind(&queue, b).await?;
        }
        if spec.prefetch > 0 {
            self.channel
                .basic_qos(spec.prefetch, BasicQosOptions::default())
                .await
                .map_err(transport)?;
        }
        let mut consumer = self
            .channel
            .basic_consume(
                queue.as_str().into(),
                spec.consumer_tag.as_str().into(),
                BasicConsumeOptions {
                    no_ack: spec.no_ack && !spec.peek,
                    exclusive: spec.exclusive,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .map_err(transport)?;
        // Peeked deliveries stay unacked; auto-acked ones need no ack.
        let send_ack = !spec.no_ack && !spec.peek;
        let q = Arc::new(SharedQueue::new(self.buffer_size));
        let q2 = q.clone();
        let task = tokio::spawn(async move {
            while let Some(item) = consumer.next().await {
                match item {
                    Ok(d) => {
                        q2.push(convert(&d));
                        if send_ack {
                            let _ = d.ack(BasicAckOptions::default()).await;
                        }
                    }
                    Err(e) => {
                        q2.close(e.to_string());
                        return;
                    }
                }
            }
            q2.close("consumer cancelled");
        });
        Ok(AmqpSubscription { queue: q, task })
    }

    /// Close the channel and connection.
    pub async fn close(self) {
        let _ = self.channel.close(200, "bye".into()).await;
        let _ = self.conn.close(200, "bye".into()).await;
    }
}

/// Most messages one [`AmqpClient::peek_get`] reads.
pub const MAX_PEEK: u32 = 100;

/// Depth and consumer count of a queue, from a passive declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct QueueStatus {
    /// Messages ready for delivery.
    pub messages: u32,
    /// Active consumers.
    pub consumers: u32,
}

impl AmqpClient {
    /// Queue depth and consumer count via a passive declare: never creates or changes
    /// the queue. A missing queue is an error. Uses its own short-lived channel, because
    /// the broker closes the channel on that error.
    pub async fn queue_status(&self, name: &str) -> Result<QueueStatus> {
        let channel = self.temporary_channel().await?;
        let q = channel
            .queue_declare(
                name.into(),
                QueueDeclareOptions {
                    passive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .map_err(transport)?;
        Ok(QueueStatus {
            messages: q.message_count(),
            consumers: q.consumer_count(),
        })
    }

    /// A channel for one operation. Dropping it (on return, error or cancellation) closes
    /// it, and the broker then requeues whatever it delivered and was not settled.
    async fn temporary_channel(&self) -> Result<Channel> {
        self.conn.create_channel().await.map_err(transport)
    }

    /// Look at up to `max` messages (at most [`MAX_PEEK`]) with `basic.get`, then requeue
    /// all of them with `basic.nack`. Nothing is removed, but the broker marks them
    /// `redelivered`, and requeued messages may change position in the queue. On a quorum
    /// queue each requeue can also count toward the message's delivery count, so repeated
    /// peeks can reach a `delivery-limit`, after which the broker drops or dead-letters it.
    /// A read that fails part way is an error; what was already read goes back to the queue.
    pub async fn peek_get(&self, queue: &str, max: u32) -> Result<Vec<Received>> {
        let max = max.clamp(1, MAX_PEEK);
        let channel = self.temporary_channel().await?;
        let mut held = Vec::new();
        while held.len() < max as usize {
            match channel
                .basic_get(queue.into(), BasicGetOptions { no_ack: false })
                .await
            {
                Ok(Some(m)) => held.push(m.delivery),
                Ok(None) => break,
                // Dropping the channel requeues what was read.
                Err(e) => {
                    return Err(MessagingError::Transport(format!(
                        "peek failed after {} message(s), which the broker returns to the queue: {e}",
                        held.len()
                    )));
                }
            }
        }
        let out: Vec<Received> = held.iter().map(convert).collect();
        let mut requeue_failed = 0usize;
        for d in &held {
            let nack = BasicNackOptions {
                multiple: false,
                requeue: true,
            };
            if d.nack(nack).await.is_err() {
                requeue_failed += 1;
            }
        }
        // Anything not nacked is requeued by the close.
        let closed = channel.close(200, "peek done".into()).await;
        if requeue_failed > 0 && closed.is_err() {
            return Err(MessagingError::Transport(format!(
                "could not requeue {requeue_failed} peeked message(s); the broker restores them when the connection closes"
            )));
        }
        Ok(out)
    }
}

/// A live consumer with a bounded buffer.
#[derive(Debug)]
pub struct AmqpSubscription {
    queue: Arc<SharedQueue>,
    task: tokio::task::JoinHandle<()>,
}

impl AmqpSubscription {
    /// Next message; `Ok(None)` when `wait` elapses first.
    pub async fn recv(&self, wait: Duration) -> Result<Option<Received>> {
        self.queue.recv(wait).await
    }

    /// Messages dropped because the buffer was full.
    pub fn dropped(&self) -> u64 {
        self.queue.dropped()
    }
}

impl Drop for AmqpSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests;
