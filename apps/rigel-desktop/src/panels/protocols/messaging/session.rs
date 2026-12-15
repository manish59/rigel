//! Background work of the Messaging screen: publishing, live subscriptions, "Receive N"
//! on cloud queues and Redis commands. All of it runs on the shared tokio runtime.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rigel_messaging::amqp::AmqpClient;
use rigel_messaging::mqtt::MqttClient;
use rigel_messaging::nats::NatsClient;
use rigel_messaging::payload::{self, Received};
use rigel_queues::aws::{AwsCredentials, region_from_env};
use rigel_queues::pubsub::{PubSubAuth, PubSubClient, PubSubPublish, ServiceAccount};
use rigel_queues::redis_client::RedisClient;
use rigel_queues::servicebus::{ServiceBusClient, ServiceBusConfig, ServiceBusSend};
use rigel_queues::sns::{SnsClient, SnsPublish};
use rigel_queues::sqs::{SqsClient, SqsSend};
use rigel_queues::{Browsed, Message, MessageSource};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::AbortHandle;

use super::model::{Form, Source};
use crate::exec::runtime;
use crate::panels::protocols::model::{ConnState, Dir, Ev, Line};

fn err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

fn received_line(r: &Received) -> Line {
    let mut label = r.destination.clone();
    if let Some((_, q)) = r.info.iter().find(|(k, _)| k == "qos") {
        label = format!("{label} qos{q}");
    }
    match r.text() {
        Some(t) => Line::new(Dir::Received, label, t),
        None => Line::binary(Dir::Received, label, &r.payload),
    }
}

fn message_line(m: &Message) -> Line {
    let mut label = match &m.key {
        Some(k) => format!("{} [{k}]", m.source),
        None => m.source.clone(),
    };
    // How often the broker has handed the message out (SQS, Service Bus).
    if let Some(c) = m
        .header("ApproximateReceiveCount")
        .or_else(|| m.header("DeliveryCount"))
    {
        label = format!("{label} receive #{c}");
    }
    match std::str::from_utf8(&m.body) {
        Ok(t) => Line::new(Dir::Received, label, t),
        Err(_) => Line::binary(Dir::Received, label, &m.body),
    }
}

fn aws(form: &Form) -> Result<(AwsCredentials, String), String> {
    let region = Some(form.extra.trim().to_owned())
        .filter(|r| !r.is_empty())
        .or_else(region_from_env)
        .ok_or("Enter a region, e.g. us-east-1")?;
    let profile = Some(form.user.trim()).filter(|p| !p.is_empty());
    Ok((AwsCredentials::resolve(profile).map_err(err)?, region))
}

/// Every `host:port` the client for `form` dials (Kafka checks in its own client).
async fn form_addresses(form: &Form) -> Result<Vec<(String, u16)>, String> {
    let one = |kind: &str, key: &str, v: String| {
        let mut t = toml::Table::new();
        t.insert(key.to_owned(), v.into());
        rigel_hubs::endpoints::addresses(kind, &t)
    };
    Ok(match form.source {
        Source::Redis => one("redis", "url", form.redis_config()?.url),
        Source::Mqtt => {
            let r = form.mqtt_request()?;
            vec![(r.host.clone(), r.port)]
        }
        Source::Amqp => {
            let r = form.amqp_request()?;
            vec![(r.host.clone(), r.port)]
        }
        Source::Nats => form
            .nats_request()?
            .servers
            .into_iter()
            .flat_map(|s| one("nats", "url", s))
            .collect(),
        Source::Kafka => Vec::new(),
        // The cloud clients: the URL the built client calls, its default included
        // (RIGEL-AUDIT-080 review).
        Source::Sqs => {
            let (creds, region) = aws(form)?;
            let mut c = SqsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(form) {
                c = c.endpoint(e);
            }
            one("sqs", "endpoint", c.endpoint_url().to_owned())
        }
        Source::Sns => {
            let (creds, region) = aws(form)?;
            let mut c = SnsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(form) {
                c = c.endpoint(e);
            }
            one("sns", "endpoint", c.endpoint_url().to_owned())
        }
        Source::PubSub => one(
            "pubsub",
            "endpoint",
            pubsub(form)?.endpoint_url().to_owned(),
        ),
        Source::ServiceBus => {
            let mut cfg = ServiceBusConfig::from_connection_string(&form.secret).map_err(err)?;
            if let Some(e) = endpoint(form) {
                cfg = cfg.with_endpoint(&e);
            }
            one("servicebus", "endpoint", cfg.endpoint)
        }
    })
}

