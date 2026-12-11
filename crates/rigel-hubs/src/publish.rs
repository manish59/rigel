//! `pm.messages.publish`: send a message to Kafka, SQS, SNS, Redis, MQTT, AMQP, NATS,
//! Pub/Sub, Service Bus (or an in-process test sink).
//!
//! Publishing is a side effect, so it is refused when the profile sets
//! `allow_publish = false`, and every broker host goes through the run's policy guard
//! first. Only the source, never the payload, is written to the report timeline.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rigel_engine::single::SendGuard;
use rigel_queues::Message;
use serde_json::{Value, json};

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
        "sqs" => vec![strip_userinfo(
            &s(t, "endpoint").unwrap_or_else(|| target.to_owned()),
        )],
        "sns" => vec![url_or("endpoint", "https://sns.amazonaws.com/")],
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
        "pubsub" => vec![url_or("endpoint", "https://pubsub.googleapis.com/")],
        "servicebus" => vec![url_or("endpoint", "https://servicebus.windows.net/")],
        _ => vec![],
    })
}

/// Publish kinds supported, for error messages.
pub(crate) const KINDS: &str = "kafka, sqs, sns, redis, mqtt, amqp, nats, pubsub, servicebus";

/// Send one message; the result is the broker's receipt as JSON.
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
    }
    match kind {
        "kafka" => kafka(target, t, root, p, interp, env).await,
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
            let client =
                rigel_queues::redis_client::RedisClient::connect(&redis_config(t)?).await?;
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
        "mqtt" => {
            let client = rigel_messaging::mqtt::MqttClient::connect(&mqtt_config(t)?).await?;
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
            Ok(json!({"ok": true}))
        }
        "amqp" => {
            let client = rigel_messaging::amqp::AmqpClient::connect(&amqp_config(t)?).await?;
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
            Ok(json!({"ok": true}))
        }
        "nats" => {
            let client = rigel_messaging::nats::NatsClient::connect(&nats_config(t)?).await?;
            client
                .publish(target, p.opt_str("reply").as_deref(), &p.headers, p.bytes())
                .await?;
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
) -> Result<Value> {
    use rigel_stream::StreamClient;
    let value = kafka_value(t, root, p, interp, env).await?;
    let spec = kafka_spec(topic, p, value);
    let client = rigel_stream::kafka::KafkaClient::with_trust(
        &kafka_profile_with(t, root, interp, env)?,
        // The engine runs these steps only for trusted workspaces, where weakened TLS is
        // honoured as it is for HTTP (`verify_tls = false`); token commands stay off.
        rigel_stream::config::ProfileTrust {
            allow_token_command: false,
            allow_insecure_properties: true,
        },
    )?;
    let summary = tokio::time::timeout(Duration::from_secs(30), client.produce(spec))
        .await
        .map_err(|_| anyhow!("kafka produce timed out"))??;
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
