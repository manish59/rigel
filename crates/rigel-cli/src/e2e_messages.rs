//! `pm.messages`: wait for a message on Kafka, SQS, Redis, MQTT, AMQP or NATS.
//!
//! A source is `kind:target` (`kafka:orders`, `sqs:https://...`, `redis:stream:events`,
//! `redis:channel:news`, `mqtt:orders/+`, `amqp:queue`, `nats:orders.>`). Connection
//! settings come from `messaging/<profile>.toml` in the collection (the profile defaults
//! to the kind); secrets are referenced by environment variable name (`*_env`), never
//! written in the file. `mem:<name>` is an in-process source registered by the embedder
//! (tests).
//!
//! Each source is opened once per run and keeps buffering until the run ends, so call
//! `pm.messages.listen(source)` before the request that triggers the message.

use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rigel_engine::single::SendGuard;
use rigel_messaging::Received;
use rigel_queues::wait::BoxFuture;
use rigel_queues::{BatchSource, Message, MessageFilter, MessageSource, wait_for_message};
use rigel_script::MessageService;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, mpsc};

/// Directory of messaging profiles inside a collection.
pub const MESSAGING_DIR: &str = "messaging";

/// Profile keys that must never hold a literal secret.
const SECRET_KEYS: &[&str] = &[
    "password",
    "pass",
    "token",
    "secret",
    "secret_key",
    "access_key",
    "session_token",
    "creds",
    "nkey",
];

type SourceMap = HashMap<String, Box<dyn MessageSource>>;

/// Opens and caches message sources for a run.
pub struct MessageHub {
    root: PathBuf,
    handle: Handle,
    open: Mutex<SourceMap>,
    memory: std::sync::Mutex<SourceMap>,
    sinks: std::sync::Mutex<HashMap<String, mpsc::Sender<Message>>>,
    guard: std::sync::OnceLock<Arc<dyn SendGuard>>,
}

impl std::fmt::Debug for MessageHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageHub")
            .field("root", &self.root)
            .finish()
    }
}

impl MessageHub {
    /// A hub reading profiles from `<root>/messaging/`. Create inside a tokio runtime.
    pub fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            root,
            handle: Handle::current(),
            open: Mutex::default(),
            memory: std::sync::Mutex::default(),
            sinks: std::sync::Mutex::default(),
            guard: std::sync::OnceLock::new(),
        })
    }

    /// Check every publish's broker hosts against the run's policy.
    pub fn set_guard(&self, guard: Arc<dyn SendGuard>) {
        let _ = self.guard.set(guard);
    }

    /// Register an in-process publish target reachable as `mem:<name>` (tests).
    #[cfg(test)]
    pub fn register_memory_sink(&self, name: &str, sink: mpsc::Sender<Message>) {
        self.sinks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), sink);
    }

    async fn publish(&self, arg: &Value, source: &str, profile: &str) -> Result<Value> {
        let (kind, target) = source
            .split_once(':')
            .filter(|(k, t)| !k.is_empty() && !t.is_empty())
            .with_context(|| {
                format!(
                    "source `{source}` must look like `kind:target` ({})",
                    crate::e2e_publish::KINDS
                )
            })?;
        let p = crate::e2e_publish::Publish::from_arg(arg);
        if kind == "mem" {
            let sink = self
                .sinks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(target)
                .cloned()
                .ok_or_else(|| anyhow!("no in-process sink `{target}`"))?;
            return crate::e2e_publish::to_sink(&sink, target, &p);
        }
        let profile_name = if profile.is_empty() { kind } else { profile };
        let table = load_profile(&self.root, profile_name)?;
        crate::e2e_publish::publish(
            kind,
            target,
            &table,
            &self.root,
            &p,
            self.guard.get().map(|g| g.as_ref()),
        )
        .await
        .map_err(|e| anyhow!("{source}: {e:#}"))
    }

    /// Register an in-process source reachable as `mem:<name>` (tests).
    #[cfg(test)]
    pub fn register_memory(&self, name: &str, source: Box<dyn MessageSource>) {
        self.memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), source);
    }

    /// Drop every open source (closes connections).
    pub async fn close_all(&self) {
        self.open.lock().await.clear();
    }

    async fn take(
        &self,
        key: &str,
        source: &str,
        profile: &str,
        from: &str,
    ) -> Result<Box<dyn MessageSource>> {
        if let Some(s) = self.open.lock().await.remove(key) {
            return Ok(s);
        }
        let (kind, target) = source
            .split_once(':')
            .filter(|(k, t)| !k.is_empty() && !t.is_empty())
            .with_context(|| {
                format!("source `{source}` must look like `kind:target` (kafka, sqs, redis, mqtt, amqp, nats)")
            })?;
        if kind == "mem" {
            return self
                .memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(target)
                .ok_or_else(|| anyhow!("no in-process source `{target}`"));
        }
        let profile_name = if profile.is_empty() { kind } else { profile };
        let table = load_profile(&self.root, profile_name)?;
        open_source(kind, target, &table, &self.root, from).await
    }

    pub(crate) async fn run(&self, arg: Value, remaining: Duration) -> Result<Value> {
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let source = text("source");
        if source.is_empty() {
            bail!("pm.messages: `source` is required");
        }
        let profile = text("profile");
        let from = text("from");
        let key = format!("{source}\u{0}{profile}");
        let op = text("op");
        if op == "publish" {
            return self.publish(&arg, &source, &profile).await;
        }
        let mut src = self.take(&key, &source, &profile, &from).await?;
        let out = match op.as_str() {
            "listen" => Ok(Value::Null),
            "wait" => {
                let filter = filter_from(arg.get("match"))?;
                let wait = arg
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .map_or(remaining, Duration::from_millis)
                    .min(remaining);
                match wait_for_message(src.as_mut(), &filter, wait).await {
                    Ok(m) => Ok(message_json(&m)),
                    Err(e) => Err(anyhow!("{source}: {e}")),
                }
            }
            other => Err(anyhow!("pm.messages: unknown operation `{other}`")),
        };
        // Keep the source (and anything it buffered) for the next call.
        self.open.lock().await.insert(key, src);
        out
    }
}