/// The policy's host rules before a connection opens, as for a send (RIGEL-AUDIT-080), and
/// its address rules on what the client dials (RIGEL-AUDIT-081; no `[hosts]` aliases here).
pub(crate) async fn check_form(form: &Form) -> Result<(), String> {
    let addrs = form_addresses(form).await?;
    // Certificate checks off, by the option or a Redis `rediss://...#insecure` address:
    // `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
    let redis_url = form.source == Source::Redis
        && form
            .redis_config()
            .is_ok_and(|c| c.skips_tls_verification());
    if form.insecure || redis_url {
        crate::panels::safety::connect::check_insecure(form.source.name(), &addrs)?;
    }
    crate::panels::safety::connect::check_resolved(form.source.name(), &addrs).await
}

fn endpoint(form: &Form) -> Option<String> {
    Some(form.addr.trim().to_owned()).filter(|a| !a.is_empty())
}

fn pubsub(form: &Form) -> Result<PubSubClient, String> {
    let key = match form.user.trim() {
        "" => None,
        f => Some(ServiceAccount::from_file(std::path::Path::new(f)).map_err(err)?),
    };
    let project = Some(form.extra.trim().to_owned())
        .filter(|p| !p.is_empty())
        .or_else(|| key.as_ref().and_then(|k| k.project_id.clone()))
        .ok_or("Enter a project id")?;
    let auth = if !form.secret.is_empty() {
        PubSubAuth::Bearer(form.secret.clone())
    } else if let Some(k) = key {
        PubSubAuth::ServiceAccount(k)
    } else if form.addr.trim().is_empty() {
        return Err("Enter a credentials file, an access token or an emulator endpoint".into());
    } else {
        PubSubAuth::None
    };
    let mut c = PubSubClient::new(&project, auth).map_err(err)?;
    if let Some(e) = endpoint(form) {
        let e = if e.contains("://") {
            e
        } else {
            format!("http://{e}")
        };
        c = c.endpoint(e);
    }
    Ok(c)
}

fn servicebus(form: &Form) -> Result<ServiceBusClient, String> {
    let mut cfg = ServiceBusConfig::from_connection_string(&form.secret).map_err(err)?;
    if let Some(e) = endpoint(form) {
        cfg = cfg.with_endpoint(&e);
    }
    ServiceBusClient::new(cfg).map_err(err)
}

