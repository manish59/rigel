//! Background work of the Kafka screen. Every call runs on the shared tokio
//! runtime (librdkafka blocking work is already on the blocking pool inside
//! the engine crate).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rigel_stream::config::{KafkaProfile, ProfileTrust};
use rigel_stream::kafka::{ClusterInfo, GroupLag, GroupSummary, KafkaClient, TopicInfo};
use rigel_stream::pipeline::Pipeline;
use rigel_stream::{Flow, ProduceSummary};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use super::model::{ConsumePlan, ProducePlan, line_from_record};
use crate::exec::runtime;
use crate::panels::protocols::model::{ConnState, Ev};

/// Build a client. Nothing connects until the first call. `trusted` allows a
/// profile's token command and weakened TLS settings (workspace trust).
pub fn client(profile: &KafkaProfile, trusted: bool) -> Result<Arc<KafkaClient>, String> {
    // The policy's host rules apply to the brokers, as to a send (RIGEL-AUDIT-080).
    let mut t = toml::Table::new();
    t.insert("brokers".into(), profile.brokers.clone().into());
    crate::panels::safety::connect::check("kafka", &rigel_hubs::endpoints::addresses("kafka", &t))?;
    let trust = ProfileTrust {
        allow_token_command: trusted,
        allow_insecure_properties: false,
    };
    KafkaClient::with_trust(profile, trust)
        .map(Arc::new)
        .map_err(|e| format!("{e:#}"))
}

/// Run `f` on the runtime, flattening errors to text.
pub fn run<T, F>(f: F) -> JoinHandle<Result<T, String>>
where
    T: Send + 'static,
    F: std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
{
    runtime().spawn(async move { f.await.map_err(|e| format!("{e:#}")) })
}

/// Brokers and topics.
pub fn cluster(c: Arc<KafkaClient>) -> JoinHandle<Result<ClusterInfo, String>> {
    run(async move { c.cluster().await })
}

/// One topic with partition offsets.
pub fn describe(c: Arc<KafkaClient>, topic: String) -> JoinHandle<Result<TopicInfo, String>> {
    run(async move { c.describe_topic(&topic).await })
}

/// Consumer groups.
pub fn groups(c: Arc<KafkaClient>) -> JoinHandle<Result<Vec<GroupSummary>, String>> {
    run(async move { c.groups().await })
}

/// Lag of one group.
pub fn lag(c: Arc<KafkaClient>, group: String) -> JoinHandle<Result<GroupLag, String>> {
    run(async move { c.group_lag(&group, &[]).await })
}

/// Produce, encoding with the registry when the plan names a subject.
pub fn produce(
    c: Arc<KafkaClient>,
    plan: ProducePlan,
) -> JoinHandle<Result<ProduceSummary, String>> {
    run(async move {
        let mut spec = plan.spec;
        if let (Some(subject), Some(json)) = (&plan.subject, &plan.json) {
            let reg = c.registry.clone().ok_or_else(|| {
                anyhow::anyhow!("set a Schema Registry URL to encode with a subject")
            })?;
            let schema = reg.latest_for_subject(subject).await?;
            if let Some(want) = plan.expect.filter(|w| *w != schema.format()) {
                anyhow::bail!(super::model::schema_mismatch(
                    subject,
                    schema.format(),
                    want
                ));
            }
            spec.value = Some(reg.encode(subject, json, None).await?);
        }
        let mut out = c.produce_specs(vec![spec]).await?;
        out.pop()
            .ok_or_else(|| anyhow::anyhow!("the broker returned no delivery report"))
    })
}

/// Start a live consume; records arrive as log lines. Setting `stop` ends it
/// within a fraction of a second, records or not, and closes the consumer (or
/// it ends when the duration passes).
pub fn start_consume(
    c: Arc<KafkaClient>,
    plan: ConsumePlan,
    ev: UnboundedSender<Ev>,
    stop: Arc<AtomicBool>,
) {
    runtime().spawn(async move {
        let _ = ev.send(Ev::State(ConnState::Connected));
        let tx = ev.clone();
        let cancel = stop.clone();
        let pipeline = Pipeline {
            registry: if plan.decode {
                c.registry.clone()
            } else {
                None
            },
            filter: plan.filter,
            limit: None,
            sink: Box::new(move |v| {
                if stop.load(Ordering::Relaxed) {
                    return Flow::Stop;
                }
                if tx.send(Ev::Line(line_from_record(&v))).is_err() {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            }),
        };
        match c
            .consume_until(plan.spec, pipeline.into_handler(), cancel.clone())
            .await
        {
            Ok(s) => {
                let note = format!(
                    "{} message(s){}",
                    s.received,
                    if s.timed_out {
                        ", duration reached"
                    } else if cancel.load(Ordering::Relaxed) {
                        ", stopped"
                    } else {
                        ""
                    }
                );
                let _ = ev.send(Ev::State(ConnState::Closed(note)));
            }
            Err(e) => {
                let _ = ev.send(Ev::State(ConnState::Failed(format!("{e:#}"))));
            }
        }
    });
}
