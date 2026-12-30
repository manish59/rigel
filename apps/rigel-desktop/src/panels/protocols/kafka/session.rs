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

/// Build a client for `profile` dialing its bootstrap servers through the environment's
/// `[hosts]` `aliases`. Nothing connects until the first call. `trusted` allows a profile's
/// token command and weakened TLS settings (workspace trust).
pub async fn client(
    mut profile: KafkaProfile,
    trusted: bool,
    aliases: &rigel_model::hosts::HostAliases,
) -> Result<Arc<KafkaClient>, String> {
    let brokers = |list: &str| {
        let mut t = toml::Table::new();
        t.insert("brokers".into(), list.to_owned().into());
        rigel_hubs::endpoints::addresses("kafka", &t)
    };
    let configured = brokers(&profile.brokers);
    profile.brokers = aliases.map_list(&profile.brokers).0;
    let dialed = brokers(&profile.brokers);
    // The policy's host rules apply to the configured brokers, before aliases, as in the
    // hubs (RIGEL-AUDIT-080), and its address rules to what is dialed after them
    // (RIGEL-AUDIT-081).
    crate::panels::safety::connect::check("kafka", &configured)?;
    crate::panels::safety::connect::check_dialed("kafka", &configured, dialed, aliases).await?;
    let trust = ProfileTrust {
        allow_token_command: trusted,
        allow_insecure_properties: false,
    };
    let client = KafkaClient::with_trust(&profile, trust).map_err(|e| format!("{e:#}"))?;
    // `localhost` is tried on every address it resolves to, and a failure names them.
    client
        .settle_localhost()
        .await
        .map(Arc::new)
        .map_err(|e| format!("{e:#}"))
}

/// Build the client (policy checks first, off the UI thread) and read brokers and topics.
pub fn connect(
    profile: KafkaProfile,
    trusted: bool,
    aliases: rigel_model::hosts::HostAliases,
) -> JoinHandle<Result<(Arc<KafkaClient>, ClusterInfo), String>> {
    runtime().spawn(async move {
        let c = client(profile, trusted, &aliases).await?;
        let info = c.cluster().await.map_err(|e| format!("{e:#}"))?;
        Ok((c, info))
    })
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

#[cfg(test)]
mod tests {
    /// RIGEL-AUDIT-081: the Kafka window dials its bootstrap servers after the environment's
    /// `[hosts]` aliases; an alias to a private address is refused under a
    /// `no_private_networks` rule for the broker's name. The alias points at 127.0.0.1
    /// port 1, so nothing outside this machine is dialed.
    #[tokio::test(flavor = "multi_thread")]
    async fn aliased_brokers_follow_the_address_rules() {
        use crate::panels::safety::connect::tests::{NO_PRIVATE_EXAMPLE, address_rules};
        let _ws = address_rules(NO_PRIVATE_EXAMPLE);
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("broker.example".to_owned(), "127.0.0.1".parse().unwrap());
        let aliases = rigel_model::hosts::HostAliases::new(&hosts);
        let t: toml::Table = "brokers = \"broker.example:1\"\n".parse().unwrap();
        let profile = rigel_stream::config::KafkaProfile::from_table(&t).unwrap();
        let e = match super::client(profile, true, &aliases).await {
            Err(e) => e,
            Ok(_) => panic!("built a client for an aliased private broker"),
        };
        assert!(e.contains("broker.example:1 refused by policy"), "{e}");
    }

    /// Host-name rules judge the configured brokers, before `[hosts]` aliases, like the hubs:
    /// an alias must not turn a denied name into an address the rule does not name.
    #[tokio::test]
    async fn name_rules_judge_the_configured_brokers() {
        use crate::panels::safety::connect::tests::address_rules;
        let _ws = address_rules("deny_hosts = [\"broker.example\"]\n");
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("broker.example".to_owned(), "127.0.0.1".parse().unwrap());
        let aliases = rigel_model::hosts::HostAliases::new(&hosts);
        let t: toml::Table = "brokers = \"broker.example:1\"\n".parse().unwrap();
        let profile = rigel_stream::config::KafkaProfile::from_table(&t).unwrap();
        let e = match super::client(profile, true, &aliases).await {
            Err(e) => e,
            Ok(_) => panic!("an alias got a denied broker name past the policy"),
        };
        assert!(e.contains("broker.example"), "{e}");
    }
}