/// Publish the form's payload once. Returns a one-line result.
pub async fn publish(form: Form) -> Result<String, String> {
    check_form(&form).await?;
    let bytes = payload::encode(&form.payload, form.format).map_err(err)?;
    let pairs = form.pairs()?;
    let n = bytes.len();
    let target = form.target.trim().to_owned();
    if target.is_empty() {
        return Err(format!(
            "Enter a {}",
            form.source.labels().target.to_lowercase()
        ));
    }
    match form.source {
        Source::Redis => {
            let c = RedisClient::connect(&form.redis_config()?)
                .await
                .map_err(err)?;
            let r = c.publish(&target, &bytes).await.map_err(err)?;
            Ok(format!(
                "published {n} bytes to {target}; {r} subscriber(s) received it"
            ))
        }
        Source::Mqtt => {
            let r = form.mqtt_request()?;
            let c = MqttClient::connect(&r.config()).await.map_err(err)?;
            let out = c.publish(&target, bytes, r.qos, false).await.map_err(err);
            c.disconnect().await;
            out?;
            Ok(format!("published {n} bytes to {target}"))
        }
        Source::Amqp => {
            let mut r = form.amqp_request()?;
            r.headers = pairs
                .into_iter()
                .map(|(name, value)| rigel_messaging::model::Pair { name, value })
                .collect();
            let c = AmqpClient::connect(&r.config()).await.map_err(err)?;
            let out = c.publish(&r.publish_spec(), &bytes).await.map_err(err);
            c.close().await;
            out?;
            Ok(format!(
                "published {n} bytes to exchange {:?} with key {:?}",
                r.exchange, r.routing_key
            ))
        }
        Source::Nats => {
            let r = form.nats_request()?;
            let c = NatsClient::connect(&r.config().await.map_err(err)?)
                .await
                .map_err(err)?;
            let out = c.publish(&target, None, &pairs, bytes).await.map_err(err);
            c.close().await;
            out?;
            Ok(format!("published {n} bytes to {target}"))
        }
        Source::Sqs => {
            let (creds, region) = aws(&form)?;
            let mut c = SqsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(&form) {
                c = c.endpoint(e);
            }
            let id = c
                .send(
                    &target,
                    &SqsSend {
                        body: String::from_utf8(bytes).map_err(|_| "SQS bodies must be text")?,
                        delay_seconds: None,
                        group_id: None,
                        dedup_id: None,
                        attributes: pairs,
                    },
                )
                .await
                .map_err(err)?;
            Ok(format!("sent message {id}"))
        }
        Source::Sns => {
            let (creds, region) = aws(&form)?;
            let mut c = SnsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(&form) {
                c = c.endpoint(e);
            }
            let id = c
                .publish(&SnsPublish {
                    topic_arn: target,
                    message: String::from_utf8(bytes).map_err(|_| "SNS messages must be text")?,
                    subject: None,
                    group_id: None,
                    dedup_id: None,
                    attributes: pairs,
                })
                .await
                .map_err(err)?;
            Ok(format!("published message {id}"))
        }
        Source::PubSub => {
            let c = pubsub(&form)?;
            let ids = c
                .publish(
                    &target,
                    &[PubSubPublish {
                        data: bytes,
                        attributes: pairs,
                        ordering_key: None,
                    }],
                )
                .await
                .map_err(err)?;
            Ok(format!("published {n} bytes, id {}", ids.join(", ")))
        }
        Source::Kafka => {
            let client = crate::panels::protocols::kafka::session::client(
                form.kafka_profile()?,
                form.trusted,
                &Default::default(),
            )
            .await?;
            let spec = rigel_stream::ProduceSpec {
                destination: target.clone(),
                key: None,
                value: Some(bytes),
                headers: pairs
                    .into_iter()
                    .map(|(k, v)| (k, v.into_bytes()))
                    .collect(),
                partition: None,
                count: 1,
            };
            client.produce_specs(vec![spec]).await.map_err(err)?;
            Ok(format!("published {n} bytes to {target}"))
        }
        Source::ServiceBus => {
            let c = servicebus(&form)?;
            c.send(
                &target,
                &ServiceBusSend {
                    body: bytes,
                    content_type: None,
                    message_id: None,
                    session_id: None,
                    label: None,
                    properties: pairs,
                },
            )
            .await
            .map_err(err)?;
            Ok(format!("sent {n} bytes to {target}"))
        }
    }
}

/// Connect with the form's settings and close again ("Test connection"). Sends nothing.
pub async fn test_connect(form: Form) -> Result<String, String> {
    check_form(&form).await?;
    let ok = |what: &str| Ok(format!("Connected to {what}"));
    match form.source {
        Source::Redis => {
            let cfg = form.redis_config()?;
            RedisClient::connect(&cfg).await.map_err(err)?;
            ok(&rigel_queues::redis_client::redact_url(&cfg.url))
        }
        Source::Mqtt => {
            let r = form.mqtt_request()?;
            let c = MqttClient::connect(&r.config()).await.map_err(err)?;
            c.disconnect().await;
            ok(&format!("{}:{}", r.host, r.port))
        }
        Source::Amqp => {
            let r = form.amqp_request()?;
            let c = AmqpClient::connect(&r.config()).await.map_err(err)?;
            c.close().await;
            ok(&format!("{}:{}", r.host, r.port))
        }
        Source::Nats => {
            let r = form.nats_request()?;
            let c = NatsClient::connect(&r.config().await.map_err(err)?)
                .await
                .map_err(err)?;
            c.close().await;
            ok("NATS")
        }
        Source::Kafka => {
            let client = crate::panels::protocols::kafka::session::client(
                form.kafka_profile()?,
                form.trusted,
                &Default::default(),
            )
            .await?;
            client.cluster().await.map_err(err)?;
            ok("Kafka")
        }
        other => Err(format!(
            "Test connection is not available for {}",
            other.name()
        )),
    }
}

