//! NATS core + JetStream client over `async-nats`.

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use async_nats::{ConnectOptions, HeaderMap};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::buffer::SharedQueue;
use crate::payload::Received;
use crate::tls::TlsOptions;
use crate::{MessagingError, Result, transport};

/// How to authenticate to the server.
#[derive(Clone, Default)]
pub enum NatsAuth {
    /// No credentials.
    #[default]
    None,
    /// Username and password.
    UserPass {
        /// Username.
        user: String,
        /// Password.
        password: String,
    },
    /// Static token.
    Token(String),
    /// NKey seed (`SU...`).
    Nkey(String),
    /// Contents of a `.creds` file (JWT + NKey seed).
    Creds(String),
}

impl std::fmt::Debug for NatsAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::UserPass { user, .. } => {
                write!(f, "UserPass {{ user: {user:?}, password: <redacted> }}")
            }
            Self::Token(_) => f.write_str("Token(<redacted>)"),
            Self::Nkey(_) => f.write_str("Nkey(<redacted>)"),
            Self::Creds(_) => f.write_str("Creds(<redacted>)"),
        }
    }
}

/// NATS connection settings.
#[derive(Clone)]
pub struct NatsConfig {
    /// Server URLs: `host`, `host:port`, `nats://host:port` or `tls://host:port`.
    pub servers: Vec<String>,
    /// Connection name shown on the server.
    pub name: Option<String>,
    /// Authentication.
    pub auth: NatsAuth,
    /// TLS / mTLS.
    pub tls: TlsOptions,
    /// Maximum buffered messages per subscription.
    pub buffer_size: usize,
    /// Connect timeout.
    pub connect_timeout: Duration,
    /// Request/reply and JetStream ack timeout.
    pub request_timeout: Duration,
}

impl Default for NatsConfig {
    fn default() -> Self {
        Self {
            servers: vec!["127.0.0.1:4222".into()],
            name: None,
            auth: NatsAuth::None,
            tls: TlsOptions::default(),
            buffer_size: 1000,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for NatsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Server URLs may embed credentials (`nats://user:pw@host`): show hosts only.
        let hosts: Vec<&str> = self
            .servers
            .iter()
            .map(|s| s.rsplit_once('@').map_or(s.as_str(), |(_, h)| h))
            .collect();
        f.debug_struct("NatsConfig")
            .field("servers", &hosts)
            .field("name", &self.name)
            .field("auth", &self.auth)
            .field("tls", &self.tls)
            .finish()
    }
}

/// JetStream consumer acknowledgement policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NatsAckPolicy {
    /// Each message must be acked.
    #[default]
    Explicit,
    /// Acking a message acks all earlier ones.
    All,
    /// No acks.
    None,
}

impl std::str::FromStr for NatsAckPolicy {
    type Err = MessagingError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "explicit" => Ok(Self::Explicit),
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            o => Err(MessagingError::Config(format!(
                "unknown ack policy `{o}` (explicit, all, none)"
            ))),
        }
    }
}

/// Where a JetStream consumer starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NatsDeliver {
    /// All retained messages.
    All,
    /// Only new messages.
    #[default]
    New,
    /// The last message per subject.
    Last,
}

impl std::str::FromStr for NatsDeliver {
    type Err = MessagingError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "new" => Ok(Self::New),
            "last" => Ok(Self::Last),
            o => Err(MessagingError::Config(format!(
                "unknown deliver policy `{o}` (all, new, last)"
            ))),
        }
    }
}

/// A JetStream pull consumer to read from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JetStreamConsumer {
    /// Stream name.
    pub stream: String,
    /// Durable consumer name (ephemeral when `None`).
    pub durable: Option<String>,
    /// Restrict to this subject filter.
    pub filter_subject: Option<String>,
    /// Ack policy.
    pub ack_policy: NatsAckPolicy,
    /// Start position.
    pub deliver: NatsDeliver,
}

/// Result of a JetStream publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JetStreamAck {
    /// Stream that stored the message.
    pub stream: String,
    /// Stream sequence.
    pub sequence: u64,
    /// True when the server de-duplicated the message.
    pub duplicate: bool,
}

/// Build async-nats connect options (TLS material already loaded when needed).
pub fn build_options(
    cfg: &NatsConfig,
    tls: Option<&crate::tls::TlsMaterial>,
) -> Result<ConnectOptions> {
    if cfg.servers.is_empty() {
        return Err(MessagingError::Config("no NATS server given".into()));
    }
    let mut o = match &cfg.auth {
        NatsAuth::None => ConnectOptions::new(),
        NatsAuth::UserPass { user, password } => {
            ConnectOptions::with_user_and_password(user.clone(), password.clone())
        }
        NatsAuth::Token(t) => ConnectOptions::with_token(t.clone()),
        NatsAuth::Nkey(seed) => ConnectOptions::with_nkey(seed.clone()),
        NatsAuth::Creds(c) => ConnectOptions::with_credentials(c)
            .map_err(|e| MessagingError::Config(format!("invalid NATS credentials: {e}")))?,
    };
    o = o
        .connection_timeout(cfg.connect_timeout)
        .request_timeout(Some(cfg.request_timeout));
    if let Some(n) = &cfg.name {
        o = o.name(n);
    }
    if let Some(m) = tls {
        o = o.require_tls(true).tls_client_config(m.client_config()?);
    }
    Ok(o)
}

