//! `pm.messages.publish`: send a message to Kafka, SQS, SNS, Redis, MQTT, AMQP, NATS,
//! Pub/Sub, Service Bus (or an in-process test sink).
//!
//! Publishing is a side effect, so it is refused when the profile sets
//! `allow_publish = false`, and every broker host goes through the run's policy guard
//! first. Only the source, never the payload, is written to the report timeline.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rigel_engine::single::SendGuard;
use rigel_queues::Message;
use serde_json::{Value, json};

use crate::clients::{Client, ClientKey, MessagePool};
use crate::messages::{
    amqp_config, aws, kafka_profile_with, mqtt_config, nats_config, redis_config, s, secret,
    sqs_client,
};

/// Everything a publish call carries, decoded from the script's argument.
pub struct Publish {
    /// The payload.
    pub value: Value,
    /// Message key (Kafka, Pub/Sub ordering key, ...).
    pub key: Option<String>,
    /// Headers / attributes.
    pub headers: Vec<(String, String)>,
    /// Kafka partition.
    pub partition: Option<i32>,
    /// Schema Registry schema for the value.
    pub schema: Option<Value>,
    /// The whole script argument (kind-specific options).
    pub arg: Value,
}

impl Publish {
    /// Decode the script's argument.
    pub fn from_arg(arg: &Value) -> Self {
        let text = |v: &Value| match v {
            Value::String(x) => x.clone(),
            other => other.to_string(),
        };
        let headers = match arg.get("headers") {
            Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
            _ => vec![],
        };
        Self {
            value: arg.get("value").cloned().unwrap_or(Value::Null),
            key: arg.get("key").filter(|k| !k.is_null()).map(text),
            headers,
            partition: arg
                .get("partition")
                .and_then(Value::as_i64)
                .and_then(|p| i32::try_from(p).ok()),
            schema: arg.get("schema").filter(|v| !v.is_null()).cloned(),
            arg: arg.clone(),
        }
    }

    /// The payload bytes: strings go as-is, anything else as JSON.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        match &self.value {
            Value::String(x) => x.clone().into_bytes(),
            Value::Null => vec![],
            other => other.to_string().into_bytes(),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes()).into_owned()
    }

    fn opt_str(&self, k: &str) -> Option<String> {
        self.arg.get(k).and_then(Value::as_str).map(str::to_owned)
    }

    fn content_type(&self) -> Option<String> {
        self.opt_str("contentType")
            .or_else(|| (!self.value.is_string()).then(|| "application/json".to_owned()))
    }
}

/// Drop `user:password@` from a URL so it can be logged and policy-checked.
fn strip_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            let (auth, tail) = rest.split_at(end);
            let host = auth.rsplit('@').next().unwrap_or(auth);
            format!("{scheme}://{host}{tail}")
        }
        None => url.to_owned(),
    }
}

/// The URLs a publish to this profile talks to, for the policy guard.
pub(crate) fn endpoints(
    kind: &str,
    target: &str,
    t: &toml::Table,
    root: &Path,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Result<Vec<String>> {
    let host_port = |scheme: &str, default_port: i64| {
        let port = t
            .get("port")
            .and_then(toml::Value::as_integer)
            .unwrap_or(default_port);
        format!(
            "{scheme}://{}:{port}/",
            s(t, "host").unwrap_or_else(|| "localhost".into())
        )
    };
    let url_or = |k: &str, fallback: &str| strip_userinfo(&s(t, k).unwrap_or(fallback.into()));
    Ok(match kind {
        "kafka" => kafka_profile_with(t, root, interp, env)?
            .brokers
            .split(',')
            .map(|b| format!("kafka://{}/", b.trim()))
            .collect(),
        // The URL the client calls (provider default included) and, for SQS, the queue's.
        "sqs" => [
            crate::messages::cloud_endpoint(kind, t),
            Some(target.to_owned()),
        ]
        .into_iter()
        .flatten()
        .map(|u| strip_userinfo(&u))
        .collect(),
        "sns" | "pubsub" | "servicebus" => crate::messages::cloud_endpoint(kind, t)
            .map(|u| vec![strip_userinfo(&u)])
            .unwrap_or_default(),
        "redis" => vec![url_or("url", "redis://127.0.0.1:6379")],
        "mqtt" => vec![host_port("mqtt", 1883)],
        "amqp" => vec![match s(t, "url") {
            Some(u) => strip_userinfo(&u),
            None => host_port("amqp", 5672),
        }],
        "nats" => match t.get("servers").and_then(toml::Value::as_array) {
            Some(a) => a
                .iter()
                .filter_map(|v| v.as_str())
                .map(|h| format!("nats://{h}/"))
                .collect(),
            None => vec![format!(
                "nats://{}/",
                s(t, "url").unwrap_or_else(|| "127.0.0.1:4222".into())
            )],
        },
        _ => vec![],
    })
}

/// Publish kinds supported, for error messages.
pub(crate) const KINDS: &str = "kafka, sqs, sns, redis, mqtt, amqp, nats, pubsub, servicebus";

/// The pool a publish takes its client from, and the key of this publish's settings.
pub(crate) struct Lease<'a> {
    /// Where finished clients wait for the next publish.
    pub pool: &'a MessagePool,
    /// Project and environment the clients belong to.
    pub scope: &'a str,
    /// This publish took a kept client instead of connecting.
    reused: std::sync::atomic::AtomicBool,
}