/// Run one Redis command and return its reply as JSON.
pub async fn redis_command(form: Form, args: Vec<String>) -> Result<Value, String> {
    check_form(&form).await?;
    let c = RedisClient::connect(&form.redis_config()?)
        .await
        .map_err(err)?;
    c.command(&args).await.map_err(err)
}

/// Receive loop: `next` yields the next line, `Ok(None)` meaning "nothing yet".
/// Returns at once when `stop` is notified, even while `next` is waiting.
async fn receive_loop<F, Fut>(ev: &UnboundedSender<Ev>, stop: &Notify, mut next: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<Line>, String>>,
{
    loop {
        let got = tokio::select! {
            biased;
            () = stop.notified() => return,
            r = next() => r,
        };
        match got {
            Ok(Some(l)) => {
                if ev.send(Ev::Line(l)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                if ev.is_closed() {
                    return;
                }
            }
            Err(e) => {
                let _ = ev.send(Ev::State(ConnState::Failed(e)));
                return;
            }
        }
    }
}

async fn queue_loop(ev: &UnboundedSender<Ev>, stop: &Notify, mut src: Box<dyn MessageSource>) {
    loop {
        let got = tokio::select! {
            biased;
            () = stop.notified() => return,
            r = src.next_message() => r,
        };
        match got {
            Ok(Some(m)) => {
                if ev.send(Ev::Line(message_line(&m))).is_err() {
                    return;
                }
            }
            Ok(None) => {
                let _ = ev.send(Ev::State(ConnState::Closed("the source ended".into())));
                return;
            }
            Err(e) => {
                let _ = ev.send(Ev::State(ConnState::Failed(err(e))));
                return;
            }
        }
    }
}

/// Whether a broker error says the queue does not exist (AMQP 404 NOT_FOUND).
pub(crate) fn queue_missing(e: &str) -> bool {
    e.contains("NOT_FOUND") || e.contains("no queue")
}

/// The queue "Declare queue if missing" creates: the same as `pm.messages` in a run
/// (not durable, removed when the last consumer leaves).
pub(crate) fn declare_if_missing() -> rigel_messaging::amqp::QueueDeclare {
    rigel_messaging::amqp::QueueDeclare {
        durable: false,
        exclusive: false,
        auto_delete: true,
    }
}

async fn subscribe_inner(
    form: Form,
    ev: &UnboundedSender<Ev>,
    stop: &Notify,
) -> Result<(), String> {
    let sub = form.sub.trim().to_owned();
    if sub.is_empty() {
        return Err(format!(
            "Enter a {}",
            form.source.labels().sub.to_lowercase()
        ));
    }
    let wait = Duration::from_secs(1);
    match form.source {
        Source::Redis => {
            let c = RedisClient::connect(&form.redis_config()?)
                .await
                .map_err(err)?;
            let (ch, pat) = form.redis_subscriptions();
            let s = c.subscribe(&ch, &pat, 1024).await.map_err(err)?;
            let _ = ev.send(Ev::State(ConnState::Connected));
            queue_loop(ev, stop, Box::new(s)).await;
        }
        Source::Mqtt => {
            let r = form.mqtt_request()?;
            let c = MqttClient::connect(&r.config()).await.map_err(err)?;
            c.subscribe(&sub, r.qos).await.map_err(err)?;
            let _ = ev.send(Ev::State(ConnState::Connected));
            receive_loop(ev, stop, || async {
                c.recv(wait)
                    .await
                    .map(|m| m.as_ref().map(received_line))
                    .map_err(err)
            })
            .await;
            c.disconnect().await;
        }
        Source::Amqp => {
            let r = form.amqp_request()?;
            let mut c = AmqpClient::connect(&r.config()).await.map_err(err)?;
            // Watching a queue must not consume it: deliveries are never acked.
            let spec = r.peek_spec();
            let s = match c.consume(&spec).await {
                Ok(s) => s,
                // Opt-in: create the queue only when the broker says it is missing (the
                // failed consume closed the channel, so connect again).
                Err(e) if form.declare && queue_missing(&e.to_string()) => {
                    c.close().await;
                    c = AmqpClient::connect(&r.config()).await.map_err(err)?;
                    let spec = rigel_messaging::amqp::AmqpConsume {
                        declare: Some(declare_if_missing()),
                        ..spec
                    };
                    c.consume(&spec).await.map_err(err)?
                }
                Err(e) => return Err(err(e)),
            };
            let _ = ev.send(Ev::State(ConnState::Connected));
            receive_loop(ev, stop, || async {
                s.recv(wait)
                    .await
                    .map(|m| m.as_ref().map(received_line))
                    .map_err(err)
            })
            .await;
            drop(s);
            c.close().await;
        }
        Source::Nats => {
            let r = form.nats_request()?;
            let c = NatsClient::connect(&r.config().await.map_err(err)?)
                .await
                .map_err(err)?;
            let s = c.subscribe(&sub, None).await.map_err(err)?;
            let _ = ev.send(Ev::State(ConnState::Connected));
            receive_loop(ev, stop, || async {
                s.recv(wait)
                    .await
                    .map(|m| m.as_ref().map(received_line))
                    .map_err(err)
            })
            .await;
            drop(s);
            c.close().await;
        }
        Source::Kafka => {
            let client = crate::panels::protocols::kafka::session::client(
                form.kafka_profile()?,
                form.trusted,
                &Default::default(),
            )
            .await?;
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tx = ev.clone();
            let pipeline = rigel_stream::pipeline::Pipeline {
                registry: None,
                filter: Default::default(),
                limit: None,
                sink: Box::new(move |v| {
                    if tx
                        .send(Ev::Line(
                            crate::panels::protocols::kafka::model::line_from_record(&v),
                        ))
                        .is_err()
                    {
                        rigel_stream::Flow::Stop
                    } else {
                        rigel_stream::Flow::Continue
                    }
                }),
            };
            let spec = rigel_stream::ConsumeSpec {
                destination: sub,
                // From just before now: a record produced right after Wait is found even if the partitions
                // are assigned a moment later.
                start: rigel_stream::StartPosition::Timestamp(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
                        // A little before now: the broker's and this machine's clocks differ.
                        .saturating_sub(2_000),
                ),
                partitions: None,
                group: None,
                commit: false,
                stop_at_end: false,
                max_duration: Some(Duration::from_secs(86_400)),
            };
            let _ = ev.send(Ev::State(ConnState::Connected));
            let flag = cancel.clone();
            let watcher = async {
                stop.notified().await;
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            };
            let work = client.consume_until(spec, pipeline.into_handler(), cancel);
            tokio::select! {
                r = work => { r.map_err(err)?; }
                () = watcher => {}
            }
        }
        // Every read of a cloud queue hides the message and raises its receive count, so a
        // watch loop would push messages to the dead-letter queue: use `receive_n`.
        Source::Sqs | Source::PubSub | Source::ServiceBus => {
            return Err(format!(
                "{} is not watched; use Receive to read messages and release them",
                form.source.name()
            ));
        }
        Source::Sns => return Err("SNS is publish only".into()),
    }
    Ok(())
}

/// How long one receive call of a "Receive N" waits on the server.
const RECEIVE_WAIT: Duration = Duration::from_secs(2);

/// "Receive N" on a cloud queue: read up to `n` messages, then release them all at once
/// (SQS visibility 0, Service Bus abandon, Pub/Sub ack deadline 0). Never deletes.
pub async fn receive_n(form: Form, n: u32) -> Result<Browsed, String> {
    check_form(&form).await?;
    let sub = form.sub.trim().to_owned();
    if sub.is_empty() {
        return Err(format!(
            "Enter a {}",
            form.source.labels().sub.to_lowercase()
        ));
    }
    match form.source {
        Source::Sqs => {
            let (creds, region) = aws(&form)?;
            let mut c = SqsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(&form) {
                c = c.endpoint(e);
            }
            c.receive_n(&sub, n, RECEIVE_WAIT).await.map_err(err)
        }
        Source::PubSub => pubsub(&form)?
            .receive_n(&sub, n, RECEIVE_WAIT)
            .await
            .map_err(err),
        Source::ServiceBus => servicebus(&form)?
            .receive_n(&sub, n, RECEIVE_WAIT)
            .await
            .map_err(err),
        other => Err(format!("Receive is for cloud queues, not {}", other.name())),
    }
}

/// Run `receive_n` on its own thread: some cloud client futures are not `Send`.
pub fn receive_job(form: Form, n: u32) -> tokio::task::JoinHandle<Result<Browsed, String>> {
    runtime().spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(err)?
            .block_on(receive_n(form, n))
    })
}