impl MessageService for MessageHub {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        self.handle
            .block_on(self.run(arg, timeout))
            .map_err(|e| format!("{e:#}"))
    }
}

fn filter_from(m: Option<&Value>) -> Result<MessageFilter> {
    let mut f = MessageFilter::any();
    let Some(m) = m.filter(|m| !m.is_null()) else {
        return Ok(f);
    };
    f.key = m.get("key").and_then(Value::as_str).map(str::to_owned);
    f.body_contains = m
        .get("bodyContains")
        .or_else(|| m.get("body_contains"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(j) = m.get("json") {
        let path = j
            .get("path")
            .and_then(Value::as_str)
            .context("match.json needs a `path`")?;
        f.json_path = Some((
            path.to_owned(),
            j.get("value").cloned().unwrap_or(Value::Null),
        ));
    }
    f.header = match m.get("header") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) => Some((n.clone(), None)),
        Some(h) => {
            let name = h
                .get("name")
                .and_then(Value::as_str)
                .context("match.header needs a `name`")?;
            Some((
                name.to_owned(),
                h.get("value").and_then(Value::as_str).map(str::to_owned),
            ))
        }
    };
    Ok(f)
}

fn message_json(m: &Message) -> Value {
    let body = m.text().into_owned();
    let mut headers = serde_json::Map::new();
    for (k, v) in &m.headers {
        headers.insert(k.clone(), Value::String(v.clone()));
    }
    json!({
        "source": m.source,
        "id": m.id,
        "key": m.key,
        "body": body,
        "json": serde_json::from_str::<Value>(&body).ok(),
        "headers": headers,
    })
}

// ---------------------------------------------------------------- profiles

pub(crate) fn load_profile(root: &Path, name: &str) -> Result<toml::Table> {
    if name.contains(['/', '\\']) || name.starts_with('.') {
        bail!("invalid messaging profile name `{name}`");
    }
    let path = root.join(MESSAGING_DIR).join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "no messaging profile `{name}` (expected {}; secrets go in `*_env` entries naming environment variables)",
            path.display()
        )
    })?;
    let table: toml::Table = text
        .parse()
        .with_context(|| format!("{}: invalid TOML", path.display()))?;
    for k in SECRET_KEYS {
        if table.contains_key(*k) {
            bail!(
                "{}: `{k}` is not allowed: secrets are never stored in the collection. Use `{k}_env` naming an environment variable",
                path.display()
            );
        }
    }
    Ok(table)
}

pub(crate) fn s(t: &toml::Table, k: &str) -> Option<String> {
    t.get(k).and_then(toml::Value::as_str).map(str::to_owned)
}

pub(crate) fn secret(t: &toml::Table, k: &str) -> Result<Option<String>> {
    let Some(var) = s(t, &format!("{k}_env")) else {
        return Ok(None);
    };
    std::env::var(&var)
        .map(Some)
        .map_err(|_| anyhow!("environment variable `{var}` (for `{k}_env`) is not set"))
}

fn port(t: &toml::Table, default: u16) -> u16 {
    t.get("port")
        .and_then(toml::Value::as_integer)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(default)
}

fn tls(t: &toml::Table) -> rigel_messaging::TlsOptions {
    rigel_messaging::TlsOptions {
        enabled: t.get("tls").and_then(toml::Value::as_bool).unwrap_or(false),
        ..Default::default()
    }
}