impl<'a> Lease<'a> {
    /// A lease over `pool` for clients of `scope`, for one publish.
    pub fn new(pool: &'a MessagePool, scope: &'a str) -> Self {
        Self {
            pool,
            scope,
            reused: Default::default(),
        }
    }

    /// A kept client for `key` (`pick` says whether it is the right type), else a new one
    /// from `connect`. The time spent is noted for the run result either way.
    async fn get<T>(
        &self,
        key: Option<&ClientKey>,
        pick: fn(Client) -> Option<T>,
        connect: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        if let Some(k) = key
            && let Some(c) = self.pool.take(k).await
        {
            // The key holds the kind, so the type always matches.
            if let Some(t) = pick(c) {
                self.reused
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                crate::timing::note(Duration::ZERO, true);
                return Ok(t);
            }
        }
        let start = Instant::now();
        self.pool.count_open();
        let t = connect.await?;
        crate::timing::note(start.elapsed(), false);
        Ok(t)
    }

    /// Hand a client back after a publish that worked (a failed one is dropped).
    async fn keep(&self, key: Option<ClientKey>, client: Client) {
        if let Some(k) = key {
            self.pool.put(k, client).await;
        }
    }

    fn key(&self, kind: &'static str, t: &toml::Table) -> ClientKey {
        ClientKey::new(self.scope, kind, t)
    }
}

/// Whether `e` looks like a dropped connection (as opposed to a refusal by the broker).
fn is_transport_error(e: &anyhow::Error) -> bool {
    let t = format!("{e:#}").to_ascii_lowercase();
    [
        "broken pipe",
        "connection reset",
        "connection closed",
        "closed",
        "transport",
        "eof",
        "timed out",
        "timeout",
        "not connected",
        "refused",
    ]
    .iter()
    .any(|w| t.contains(w))
}