/// Log lines for a finished "Receive N": one per message, then a summary that says
/// whether the messages went back to the queue, and any error.
pub fn browse_lines(source: Source, from: &str, b: &Browsed) -> Vec<Line> {
    let mut out: Vec<Line> = b.messages.iter().map(message_line).collect();
    let n = b.messages.len();
    let how = match source {
        Source::ServiceBus => "abandoned",
        _ => "released",
    };
    if let Some(e) = &b.receive_error {
        out.push(Line::error(format!("receive stopped early: {e}")));
    }
    if n == 0 {
        out.push(Line::info(format!("no messages waiting on {from}")));
    } else if let Some(e) = &b.release_error {
        out.push(Line::error(format!(
            "received {n} message(s) but could not release them all: {e}. They stay hidden from the app until their visibility timeout or lock expires."
        )));
    } else {
        out.push(Line::info(format!(
            "received {n} message(s) from {from}; all {how} back to the queue, nothing deleted"
        )));
    }
    out
}

/// A running subscription.
pub struct Subscription {
    stop: Arc<Notify>,
    task: AbortHandle,
}

/// How long a stop waits for a clean disconnect before dropping the connection.
pub const STOP_GRACE: Duration = Duration::from_secs(1);

impl Subscription {
    /// End the subscription: the receive loop returns at once and the client
    /// disconnects cleanly (unsubscribe, close); if that hangs, the task is aborted
    /// after [`STOP_GRACE`], which drops the connection.
    pub fn stop(self) {
        self.stop.notify_one();
        let task = self.task;
        runtime().spawn(async move {
            tokio::time::sleep(STOP_GRACE).await;
            task.abort();
        });
    }
}