// ----------------------------------------------------------------- sources

async fn open_source(
    kind: &str,
    target: &str,
    t: &toml::Table,
    root: &Path,
    from: &str,
) -> Result<Box<dyn MessageSource>> {
    match kind {
        "kafka" => kafka(target, t, root, from),
        "sqs" => sqs(target, t),
        "redis" => redis(target, t).await,
        "mqtt" => mqtt(target, t).await,
        "amqp" => amqp(target, t).await,
        "nats" => nats(target, t).await,
        other => {
            bail!("unknown message source kind `{other}` (kafka, sqs, redis, mqtt, amqp, nats)")
        }
    }
}

/// A source over a `recv(wait)`-style client: polls in short slices, so dropping a wait
/// never loses a message.
struct PollSource {
    poll: Box<dyn FnMut() -> BoxFuture<'static, Result<Option<Message>>> + Send>,
    _keep: Box<dyn Any + Send>,
}

impl MessageSource for PollSource {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move {
            loop {
                if let Some(m) = (self.poll)().await? {
                    return Ok(Some(m));
                }
            }
        })
    }
}

const SLICE: Duration = Duration::from_millis(200);

fn received(r: Received, source: &str) -> Message {
    let mut m = Message::new(source.to_owned(), r.payload);
    m.key = Some(r.destination);
    m.headers = r.headers;
    m
}

pub(crate) fn mqtt_config(t: &toml::Table) -> Result<rigel_messaging::mqtt::MqttConfig> {
    Ok(rigel_messaging::mqtt::MqttConfig {
        host: s(t, "host").unwrap_or_else(|| "localhost".into()),
        port: port(t, 1883),
        client_id: s(t, "client_id"),
        username: s(t, "username"),
        password: secret(t, "password")?,
        tls: tls(t),
        ..Default::default()
    })
}

async fn mqtt(topic: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = mqtt_config(t)?;
    let client = Arc::new(rigel_messaging::mqtt::MqttClient::connect(&cfg).await?);
    client.subscribe(topic, 1).await?;
    let (c, src) = (client.clone(), format!("mqtt:{topic}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new(client),
    }))
}

pub(crate) fn amqp_config(t: &toml::Table) -> Result<rigel_messaging::amqp::AmqpConfig> {
    let mut cfg = match secret(t, "url")?.or_else(|| s(t, "url")) {
        Some(url) => rigel_messaging::amqp::AmqpConfig::from_url(&url)?,
        None => rigel_messaging::amqp::AmqpConfig {
            host: s(t, "host").unwrap_or_else(|| "localhost".into()),
            port: port(t, 5672),
            vhost: s(t, "vhost").unwrap_or_else(|| "/".into()),
            username: s(t, "username").unwrap_or_else(|| "guest".into()),
            password: secret(t, "password")?,
            tls: tls(t),
            ..Default::default()
        },
    };
    if let Some(p) = secret(t, "password")? {
        cfg.password = Some(p);
    }
    Ok(cfg)
}

async fn amqp(queue: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = amqp_config(t)?;
    let client = Arc::new(rigel_messaging::amqp::AmqpClient::connect(&cfg).await?);
    let declare = t
        .get("declare")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
        .then_some(rigel_messaging::amqp::QueueDeclare {
            durable: false,
            exclusive: false,
            auto_delete: true,
        });
    let sub = Arc::new(
        client
            .consume(&rigel_messaging::amqp::AmqpConsume {
                queue: queue.to_owned(),
                declare,
                no_ack: true,
                ..Default::default()
            })
            .await?,
    );
    let (c, src) = (sub.clone(), format!("amqp:{queue}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new((client, sub)),
    }))
}

pub(crate) fn nats_config(t: &toml::Table) -> Result<rigel_messaging::nats::NatsConfig> {
    use rigel_messaging::nats::{NatsAuth, NatsConfig};
    let servers = match t.get("servers").and_then(toml::Value::as_array) {
        Some(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        None => vec![s(t, "url").unwrap_or_else(|| "127.0.0.1:4222".into())],
    };
    let auth = match (
        secret(t, "token")?,
        s(t, "username"),
        secret(t, "password")?,
    ) {
        (Some(tok), _, _) => NatsAuth::Token(tok),
        (None, Some(user), Some(password)) => NatsAuth::UserPass { user, password },
        _ => NatsAuth::None,
    };
    Ok(NatsConfig {
        servers,
        auth,
        tls: tls(t),
        ..Default::default()
    })
}

async fn nats(subject: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = nats_config(t)?;
    let client = Arc::new(rigel_messaging::nats::NatsClient::connect(&cfg).await?);
    let sub = Arc::new(client.subscribe(subject, None).await?);
    let (c, src) = (sub.clone(), format!("nats:{subject}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new((client, sub)),
    }))
}