/// Send one message; the result is the broker's receipt as JSON.
///
/// A publish that fails on a kept (reused) client is not retried: the failure may have
/// come after the broker accepted the message, and a second send would duplicate it. The
/// kept client is dropped, the next publish connects afresh, and the error says so.
#[allow(
    clippy::too_many_arguments,
    reason = "the interpolator and environment travel with the call"
)]
pub(crate) async fn publish(
    kind: &str,
    target: &str,
    t: &toml::Table,
    root: &Path,
    p: &Publish,
    guard: Option<&dyn SendGuard>,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
    lease: &Lease<'_>,
) -> Result<Value> {
    let out = publish_kind(kind, target, t, root, p, guard, interp, env, lease).await;
    match out {
        Err(e)
            if lease.reused.load(std::sync::atomic::Ordering::Relaxed)
                && is_transport_error(&e) =>
        {
            Err(e.context(
                "the connection was reused and had dropped; it was closed and the message was \
                 not sent again (it may or may not have been accepted): run it again",
            ))
        }
        other => other,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the interpolator and environment travel with the call"
)]
async fn publish_kind(
    kind: &str,
    target: &str,
    t: &toml::Table,
    root: &Path,
    p: &Publish,
    guard: Option<&dyn SendGuard>,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
    lease: &Lease<'_>,
) -> Result<Value> {
    if t.get("allow_publish").and_then(toml::Value::as_bool) == Some(false) {
        bail!(
            "publishing is not allowed on the `{kind}` profile (`allow_publish = false`); \
             remove that line to let tests publish"
        );
    }
    if let Some(g) = guard {
        for url in endpoints(kind, target, t, root, interp, env)? {
            g.check_op("publish", &url)
                .map_err(|e| anyhow!("publish refused by policy: {e}"))?;
        }
        // A Kafka profile with certificate checks off: `forbid_insecure_tls` (RIGEL-AUDIT-099).
        if kind == "kafka" && kafka_profile_with(t, root, interp, env)?.weakens_tls() {
            for url in endpoints(kind, target, t, root, interp, env)? {
                g.check_op("connect-insecure", &url)
                    .map_err(|e| anyhow!("publish refused by policy: {e}"))?;
            }
        }
    }
    match kind {
        "kafka" => kafka(target, t, root, p, interp, env, lease).await,
        "sqs" => {
            let client = sqs_client(t)?;
            let m = rigel_queues::sqs::SqsSend {
                body: p.text(),
                delay_seconds: p
                    .arg
                    .get("delaySeconds")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                group_id: p.opt_str("groupId"),
                dedup_id: p.opt_str("dedupId"),
                attributes: p.headers.clone(),
            };
            Ok(json!({"id": client.send(target, &m).await?}))
        }
        "sns" => {
            let (creds, region) = aws(t)?;
            let mut client = rigel_queues::sns::SnsClient::new(creds, &region)?;
            if let Some(e) = s(t, "endpoint") {
                client = client.endpoint(e);
            }
            let m = rigel_queues::sns::SnsPublish {
                topic_arn: target.to_owned(),
                message: p.text(),
                subject: p.opt_str("subject"),
                group_id: p.opt_str("groupId"),
                dedup_id: p.opt_str("dedupId"),
                attributes: p.headers.clone(),
            };
            Ok(json!({"id": client.publish(&m).await?}))
        }
        "redis" => {
            let key = Some(lease.key("redis", t));
            let client = lease
                .get(
                    key.as_ref(),
                    |c| match c {
                        Client::Redis(r) => Some(r),
                        _ => None,
                    },
                    async {
                        rigel_queues::redis_client::RedisClient::connect(&redis_config(t)?).await
                    },
                )
                .await?;
            let out: Result<Value> = async {
                match target.split_once(':') {
                    Some(("channel", name)) => {
                        let n = client.publish(name, &p.bytes()).await?;
                        Ok(json!({"receivers": n}))
                    }
                    other => {
                        let name = match other {
                            Some(("stream", n)) => n,
                            _ => target,
                        };
                        // An object becomes the entry's fields; anything else one `body` field.
                        let fields: Vec<(String, Vec<u8>)> = match &p.value {
                            Value::Object(m) => m
                                .iter()
                                .map(|(k, v)| {
                                    let b = match v {
                                        Value::String(x) => x.clone().into_bytes(),
                                        o => o.to_string().into_bytes(),
                                    };
                                    (k.clone(), b)
                                })
                                .collect(),
                            _ => vec![("body".to_owned(), p.bytes())],
                        };
                        let id = client.xadd(name, None, &fields, None).await?;
                        Ok(json!({"id": id}))
                    }
                }
            }
            .await;
            if out.is_ok() {
                lease.keep(key, Client::Redis(client)).await;
            }
            out
        }
        "mqtt" => {
            // A fixed client id is one session on the broker: a second connection with it
            // would kick the first, so such a client is never kept.
            let key = s(t, "client_id").is_none().then(|| lease.key("mqtt", t));
            let client = lease
                .get(
                    key.as_ref(),
                    |c| match c {
                        Client::Mqtt(m) => Some(m),
                        _ => None,
                    },
                    async {
                        Ok(rigel_messaging::mqtt::MqttClient::connect(&mqtt_config(t)?).await?)
                    },
                )
                .await?;
            let qos = p
                .arg
                .get("qos")
                .and_then(Value::as_u64)
                .and_then(|n| u8::try_from(n).ok())
                .unwrap_or(1);
            let retain = p
                .arg
                .get("retain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            client.publish(target, p.bytes(), qos, retain).await?;
            lease.keep(key, Client::Mqtt(client)).await;
            Ok(json!({"ok": true}))
        }
        "amqp" => {
            let key = Some(lease.key("amqp", t));
            let client = lease
                .get(
                    key.as_ref(),
                    |c| match c {
                        Client::Amqp(a) => Some(a),
                        _ => None,
                    },
                    async {
                        Ok(rigel_messaging::amqp::AmqpClient::connect(&amqp_config(t)?).await?)
                    },
                )
                .await?;
            let spec = rigel_messaging::amqp::AmqpPublish {
                exchange: p.opt_str("exchange").unwrap_or_default(),
                routing_key: target.to_owned(),
                persistent: true,
                content_type: p.content_type(),
                headers: p.headers.clone(),
                correlation_id: p.opt_str("correlationId"),
                message_id: p.opt_str("messageId"),
                ..Default::default()
            };
            client.publish(&spec, &p.bytes()).await?;
            lease.keep(key, Client::Amqp(client)).await;
            Ok(json!({"ok": true}))
        }
        "nats" => {
            let key = Some(lease.key("nats", t));
            let client = lease
                .get(
                    key.as_ref(),
                    |c| match c {
                        Client::Nats(n) => Some(n),
                        _ => None,
                    },
                    async {
                        Ok(rigel_messaging::nats::NatsClient::connect(&nats_config(t)?).await?)
                    },
                )
                .await?;
            client
                .publish(target, p.opt_str("reply").as_deref(), &p.headers, p.bytes())
                .await?;
            lease.keep(key, Client::Nats(client)).await;
            Ok(json!({"ok": true}))
        }
        "pubsub" => {
            use rigel_queues::pubsub::{PubSubAuth, PubSubClient, PubSubPublish};
            let project = s(t, "project").context("pubsub profile needs `project`")?;
            let auth = match secret(t, "token")? {
                Some(tok) => PubSubAuth::Bearer(tok),
                None => PubSubAuth::None,
            };
            let mut client = PubSubClient::new(&project, auth)?;
            if let Some(e) = s(t, "endpoint") {
                client = client.endpoint(e);
            }
            let m = PubSubPublish {
                data: p.bytes(),
                attributes: p.headers.clone(),
                ordering_key: p.opt_str("orderingKey"),
            };
            let ids = client.publish(target, &[m]).await?;
            Ok(json!({"id": ids.into_iter().next()}))
        }
        "servicebus" => {
            use rigel_queues::servicebus::{ServiceBusClient, ServiceBusConfig, ServiceBusSend};
            let cs = secret(t, "connection_string")?
                .context("servicebus profile needs `connection_string_env`")?;
            let mut cfg = ServiceBusConfig::from_connection_string(&cs)?;
            if let Some(e) = s(t, "endpoint") {
                cfg = cfg.with_endpoint(&e);
            }
            let client = ServiceBusClient::new(cfg)?;
            let m = ServiceBusSend {
                body: p.bytes(),
                content_type: p.content_type(),
                message_id: p.opt_str("messageId"),
                session_id: p.opt_str("sessionId"),
                label: p.opt_str("subject"),
                properties: p.headers.clone(),
            };
            client.send(target, &m).await?;
            Ok(json!({"ok": true}))
        }
        other => bail!("cannot publish to source kind `{other}` ({KINDS})"),
    }
}

/// The payload for Kafka: Schema Registry wire format when `schema` is given.
pub async fn kafka_value(
    t: &toml::Table,
    root: &Path,
    p: &Publish,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Result<Option<Vec<u8>>> {
    let Some(schema) = &p.schema else {
        return Ok(Some(p.bytes()).filter(|b| !b.is_empty()));
    };
    let cfg = kafka_profile_with(t, root, interp, env)?
        .registry
        .context("`schema` needs a [registry] section in the Kafka profile")?;
    let registry = rigel_stream::registry::SchemaRegistry::new(cfg)?;
    // A string value is parsed as JSON; the schema is what gives it a binary shape.
    let json: Value = match &p.value {
        Value::String(x) => serde_json::from_str(x).context("`value` is not valid JSON")?,
        v => v.clone(),
    };
    let message = schema.get("message").and_then(Value::as_str);
    let bytes = match (
        schema.get("id").and_then(Value::as_i64),
        schema.get("subject").and_then(Value::as_str),
    ) {
        (Some(id), _) => {
            let id = i32::try_from(id).context("schema id out of range")?;
            registry.encode_with_id(id, &json, message).await?
        }
        (None, Some(subject)) => registry.encode(subject, &json, message).await?,
        _ => bail!("`schema` needs a `subject` or an `id`"),
    };
    Ok(Some(bytes))
}

/// Build the Kafka produce request (separate so it can be unit tested).
pub fn kafka_spec(topic: &str, p: &Publish, value: Option<Vec<u8>>) -> rigel_stream::ProduceSpec {
    rigel_stream::ProduceSpec {
        destination: topic.to_owned(),
        key: p.key.as_ref().map(|k| k.clone().into_bytes()),
        value,
        headers: p
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into_bytes()))
            .collect(),
        partition: p.partition,
        count: 1,
    }
}