/// Start a live subscription; lines arrive on `ev`. Messages are read without
/// acknowledging or deleting them, so a queue keeps its data. Cloud queues
/// (SQS, Pub/Sub, Service Bus) are refused: they use [`receive_n`].
pub fn start_subscribe(form: Form, ev: UnboundedSender<Ev>) -> Subscription {
    let stop = Arc::new(Notify::new());
    let s2 = stop.clone();
    let task = runtime()
        .spawn(async move {
            // Cloud queues are never watched (`subscribe_inner` refuses them without
            // connecting), so only sources that connect need the host check first.
            let cloud = matches!(
                form.source,
                Source::Sqs | Source::Sns | Source::PubSub | Source::ServiceBus
            );
            let checked = if cloud {
                Ok(())
            } else {
                check_form(&form).await
            };
            if let Err(e) = match checked {
                Ok(()) => subscribe_inner(form, &ev, &s2).await,
                Err(e) => Err(e),
            } {
                let _ = ev.send(Ev::State(ConnState::Failed(e)));
            }
        })
        .abort_handle();
    Subscription { stop, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The cloud clients' real hosts are checked: the Service Bus namespace in the
    /// connection string and Pub/Sub's default host (review of RIGEL-AUDIT-080).
    #[tokio::test]
    async fn cloud_forms_check_the_host_the_client_calls() {
        let mut f = Form::new(Source::ServiceBus);
        f.secret = "Endpoint=sb://evil.example/;SharedAccessKeyName=a;SharedAccessKey=b".into();
        let a = form_addresses(&f).await.unwrap();
        assert!(a.iter().any(|(h, _)| h == "evil.example"), "{a:?}");
        let mut f = Form::new(Source::PubSub);
        f.extra = "p".into();
        f.secret = "token".into();
        let a = form_addresses(&f).await.unwrap();
        assert_eq!(a, vec![("pubsub.googleapis.com".to_owned(), 443)]);
    }

    /// RIGEL-AUDIT-099: a broker window with certificate checks off is refused by
    /// `forbid_insecure_tls` before it connects; with checks on that rule does not refuse.
    #[tokio::test]
    async fn insecure_broker_windows_follow_forbid_insecure_tls() {
        let _ws =
            crate::panels::safety::connect::tests::address_rules("forbid_insecure_tls = true\n");
        for source in [Source::Mqtt, Source::Amqp, Source::Nats, Source::Redis] {
            let mut f = Form::new(source);
            f.addr = "127.0.0.1:1".into();
            f.tls = true;
            f.insecure = true;
            let e = check_form(&f).await.expect_err("insecure allowed");
            assert!(e.contains("verify_tls = false is forbidden"), "{e}");
            f.insecure = false;
            if let Err(e) = check_form(&f).await {
                assert!(!e.contains("refused by policy"), "checked TLS refused: {e}");
            }
        }
        // A Redis `rediss://...#insecure` address turns checks off without the option.
        let mut f = Form::new(Source::Redis);
        f.addr = "rediss://127.0.0.1:1/#insecure".into();
        let e = check_form(&f).await.expect_err("#insecure allowed");
        assert!(e.contains("verify_tls = false is forbidden"), "{e}");
    }

    #[test]
    fn receive_loop_returns_promptly_when_stopped_while_idle() {
        runtime().block_on(async {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let stop = Arc::new(Notify::new());
            let s2 = stop.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                s2.notify_one();
            });
            let started = Instant::now();
            // An idle source: every wait runs its full 30 s.
            receive_loop(&tx, &stop, || async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(None)
            })
            .await;
            assert!(started.elapsed() < Duration::from_secs(1));
        });
    }

    use rigel_testkit::http::{HttpServer, Resp};
    use serde_json::json;

    /// A Pub/Sub emulator with two waiting messages on `s1`: the first pull gets them,
    /// later pulls get nothing.
    fn fake_pubsub() -> HttpServer {
        let pulls = std::sync::atomic::AtomicUsize::new(0);
        HttpServer::start(move |r| match r.path.as_str() {
            "/v1/projects/p/subscriptions/s1:pull" => {
                if pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Resp::json(&json!({"receivedMessages": [
                        {"ackId": "A1", "message": {"data": "b25l", "messageId": "1"}},
                        {"ackId": "A2", "message": {"data": "dHdv", "messageId": "2"}}
                    ]}))
                } else {
                    Resp::json(&json!({}))
                }
            }
            "/v1/projects/p/subscriptions/s1:modifyAckDeadline" => Resp::json(&json!({})),
            _ => Resp::status(404),
        })
    }

    fn pubsub_form(server: &HttpServer) -> Form {
        let mut f = Form::new(Source::PubSub);
        f.addr = server.url();
        f.extra = "p".into();
        f.sub = "s1".into();
        f
    }

    #[test]
    fn pubsub_receive_n_releases_with_deadline_zero_and_never_acks() {
        let server = fake_pubsub();
        let b = runtime()
            .block_on(receive_job(pubsub_form(&server), 10))
            .unwrap()
            .unwrap();
        let bodies: Vec<_> = b.messages.iter().map(|m| m.text().into_owned()).collect();
        assert_eq!(bodies, ["one", "two"]);
        let rel = server.requests_to("/v1/projects/p/subscriptions/s1:modifyAckDeadline");
        assert_eq!(rel.len(), 1);
        let body: Value = serde_json::from_slice(&rel[0].body).unwrap();
        assert_eq!(
            body,
            json!({"ackIds": ["A1", "A2"], "ackDeadlineSeconds": 0})
        );
        assert!(
            server
                .requests()
                .iter()
                .all(|r| !r.path.ends_with(":acknowledge")),
            "a receive never acknowledges"
        );
        let lines = browse_lines(Source::PubSub, "s1", &b);
        assert_eq!(lines.len(), 3);
        assert!(lines[2].body.contains("released"), "{}", lines[2].body);
    }

    #[test]
    fn servicebus_receive_n_abandons_and_never_completes() {
        let heads = std::sync::atomic::AtomicUsize::new(0);
        let server = HttpServer::start(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/q/messages/head") => {
                if heads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Resp::status(201)
                        .header(
                            "BrokerProperties",
                            r#"{"MessageId":"m1","LockToken":"L1","DeliveryCount":3}"#,
                        )
                        .body("hello")
                } else {
                    Resp::status(204)
                }
            }
            ("PUT", "/q/messages/m1/L1") => Resp::status(200),
            _ => Resp::status(404),
        });
        let mut f = Form::new(Source::ServiceBus);
        f.secret = "Endpoint=sb://x/;SharedAccessKeyName=k;SharedAccessKey=s".into();
        f.addr = server.url();
        f.sub = "q".into();
        let b = runtime().block_on(receive_job(f, 5)).unwrap().unwrap();
        assert_eq!(b.messages.len(), 1);
        assert!(b.release_error.is_none(), "{:?}", b.release_error);
        let methods: Vec<_> = server.requests().iter().map(|r| r.method.clone()).collect();
        assert!(
            methods.contains(&"PUT".to_owned()),
            "abandoned: {methods:?}"
        );
        assert!(!methods.contains(&"DELETE".to_owned()), "never completed");
        let lines = browse_lines(Source::ServiceBus, "q", &b);
        assert!(lines[0].label.contains("receive #3"), "{}", lines[0].label);
        assert!(lines[1].body.contains("abandoned"), "{}", lines[1].body);
    }

    #[test]
    fn a_failed_release_is_reported_as_an_error() {
        let b = Browsed {
            messages: vec![Message::new("q", "x")],
            release_error: Some("SQS could not release m1: expired".into()),
            receive_error: None,
        };
        let lines = browse_lines(Source::Sqs, "q", &b);
        let last = lines.last().unwrap();
        assert_eq!(last.dir, Dir::Error);
        assert!(last.body.contains("could not release") && last.body.contains("expired"));
        let empty = browse_lines(Source::Sqs, "q", &Browsed::default());
        assert!(empty[0].body.contains("no messages"), "{}", empty[0].body);
    }

    #[test]
    fn cloud_queues_are_never_watched() {
        for src in [Source::Sqs, Source::PubSub, Source::ServiceBus] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut f = Form::new(src);
            f.sub = "q".into();
            let _s = start_subscribe(f, tx);
            let ev = runtime().block_on(rx.recv()).unwrap();
            assert!(
                matches!(&ev, Ev::State(ConnState::Failed(e)) if e.contains("use Receive")),
                "{src:?}"
            );
        }
    }

    #[test]
    fn queue_loop_returns_promptly_when_stopped_while_idle() {
        runtime().block_on(async {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let stop = Notify::new();
            // A stop sent before the loop starts is not lost.
            stop.notify_one();
            let started = Instant::now();
            // An idle source: its sender stays open, nothing is ever sent.
            let (_keep, idle) = tokio::sync::mpsc::channel::<Message>(1);
            queue_loop(&tx, &stop, Box::new(idle)).await;
            assert!(started.elapsed() < Duration::from_secs(1));
        });
    }
}