pub(crate) fn redis_config(t: &toml::Table) -> Result<rigel_queues::redis_client::RedisConfig> {
    use rigel_queues::redis_client::RedisConfig;
    Ok(RedisConfig {
        url: secret(t, "url")?
            .or_else(|| s(t, "url"))
            .unwrap_or_else(|| "redis://127.0.0.1:6379".into()),
        username: s(t, "username"),
        password: secret(t, "password")?,
        ..Default::default()
    })
}

async fn redis(target: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    use rigel_queues::redis_client::RedisClient;
    let cfg = redis_config(t)?;
    let client = RedisClient::connect(&cfg).await?;
    let (mode, name) = match target.split_once(':') {
        Some(("stream", n)) => ("stream", n),
        Some(("channel", n)) => ("channel", n),
        _ => ("stream", target),
    };
    if mode == "channel" {
        let sub = client.subscribe(&[name.to_owned()], &[], 1000).await?;
        return Ok(Box::new(sub));
    }
    let reader = client.stream_reader(name, None, None).await?;
    Ok(Box::new(BatchSource::new(
        reader,
        Duration::from_millis(500),
    )))
}

pub(crate) fn aws(t: &toml::Table) -> Result<(rigel_queues::aws::AwsCredentials, String)> {
    use rigel_queues::aws::AwsCredentials;
    let creds = match (secret(t, "access_key_id")?, secret(t, "secret_access_key")?) {
        (Some(access_key), Some(secret_key)) => AwsCredentials {
            access_key,
            secret_key,
            session_token: secret(t, "session_token")?,
        },
        _ => AwsCredentials::from_env()?,
    };
    let region = s(t, "region")
        .or_else(|| std::env::var("AWS_REGION").ok())
        .unwrap_or_else(|| "us-east-1".into());
    Ok((creds, region))
}

pub(crate) fn sqs_client(t: &toml::Table) -> Result<rigel_queues::sqs::SqsClient> {
    let (creds, region) = aws(t)?;
    let mut client = rigel_queues::sqs::SqsClient::new(creds, &region)?;
    if let Some(e) = s(t, "endpoint") {
        client = client.endpoint(e);
    }
    Ok(client)
}

fn sqs(queue_url: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let client = sqs_client(t)?;
    Ok(Box::new(BatchSource::new(
        client.consumer(queue_url),
        Duration::from_secs(1),
    )))
}

/// Streams a Kafka consume into a channel.
struct KafkaSource {
    rx: mpsc::Receiver<Message>,
    task: tokio::task::JoinHandle<()>,
}

impl MessageSource for KafkaSource {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move { Ok(self.rx.recv().await) })
    }
}

impl Drop for KafkaSource {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn kafka_profile(
    t: &toml::Table,
    root: &Path,
) -> Result<rigel_stream::config::KafkaProfile> {
    use rigel_stream::config::KafkaProfile;
    match s(t, "profile") {
        Some(name) => KafkaProfile::resolve(&name, root),
        None => {
            let brokers = s(t, "brokers").context("kafka profile needs `brokers` or `profile`")?;
            Ok(KafkaProfile {
                brokers,
                ..Default::default()
            })
        }
    }
}

fn kafka(topic: &str, t: &toml::Table, root: &Path, from: &str) -> Result<Box<dyn MessageSource>> {
    use rigel_stream::kafka::KafkaClient;
    use rigel_stream::{ConsumeSpec, Flow, StartPosition, StreamClient};
    let profile = kafka_profile(t, root)?;
    let client = KafkaClient::new(&profile)?;
    let start = match from {
        "earliest" | "beginning" => StartPosition::Earliest,
        _ => StartPosition::Latest,
    };
    let spec = ConsumeSpec {
        destination: topic.to_owned(),
        start,
        partitions: None,
        group: s(t, "group"),
        commit: false,
        stop_at_end: false,
        max_duration: None,
    };
    let (tx, rx) = mpsc::channel(1000);
    let src = format!("kafka:{topic}");
    let task = tokio::spawn(async move {
        let handler = Box::new(move |m: rigel_stream::StreamMessage| {
            let mut msg = Message::new(src.clone(), m.value.unwrap_or_default());
            msg.id = Some(format!("{}:{}", m.partition, m.offset));
            msg.key = m.key.map(|k| String::from_utf8_lossy(&k).into_owned());
            msg.headers = m
                .headers
                .into_iter()
                .map(|(k, v)| (k, String::from_utf8_lossy(&v).into_owned()))
                .collect();
            if tx.blocking_send(msg).is_err() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        let _ = client.consume(spec, handler).await;
    });
    Ok(Box::new(KafkaSource { rx, task }))
}