async fn kafka(
    topic: &str,
    t: &toml::Table,
    root: &Path,
    p: &Publish,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
    lease: &Lease<'_>,
) -> Result<Value> {
    use rigel_stream::StreamClient;
    let value = kafka_value(t, root, p, interp, env).await?;
    let spec = kafka_spec(topic, p, value);
    let built = rigel_stream::kafka::KafkaClient::with_trust(
        &kafka_profile_with(t, root, interp, env)?,
        // The engine runs these steps only for trusted workspaces, where weakened TLS is
        // honoured as it is for HTTP (`verify_tls = false`); token commands stay off.
        rigel_stream::config::ProfileTrust {
            allow_token_command: false,
            allow_insecure_properties: true,
        },
    )?;
    // The key is a hash of every librdkafka setting the profile resolved to.
    let key = Some(ClientKey::with_fingerprint(
        lease.scope,
        "kafka",
        built.fingerprint(),
    ));
    let client = lease
        .get(
            key.as_ref(),
            |c| match c {
                Client::Kafka(k) => Some(k),
                _ => None,
            },
            // `localhost` is tried on every address it resolves to, and a failure names them.
            built.settle_localhost(),
        )
        .await?;
    let summary = tokio::time::timeout(Duration::from_secs(30), client.produce(spec))
        .await
        .map_err(|_| anyhow!("kafka produce timed out"))??;
    lease.keep(key, Client::Kafka(client)).await;
    let r = summary
        .first
        .context("broker returned no delivery report")?;
    Ok(json!({"partition": r.partition, "offset": r.offset}))
}

