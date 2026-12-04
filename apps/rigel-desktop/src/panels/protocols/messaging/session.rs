//! Background work of the Messaging screen: publishing, live subscriptions and
//! Redis commands. All of it runs on the shared tokio runtime.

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
use rigel_queues::{BatchSource, Message, MessageSource};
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
    let label = match &m.key {
        Some(k) => format!("{} [{k}]", m.source),
        None => m.source.clone(),
    };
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
        other => Err(format!(
            "Test connection is not available for {}",
            other.name()
        )),
    }
}

/// Run `publish` on its own thread: some cloud client futures are not `Send`.
pub fn publish_job(form: Form) -> tokio::task::JoinHandle<Result<String, String>> {
    runtime().spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(err)?
            .block_on(publish(form))
    })
}

/// Run one Redis command and return its reply as JSON.
pub async fn redis_command(form: Form, args: Vec<String>) -> Result<Value, String> {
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
            let c = AmqpClient::connect(&r.config()).await.map_err(err)?;
            // Watching a queue must not consume it: deliveries are never acked.
            let s = c.consume(&r.peek_spec()).await.map_err(err)?;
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
        Source::Sqs => {
            let (creds, region) = aws(&form)?;
            let mut c = SqsClient::new(creds, &region).map_err(err)?;
            if let Some(e) = endpoint(&form) {
                c = c.endpoint(e);
            }
            let mut consumer = c.consumer(&sub);
            consumer.delete = false;
            let _ = ev.send(Ev::State(ConnState::Connected));
            queue_loop(
                ev,
                stop,
                Box::new(BatchSource::new(consumer, Duration::from_secs(5))),
            )
            .await;
        }
        Source::PubSub => {
            let c = pubsub(&form)?;
            let mut consumer = c.consumer(&sub);
            consumer.ack = false;
            let _ = ev.send(Ev::State(ConnState::Connected));
            queue_loop(
                ev,
                stop,
                Box::new(BatchSource::new(consumer, Duration::from_secs(5))),
            )
            .await;
        }
        Source::ServiceBus => {
            let c = servicebus(&form)?;
            let mut consumer = c.consumer(&sub);
            consumer.complete = false;
            let _ = ev.send(Ev::State(ConnState::Connected));
            queue_loop(
                ev,
                stop,
                Box::new(BatchSource::new(consumer, Duration::from_secs(5))),
            )
            .await;
        }
        Source::Sns => return Err("SNS is publish only".into()),
    }
    Ok(())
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
/// acknowledging or deleting them, so a queue keeps its data.
pub fn start_subscribe(form: Form, ev: UnboundedSender<Ev>) -> Subscription {
    let stop = Arc::new(Notify::new());
    let s2 = stop.clone();
    let task = runtime()
        .spawn(async move {
            if let Err(e) = subscribe_inner(form, &ev, &s2).await {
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
