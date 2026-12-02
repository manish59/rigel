//! Background work of the Messaging screen: publishing, live subscriptions and
//! Redis commands. All of it runs on the shared tokio runtime.

use std::future::Future;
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
async fn receive_loop<F, Fut>(ev: &UnboundedSender<Ev>, mut next: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<Line>, String>>,
{
    loop {
        match next().await {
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

async fn queue_loop(ev: &UnboundedSender<Ev>, mut src: Box<dyn MessageSource>) {
    loop {
        match src.next_message().await {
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

async fn subscribe_inner(form: Form, ev: &UnboundedSender<Ev>) -> Result<(), String> {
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
            queue_loop(ev, Box::new(s)).await;
        }
        Source::Mqtt => {
            let r = form.mqtt_request()?;
            let c = MqttClient::connect(&r.config()).await.map_err(err)?;
            c.subscribe(&sub, r.qos).await.map_err(err)?;
            let _ = ev.send(Ev::State(ConnState::Connected));
            receive_loop(ev, || async {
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
            let s = c.consume(&r.consume_spec()).await.map_err(err)?;
            let _ = ev.send(Ev::State(ConnState::Connected));
            receive_loop(ev, || async {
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
            receive_loop(ev, || async {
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
                Box::new(BatchSource::new(consumer, Duration::from_secs(5))),
            )
            .await;
        }
        Source::Sns => return Err("SNS is publish only".into()),
    }
    Ok(())
}

/// Start a live subscription; lines arrive on `ev`. Aborting cancels it. Messages
/// are read without acknowledging or deleting them, so a queue keeps its data.
pub fn start_subscribe(form: Form, ev: UnboundedSender<Ev>) -> AbortHandle {
    runtime()
        .spawn(async move {
            if let Err(e) = subscribe_inner(form, &ev).await {
                let _ = ev.send(Ev::State(ConnState::Failed(e)));
            }
        })
        .abort_handle()
}