/// Deliver to an in-process sink (`mem:<name>`), the test counterpart of a broker.
pub(crate) fn to_sink(
    sink: &tokio::sync::mpsc::Sender<Message>,
    name: &str,
    p: &Publish,
) -> Result<Value> {
    let mut m = Message::new(format!("mem:{name}"), p.bytes());
    m.key = p.key.clone();
    m.headers = p.headers.clone();
    sink.try_send(m)
        .map_err(|e| anyhow!("in-process sink `{name}` is not accepting messages: {e}"))?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    fn kafka_client() -> rigel_stream::kafka::KafkaClient {
        let p = rigel_stream::config::KafkaProfile {
            brokers: "127.0.0.1:1".into(),
            ..Default::default()
        };
        rigel_stream::kafka::KafkaClient::new(&p).unwrap()
    }

    #[tokio::test]
    async fn a_kept_client_is_taken_instead_of_connecting() {
        let pool = MessagePool::new();
        let lease = Lease::new(&pool, "p|dev");
        let key = ClientKey::with_fingerprint("p|dev", "kafka", 7);
        let pick: fn(Client) -> Option<rigel_stream::kafka::KafkaClient> = |c| match c {
            Client::Kafka(k) => Some(k),
            _ => None,
        };
        // Nothing kept: connects, and the connect is noted.
        let (first, note) =
            crate::timing::scoped(lease.get(Some(&key), pick, async { Ok(kafka_client()) })).await;
        let k = first.unwrap();
        assert!(!note.unwrap().reused);
        assert_eq!(pool.opened(), 1);
        lease.keep(Some(key.clone()), Client::Kafka(k)).await;
        // Kept: the connect future is never run.
        let (second, note) = crate::timing::scoped(lease.get(Some(&key), pick, async {
            Err(anyhow!("must not connect again"))
        }))
        .await;
        assert!(second.is_ok());
        assert!(note.unwrap().reused);
        assert_eq!((pool.opened(), pool.reused()), (1, 1));
    }

    #[tokio::test]
    async fn a_failed_publish_on_a_reused_client_is_not_retried_and_says_so() {
        let pool = MessagePool::new();
        let key = ClientKey::with_fingerprint("s", "kafka", 1);
        pool.put(key.clone(), Client::Kafka(kafka_client())).await;
        let lease = Lease::new(&pool, "s");
        let pick: fn(Client) -> Option<rigel_stream::kafka::KafkaClient> = |c| match c {
            Client::Kafka(k) => Some(k),
            _ => None,
        };
        let _ = lease
            .get(Some(&key), pick, async { Err(anyhow!("unused")) })
            .await
            .unwrap();
        assert!(lease.reused.load(std::sync::atomic::Ordering::Relaxed));
        assert!(is_transport_error(&anyhow!("Broken pipe (os error 32)")));
        assert!(!is_transport_error(&anyhow!(
            "WRONGTYPE Operation against a key"
        )));
    }

    #[tokio::test]
    async fn a_publish_without_a_key_never_keeps_its_client() {
        let pool = MessagePool::new();
        let lease = Lease::new(&pool, "s");
        lease.keep(None, Client::Kafka(kafka_client())).await;
        assert_eq!(pool.idle_count(), 0);
    }
}