/// A connected NATS client.
#[derive(Clone)]
pub struct NatsClient {
    client: async_nats::Client,
    buffer_size: usize,
    request_timeout: Duration,
}

impl std::fmt::Debug for NatsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NatsClient").finish_non_exhaustive()
    }
}

fn to_headers(h: &[(String, String)]) -> Result<Option<HeaderMap>> {
    if h.is_empty() {
        return Ok(None);
    }
    let mut map = HeaderMap::new();
    for (k, v) in h {
        let name = async_nats::HeaderName::try_from(k.as_str())
            .map_err(|e| MessagingError::Config(format!("invalid header name `{k}`: {e}")))?;
        map.append(name, v.as_str());
    }
    Ok(Some(map))
}

fn convert(m: &async_nats::Message, info: Vec<(String, String)>) -> Received {
    let headers = m
        .headers
        .as_ref()
        .map(|h| {
            h.iter()
                .flat_map(|(k, vs)| vs.iter().map(move |v| (k.to_string(), v.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Received {
        destination: m.subject.to_string(),
        payload: m.payload.to_vec(),
        headers,
        reply_to: m.reply.as_ref().map(ToString::to_string),
        info,
    }
}

impl NatsClient {
    /// Connect to the first reachable server.
    pub async fn connect(cfg: &NatsConfig) -> Result<Self> {
        let material = if cfg.tls.enabled {
            Some(cfg.tls.load().await?)
        } else {
            None
        };
        let opts = build_options(cfg, material.as_ref())?;
        let addrs: Vec<async_nats::ServerAddr> = cfg
            .servers
            .iter()
            .map(|s| normalize_server(s).parse())
            .collect::<std::result::Result<_, _>>()
            .map_err(|e| MessagingError::Config(format!("invalid NATS server URL: {e}")))?;
        let client = timeout(cfg.connect_timeout, opts.connect(addrs))
            .await
            .map_err(|_| MessagingError::Timeout("NATS connect"))?
            .map_err(transport)?;
        Ok(Self {
            client,
            buffer_size: cfg.buffer_size,
            request_timeout: cfg.request_timeout,
        })
    }

    /// Publish and flush so the message has reached the server.
    pub async fn publish(
        &self,
        subject: &str,
        reply: Option<&str>,
        headers: &[(String, String)],
        payload: Vec<u8>,
    ) -> Result<()> {
        check_subject(subject, false)?;
        let subject = subject.to_owned();
        let payload = payload.into();
        let res = match (reply, to_headers(headers)?) {
            (Some(r), Some(h)) => {
                self.client
                    .publish_with_reply_and_headers(subject, r.to_owned(), h, payload)
                    .await
            }
            (Some(r), None) => {
                self.client
                    .publish_with_reply(subject, r.to_owned(), payload)
                    .await
            }
            (None, Some(h)) => self.client.publish_with_headers(subject, h, payload).await,
            (None, None) => self.client.publish(subject, payload).await,
        };
        res.map_err(transport)?;
        self.client.flush().await.map_err(transport)
    }

    /// Request/reply: publish with a unique inbox and wait for the first response.
    pub async fn request(
        &self,
        subject: &str,
        headers: &[(String, String)],
        payload: Vec<u8>,
    ) -> Result<Received> {
        check_subject(subject, false)?;
        let fut = async {
            match to_headers(headers)? {
                Some(h) => {
                    self.client
                        .request_with_headers(subject.to_owned(), h, payload.into())
                        .await
                }
                None => {
                    self.client
                        .request(subject.to_owned(), payload.into())
                        .await
                }
            }
            .map_err(transport)
        };
        let m = timeout(self.request_timeout, fut)
            .await
            .map_err(|_| MessagingError::Timeout("NATS request"))??;
        if m.status == Some(async_nats::StatusCode::NO_RESPONDERS) {
            return Err(MessagingError::Transport(format!(
                "no responders for `{subject}`"
            )));
        }
        Ok(convert(&m, vec![]))
    }

    /// Subscribe to a subject (wildcards `*` and `>`), optionally in a queue group.
    pub async fn subscribe(&self, subject: &str, queue: Option<&str>) -> Result<NatsSubscription> {
        check_subject(subject, true)?;
        let mut sub = match queue {
            Some(q) => self
                .client
                .queue_subscribe(subject.to_owned(), q.to_owned())
                .await
                .map_err(transport)?,
            None => self
                .client
                .subscribe(subject.to_owned())
                .await
                .map_err(transport)?,
        };
        // The SUB must be on the wire before the caller publishes.
        self.client.flush().await.map_err(transport)?;
        let q = Arc::new(SharedQueue::new(self.buffer_size));
        let q2 = q.clone();
        let task = tokio::spawn(async move {
            while let Some(m) = sub.next().await {
                q2.push(convert(&m, vec![]));
            }
            q2.close("subscription ended");
        });
        Ok(NatsSubscription { queue: q, task })
    }

    /// Publish into a JetStream stream and wait for the server's acknowledgement.
    pub async fn jetstream_publish(
        &self,
        subject: &str,
        headers: &[(String, String)],
        payload: Vec<u8>,
    ) -> Result<JetStreamAck> {
        check_subject(subject, false)?;
        let js = async_nats::jetstream::new(self.client.clone());
        let fut = async {
            let ack = match to_headers(headers)? {
                Some(h) => {
                    js.publish_with_headers(subject.to_owned(), h, payload.into())
                        .await
                }
                None => js.publish(subject.to_owned(), payload.into()).await,
            }
            .map_err(transport)?;
            ack.await.map_err(transport)
        };
        let ack = timeout(self.request_timeout, fut)
            .await
            .map_err(|_| MessagingError::Timeout("JetStream publish ack"))??;
        Ok(JetStreamAck {
            stream: ack.stream,
            sequence: ack.sequence,
            duplicate: ack.duplicate,
        })
    }

    /// Consume from a JetStream pull consumer (created if needed). Messages are acked
    /// after they are buffered unless the ack policy is `none`.
    pub async fn jetstream_consume(&self, spec: &JetStreamConsumer) -> Result<NatsSubscription> {
        if spec.stream.is_empty() {
            return Err(MessagingError::Config(
                "JetStream stream name is empty".into(),
            ));
        }
        let js = async_nats::jetstream::new(self.client.clone());
        let stream = timeout(self.request_timeout, js.get_stream(&spec.stream))
            .await
            .map_err(|_| MessagingError::Timeout("JetStream get stream"))?
            .map_err(transport)?;
        let cfg = pull::Config {
            durable_name: spec.durable.clone(),
            filter_subject: spec.filter_subject.clone().unwrap_or_default(),
            ack_policy: match spec.ack_policy {
                NatsAckPolicy::Explicit => AckPolicy::Explicit,
                NatsAckPolicy::All => AckPolicy::All,
                NatsAckPolicy::None => AckPolicy::None,
            },
            deliver_policy: match spec.deliver {
                NatsDeliver::All => DeliverPolicy::All,
                NatsDeliver::New => DeliverPolicy::New,
                NatsDeliver::Last => DeliverPolicy::Last,
            },
            ..Default::default()
        };
        let consumer = timeout(self.request_timeout, stream.create_consumer(cfg))
            .await
            .map_err(|_| MessagingError::Timeout("JetStream create consumer"))?
            .map_err(transport)?;
        let mut messages = consumer.messages().await.map_err(transport)?;
        let ack = spec.ack_policy != NatsAckPolicy::None;
        let q = Arc::new(SharedQueue::new(self.buffer_size));
        let q2 = q.clone();
        let task = tokio::spawn(async move {
            while let Some(item) = messages.next().await {
                match item {
                    Ok(m) => {
                        let info = m
                            .info()
                            .map(|i| {
                                vec![
                                    ("stream".to_owned(), i.stream.to_owned()),
                                    ("stream_sequence".into(), i.stream_sequence.to_string()),
                                    ("consumer_sequence".into(), i.consumer_sequence.to_string()),
                                    ("delivered".into(), i.delivered.to_string()),
                                    ("pending".into(), i.pending.to_string()),
                                ]
                            })
                            .unwrap_or_default();
                        q2.push(convert(&m.message, info));
                        if ack {
                            let _ = m.ack().await;
                        }
                    }
                    Err(e) => {
                        q2.close(e.to_string());
                        return;
                    }
                }
            }
            q2.close("consumer ended");
        });
        Ok(NatsSubscription { queue: q, task })
    }

    /// Flush and close the connection.
    pub async fn close(self) {
        let _ = self.client.flush().await;
        drop(self.client);
    }
}

/// A live subscription with a bounded buffer.
#[derive(Debug)]
pub struct NatsSubscription {
    queue: Arc<SharedQueue>,
    task: tokio::task::JoinHandle<()>,
}

impl NatsSubscription {
    /// Next message; `Ok(None)` when `wait` elapses first.
    pub async fn recv(&self, wait: Duration) -> Result<Option<Received>> {
        self.queue.recv(wait).await
    }

    /// Messages dropped because the buffer was full.
    pub fn dropped(&self) -> u64 {
        self.queue.dropped()
    }
}

impl Drop for NatsSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Add the `nats://` scheme when absent.
pub fn normalize_server(s: &str) -> String {
    if s.contains("://") {
        s.to_owned()
    } else {
        format!("nats://{s}")
    }
}

fn check_subject(s: &str, allow_wildcards: bool) -> Result<()> {
    if s.is_empty() || s.contains(char::is_whitespace) {
        return Err(MessagingError::Config(format!(
            "invalid NATS subject `{s}`: empty or contains whitespace"
        )));
    }
    if !allow_wildcards && s.split('.').any(|t| t == "*" || t == ">") {
        return Err(MessagingError::Config(format!(
            "cannot publish to wildcard subject `{s}`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
