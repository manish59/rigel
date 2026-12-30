//! Kafka client built on `rdkafka` (librdkafka).
//!
//! Blocking librdkafka calls (metadata, watermarks, polling) run on Tokio's
//! blocking pool so async threads are never stalled.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::ffi::{CStr, CString, c_char};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rdkafka::ClientContext;
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, ResourceSpecifier, TopicReplication};
use rdkafka::client::OAuthToken;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer, ConsumerContext};
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::message::{Header, Headers, Message, OwnedHeaders};
use rdkafka::producer::{DeliveryFuture, FutureProducer, FutureRecord};
use rdkafka::topic_partition_list::{Offset, TopicPartitionList};
use serde::Serialize;

use crate::config::{KafkaProfile, ProfileTrust, TokenProvider};
use crate::registry::SchemaRegistry;
use crate::{
    ConsumeSpec, ConsumeSummary, Destination, Flow, MessageHandler, ProduceReport, ProduceSpec,
    ProduceSummary, ReadUntil, StartPosition, StreamClient, StreamMessage,
};

const META_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest a consume waits in one librdkafka call before checking for a stop request.
pub const CANCEL_TICK: Duration = Duration::from_millis(200);

/// librdkafka client context; supplies OAUTHBEARER tokens (including AWS MSK IAM).
#[derive(Clone, Default)]
pub struct KafkaCtx {
    tokens: Option<Arc<dyn TokenProvider>>,
    /// Set once librdkafka has asked for (and received) a token.
    token_served: Arc<AtomicBool>,
    /// A broker address librdkafka failed to resolve (see [`rigel_model::hosts::UnresolvableHost`]).
    unresolved: Arc<std::sync::Mutex<Option<rigel_model::hosts::UnresolvableHost>>>,
    /// Error reasons already printed (librdkafka repeats them on every reconnect).
    seen: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl KafkaCtx {
    fn new(tokens: Option<Arc<dyn TokenProvider>>) -> Self {
        Self {
            tokens,
            token_served: Arc::default(),
            unresolved: Arc::default(),
            seen: Arc::default(),
        }
    }

    /// Turn `e` into the typed "can't find that host" error when librdkafka reported a name
    /// it could not resolve while this client was running.
    fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        let found = self
            .unresolved
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        // Only a transport failure or a timeout is a consequence of the unresolved name;
        // an auth, topic or protocol error keeps its own message.
        let text = format!("{e:#}").to_ascii_lowercase();
        let transport = [
            "timed out",
            "timeout",
            "transport",
            "all brokers down",
            "no brokers",
            "resolve",
        ]
        .iter()
        .any(|w| text.contains(w));
        match found {
            Some(u) if transport => anyhow::Error::new(u),
            _ => e,
        }
    }
}

impl ClientContext for KafkaCtx {
    const ENABLE_REFRESH_OAUTH_TOKEN: bool = true;

    fn error(&self, error: KafkaError, reason: &str) {
        if let Some(u) = rigel_model::hosts::UnresolvableHost::from_kafka_text(reason) {
            *self.unresolved.lock().unwrap_or_else(|p| p.into_inner()) = Some(u);
        }
        // The default implementation logs; keep that visible on stderr.
        let first = self
            .seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(format!("{error}: {reason}"));
        if first {
            eprintln!("librdkafka: {error}: {reason}");
        }
    }

    fn generate_oauth_token(&self, _cfg: Option<&str>) -> Result<OAuthToken, Box<dyn Error>> {
        let p = self
            .tokens
            .as_ref()
            .ok_or("no OAuth token provider configured")?;
        let t = p.token().map_err(|e| format!("{e:#}"))?;
        self.token_served.store(true, Ordering::Release);
        Ok(OAuthToken {
            token: t.token,
            principal_name: t.principal,
            lifetime_ms: t.expires_at_ms,
        })
    }
}

impl ConsumerContext for KafkaCtx {}

/// A broker in the cluster.
#[derive(Debug, Clone, Serialize)]
pub struct BrokerInfo {
    /// Broker id.
    pub id: i32,
    /// Host name.
    pub host: String,
    /// Port.
    pub port: i32,
}

/// One topic in a cluster listing.
#[derive(Debug, Clone, Serialize)]
pub struct TopicSummary {
    /// Name.
    pub name: String,
    /// Partition count.
    pub partitions: usize,
    /// Replication factor of the first partition.
    pub replicas: usize,
}

/// Brokers and topics.
#[derive(Debug, Clone, Serialize)]
pub struct ClusterInfo {
    /// Cluster id when the broker reports one.
    pub cluster_id: Option<String>,
    /// Brokers.
    pub brokers: Vec<BrokerInfo>,
    /// Topics sorted by name.
    pub topics: Vec<TopicSummary>,
}

/// A partition's placement and offsets.
#[derive(Debug, Clone, Serialize)]
pub struct PartitionInfo {
    /// Partition id.
    pub id: i32,
    /// Leader broker id.
    pub leader: i32,
    /// Replica broker ids.
    pub replicas: Vec<i32>,
    /// In-sync replica broker ids.
    pub isr: Vec<i32>,
    /// Earliest offset.
    pub low: i64,
    /// Next offset to be written.
    pub high: i64,
}

/// Detailed topic description.
#[derive(Debug, Clone, Serialize)]
pub struct TopicInfo {
    /// Name.
    pub name: String,
    /// Partitions.
    pub partitions: Vec<PartitionInfo>,
    /// Topic configuration (sensitive values omitted).
    pub configs: BTreeMap<String, String>,
}

/// A topic to create.
#[derive(Debug, Clone)]
pub struct NewTopicSpec {
    /// Name.
    pub name: String,
    /// Partition count.
    pub partitions: i32,
    /// Replication factor.
    pub replication: i32,
    /// Topic configs, e.g. `retention.ms`.
    pub configs: Vec<(String, String)>,
}

/// A consumer group.
#[derive(Debug, Clone, Serialize)]
pub struct GroupSummary {
    /// Group id.
    pub name: String,
    /// State, e.g. `Stable`.
    pub state: String,
    /// Protocol type, usually `consumer`.
    pub protocol_type: String,
    /// Member count.
    pub members: usize,
}

/// Lag of one partition.
#[derive(Debug, Clone, Serialize)]
pub struct PartitionLag {
    /// Topic.
    pub topic: String,
    /// Partition.
    pub partition: i32,
    /// Committed offset (`None` when the group never committed here).
    pub committed: Option<i64>,
    /// Log end offset.
    pub end: i64,
    /// `end - committed` (or `end - low` when nothing is committed).
    pub lag: i64,
}

/// Lag report for a group.
#[derive(Debug, Clone, Serialize)]
pub struct GroupLag {
    /// Group id.
    pub group: String,
    /// State.
    pub state: String,
    /// Per-partition lag.
    pub partitions: Vec<PartitionLag>,
    /// Sum of lag.
    pub total_lag: i64,
}

/// Kafka client for one cluster.
pub struct KafkaClient {
    cfg: ClientConfig,
    ctx: KafkaCtx,
    /// The producer later produces reuse (see [`KafkaClient::produce_specs`]).
    producer: std::sync::Mutex<Option<Arc<SharedProducer>>>,
    /// Hash of the Schema Registry settings (credentials included).
    registry_fp: u64,
    /// What probing `localhost` found when no address answered; added to a failure.
    diagnostic: Option<String>,
    /// Schema Registry configured on the profile, if any.
    pub registry: Option<Arc<SchemaRegistry>>,
}

impl KafkaClient {
    /// Builds a client from a profile. Nothing connects until the first call.
    pub fn new(profile: &KafkaProfile) -> Result<Self> {
        Self::with_trust(profile, ProfileTrust::default())
    }

    /// Like [`Self::new`], granting the profile the permissions in `trust`.
    pub fn with_trust(profile: &KafkaProfile, trust: ProfileTrust) -> Result<Self> {
        let (cfg, tokens) = profile.to_client_config_with(trust)?;
        let registry_fp =
            match &profile.registry {
                Some(r) => crate::config::hash_of(&[
                    &serde_json::to_string(r).context("hashing the registry")?
                ]),
                None => 0,
            };
        let registry = match &profile.registry {
            Some(r) if !r.url.is_empty() => Some(Arc::new(SchemaRegistry::new(r.clone())?)),
            _ => None,
        };
        Ok(Self {
            cfg,
            ctx: KafkaCtx::new(tokens),
            producer: std::sync::Mutex::default(),
            registry_fp,
            diagnostic: None,
            registry,
        })
    }

    /// A hash of every librdkafka setting the client was built with (credentials included),
    /// so a caller can tell whether two clients would behave alike. Only the hash leaves.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut all: Vec<(&String, &String)> = self.cfg.config_map().iter().collect();
        all.sort();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        all.hash(&mut h);
        self.registry_fp.hash(&mut h);
        self.ctx
            .tokens
            .as_ref()
            .map(|t| t.fingerprint())
            .hash(&mut h);
        h.finish()
    }

    /// Reach `localhost` brokers by an address that answers: every address the name
    /// resolves to is tried, and when only one IP family answers librdkafka is told to use
    /// just that one (`broker.address.family`), so a Docker port bound on IPv4 is not lost to
    /// a refused `::1` (only when every bootstrap entry is `localhost`). When no address
    /// answers, nothing fails here: the diagnostic naming each address and why it failed is
    /// added to the error if the call fails later. Hosts not written as `localhost`, and a family the profile already set, are
    /// left alone.
    pub async fn settle_localhost(mut self) -> Result<Self> {
        let Some(list) = self.cfg.get("bootstrap.servers").map(str::to_owned) else {
            return Ok(self);
        };
        let decided = tokio::task::spawn_blocking(move || {
            crate::localhost::settle(&list, crate::localhost::PER_ADDRESS)
        })
        .await
        .context("probing localhost panicked")?;
        match decided {
            crate::localhost::Settled::Keep => {}
            crate::localhost::Settled::Family(f) => {
                if self.cfg.get("broker.address.family").is_none() {
                    self.cfg.set("broker.address.family", f);
                }
            }
            // Not fatal: the broker may come up, or answer on an address the probe missed.
            // librdkafka retries as before, and a failure gets this text added.
            crate::localhost::Settled::Unreachable(why) => self.diagnostic = Some(why),
        }
        Ok(self)
    }

    /// Reach the brokers named in `bootstrap.servers` through this environment's host aliases
    /// (`kafka = "127.0.0.1"`). Only the bootstrap list is rewritten: librdkafka 0.38 has no
    /// hook for the addresses brokers announce in metadata, so a broker that announces a name
    /// this computer cannot resolve fails with [`rigel_model::hosts::UnresolvableHost`], and
    /// the UI offers the system hosts line instead.
    pub fn with_host_aliases(mut self, aliases: &rigel_model::hosts::HostAliases) -> Self {
        if let Some(list) = self.cfg.get("bootstrap.servers") {
            let (mapped, changed) = aliases.map_list(list);
            if changed {
                self.cfg.set("bootstrap.servers", mapped);
            }
        }
        self
    }

    /// A context with its own "token served" flag (one per librdkafka client).
    fn fresh_ctx(&self) -> KafkaCtx {
        KafkaCtx::new(self.ctx.tokens.clone())
    }

    fn consumer_config(&self, group: &str) -> ClientConfig {
        let mut c = self.cfg.clone();
        // PartitionEOF lets `--until-end` finish on transactional topics, where the last
        // offset is a commit marker that is never delivered to the application.
        c.set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("enable.partition.eof", "true")
            .set("auto.offset.reset", "earliest");
        c
    }

    fn consumer(&self, group: &str) -> Result<BaseConsumer<KafkaCtx>> {
        self.consumer_config(group)
            .create_with_context(self.fresh_ctx())
            .context("creating Kafka consumer")
    }

    fn scratch_group() -> String {
        format!("rigel-{}", uuid::Uuid::new_v4())
    }

    /// Runs `f` with a throwaway consumer on the blocking pool.
    async fn blocking<T: Send + 'static>(
        &self,
        group: Option<String>,
        f: impl FnOnce(&BaseConsumer<KafkaCtx>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let consumer = self.consumer(&group.unwrap_or_else(Self::scratch_group))?;
        let ctx = consumer.context().clone();
        tokio::task::spawn_blocking(move || {
            prime_oauth(&consumer);
            f(&consumer)
        })
        .await
        .context("blocking task panicked")?
        .map_err(|e| self.with_diagnostic(ctx.explain(e)))
    }

    /// Brokers and topics.
    pub async fn cluster(&self) -> Result<ClusterInfo> {
        self.blocking(None, |c| {
            let md = c
                .fetch_metadata(None, META_TIMEOUT)
                .context("fetching metadata")?;
            let mut topics: Vec<TopicSummary> = md
                .topics()
                .iter()
                .map(|t| TopicSummary {
                    name: t.name().to_string(),
                    partitions: t.partitions().len(),
                    replicas: t.partitions().first().map_or(0, |p| p.replicas().len()),
                })
                .collect();
            topics.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(ClusterInfo {
                cluster_id: c.client().fetch_cluster_id(META_TIMEOUT),
                brokers: md
                    .brokers()
                    .iter()
                    .map(|b| BrokerInfo {
                        id: b.id(),
                        host: b.host().to_string(),
                        port: b.port(),
                    })
                    .collect(),
                topics,
            })
        })
        .await
    }

    /// Partitions, offsets and configs of one topic.
    pub async fn describe_topic(&self, topic: &str) -> Result<TopicInfo> {
        let name = topic.to_string();
        let mut info = self
            .blocking(None, {
                let name = name.clone();
                move |c| {
                    let md = c
                        .fetch_metadata(Some(&name), META_TIMEOUT)
                        .context("fetching metadata")?;
                    let t = md
                        .topics()
                        .iter()
                        .find(|t| t.name() == name)
                        .ok_or_else(|| anyhow!("topic {name} not found"))?;
                    if let Some(e) = t.error() {
                        bail!("topic {name}: {}", RDKafkaErrorCode::from(e));
                    }
                    let mut partitions = Vec::new();
                    for p in t.partitions() {
                        let (low, high) = c
                            .fetch_watermarks(&name, p.id(), META_TIMEOUT)
                            .with_context(|| format!("watermarks for {name}/{}", p.id()))?;
                        partitions.push(PartitionInfo {
                            id: p.id(),
                            leader: p.leader(),
                            replicas: p.replicas().to_vec(),
                            isr: p.isr().to_vec(),
                            low,
                            high,
                        });
                    }
                    partitions.sort_by_key(|p| p.id);
                    Ok(TopicInfo {
                        name,
                        partitions,
                        configs: BTreeMap::new(),
                    })
                }
            })
            .await?;
        let admin = self.admin()?;
        let res = admin
            .describe_configs(
                &[ResourceSpecifier::Topic(&name)],
                &AdminOptions::new().request_timeout(Some(META_TIMEOUT)),
            )
            .await;
        drop_blocking(admin).await;
        let res = res.context("describing topic configs")?;
        if let Some(Ok(r)) = res.into_iter().next() {
            for e in r.entries {
                if !e.is_sensitive
                    && let Some(v) = e.value
                {
                    info.configs.insert(e.name, v);
                }
            }
        }
        Ok(info)
    }

    /// Every non-sensitive config entry of a topic with its source, without reading partitions.
    pub async fn topic_configs(
        &self,
        topic: &str,
    ) -> Result<Vec<crate::insight::TopicConfigEntry>> {
        let admin = self.admin()?;
        let ctx = admin.inner().context().clone();
        let res = admin
            .describe_configs(
                &[ResourceSpecifier::Topic(topic)],
                &AdminOptions::new().request_timeout(Some(META_TIMEOUT)),
            )
            .await;
        drop_blocking(admin).await;
        let r = res
            .context("describing topic configs")
            .and_then(|res| one_resource(topic, res))
            .map_err(|e| self.with_diagnostic(ctx.explain(e)))?;
        let mut out: Vec<_> = r
            .entries
            .into_iter()
            .filter(|e| !e.is_sensitive)
            .filter_map(|e| {
                Some(crate::insight::TopicConfigEntry {
                    source: crate::insight::source_label(&format!("{:?}", e.source)),
                    value: e.value?,
                    name: e.name,
                    is_default: e.is_default,
                    read_only: e.is_read_only,
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Retention and cleanup settings of a topic.
    pub async fn topic_retention(&self, topic: &str) -> Result<crate::insight::Retention> {
        let map: BTreeMap<String, String> = self
            .topic_configs(topic)
            .await?
            .into_iter()
            .map(|e| (e.name, e.value))
            .collect();
        Ok(crate::insight::Retention::from_configs(&map))
    }

    fn admin(&self) -> Result<AdminClient<KafkaCtx>> {
        let admin: AdminClient<KafkaCtx> = self
            .cfg
            .create_with_context(self.fresh_ctx())
            .context("creating Kafka admin client")?;
        set_admin_token(&admin)?;
        Ok(admin)
    }

    /// Creates a topic.
    pub async fn create_topic(&self, spec: &NewTopicSpec) -> Result<()> {
        let mut nt = NewTopic::new(
            &spec.name,
            spec.partitions,
            TopicReplication::Fixed(spec.replication),
        );
        for (k, v) in &spec.configs {
            nt = nt.set(k, v);
        }
        let admin = self.admin()?;
        let res = admin
            .create_topics(
                &[nt],
                &AdminOptions::new().request_timeout(Some(Duration::from_secs(30))),
            )
            .await;
        drop_blocking(admin).await;
        let res = res.context("create topic request")?;
        for r in res {
            r.map_err(|(t, e)| anyhow!("creating {t}: {e}"))?;
        }
        Ok(())
    }

    /// Deletes a topic (destructive).
    pub async fn delete_topic(&self, name: &str) -> Result<()> {
        let admin = self.admin()?;
        let res = admin
            .delete_topics(
                &[name],
                &AdminOptions::new().request_timeout(Some(Duration::from_secs(30))),
            )
            .await;
        drop_blocking(admin).await;
        let res = res.context("delete topic request")?;
        for r in res {
            r.map_err(|(t, e)| anyhow!("deleting {t}: {e}"))?;
        }
        Ok(())
    }

    /// Lists consumer groups.
    pub async fn groups(&self) -> Result<Vec<GroupSummary>> {
        self.blocking(None, |c| {
            let gl = c
                .fetch_group_list(None, META_TIMEOUT)
                .context("listing groups")?;
            let mut v: Vec<GroupSummary> = gl
                .groups()
                .iter()
                .map(|g| GroupSummary {
                    name: g.name().to_string(),
                    state: g.state().to_string(),
                    protocol_type: g.protocol_type().to_string(),
                    members: g.members().len(),
                })
                .collect();
            v.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(v)
        })
        .await
    }

    /// Per-partition lag for `group` (restricted to `topics` when given; naming a topic
    /// the cluster does not have is an error).
    pub async fn group_lag(&self, group: &str, topics: &[String]) -> Result<GroupLag> {
        let g = group.to_string();
        let topics = topics.to_vec();
        self.blocking(Some(group.to_string()), move |c| {
            let state = c
                .fetch_group_list(Some(&g), META_TIMEOUT)
                .ok()
                .and_then(|l| l.groups().first().map(|x| x.state().to_string()))
                .unwrap_or_default();
            let md = c
                .fetch_metadata(None, META_TIMEOUT)
                .context("fetching metadata")?;
            if let Some(t) = topics
                .iter()
                .find(|x| !md.topics().iter().any(|t| t.name() == x.as_str()))
            {
                bail!("topic {t} not found");
            }
            let mut tpl = TopicPartitionList::new();
            for t in md.topics() {
                if (topics.is_empty() && t.name().starts_with("__"))
                    || (!topics.is_empty() && !topics.iter().any(|x| x == t.name()))
                {
                    continue;
                }
                for p in t.partitions() {
                    tpl.add_partition(t.name(), p.id());
                }
            }
            let committed = c
                .committed_offsets(tpl, META_TIMEOUT)
                .context("fetching committed offsets")?;
            let mut partitions = Vec::new();
            for e in committed.elements() {
                let off = match e.offset() {
                    Offset::Offset(o) => Some(o),
                    _ => None,
                };
                // Without an explicit topic filter, skip partitions the group never touched.
                if off.is_none() && topics.is_empty() {
                    continue;
                }
                let (low, high) = c
                    .fetch_watermarks(e.topic(), e.partition(), META_TIMEOUT)
                    .with_context(|| format!("watermarks for {}/{}", e.topic(), e.partition()))?;
                partitions.push(PartitionLag {
                    topic: e.topic().to_string(),
                    partition: e.partition(),
                    committed: off,
                    end: high,
                    lag: (high - off.unwrap_or(low)).max(0),
                });
            }
            partitions.sort_by(|a, b| (&a.topic, a.partition).cmp(&(&b.topic, b.partition)));
            let total_lag = partitions.iter().map(|p| p.lag).sum();
            Ok(GroupLag {
                group: g,
                state,
                partitions,
                total_lag,
            })
        })
        .await
    }
}

impl StreamClient for KafkaClient {
    async fn list_destinations(&self) -> Result<Vec<Destination>> {
        Ok(self
            .cluster()
            .await?
            .topics
            .into_iter()
            .map(|t| Destination {
                name: t.name,
                partitions: t.partitions,
            })
            .collect())
    }

    async fn consume(&self, spec: ConsumeSpec, handler: MessageHandler) -> Result<ConsumeSummary> {
        self.consume_until(spec, handler, Arc::new(AtomicBool::new(false)))
            .await
    }

    async fn consume_bounded(
        &self,
        spec: ConsumeSpec,
        until: Option<ReadUntil>,
        handler: MessageHandler,
    ) -> Result<ConsumeSummary> {
        self.consume_bounded_until(spec, until, handler, Arc::new(AtomicBool::new(false)))
            .await
    }

    async fn produce(&self, spec: ProduceSpec) -> Result<ProduceSummary> {
        self.produce_specs(vec![spec])
            .await?
            .pop()
            .context("producer returned no summary")
    }
}

impl KafkaClient {
    /// Like [`StreamClient::consume`], but also ends once `cancel` is set: within about
    /// [`CANCEL_TICK`] even when no records arrive, and the consumer is closed before this
    /// returns. A cancelled run returns the summary so far.
    pub async fn consume_until(
        &self,
        spec: ConsumeSpec,
        handler: MessageHandler,
        cancel: Arc<AtomicBool>,
    ) -> Result<ConsumeSummary> {
        self.consume_bounded_until(spec, None, handler, cancel)
            .await
    }

    /// [`Self::consume_until`] that also stops each partition at `until`. Messages past
    /// it are not handed to `handler`.
    pub async fn consume_bounded_until(
        &self,
        spec: ConsumeSpec,
        until: Option<ReadUntil>,
        handler: MessageHandler,
        cancel: Arc<AtomicBool>,
    ) -> Result<ConsumeSummary> {
        let group = match (&spec.group, spec.commit) {
            (Some(g), _) => g.clone(),
            (None, true) => bail!("committing offsets requires a consumer group"),
            (None, false) => Self::scratch_group(),
        };
        let consumer = self.consumer(&group)?;
        let ctx = consumer.context().clone();
        // Dropping this future (an aborted task, a cancelled wait) must stop the poll loop,
        // otherwise the blocking thread polls forever and the process cannot exit.
        let _guard = CancelOnDrop(cancel.clone());
        tokio::task::spawn_blocking(move || {
            prime_oauth(&consumer);
            let out = consume_blocking(&consumer, &spec, until, handler, &cancel);
            // Close (leave the group, drop broker connections) before reporting the end.
            drop(consumer);
            out
        })
        .await
        .context("consume task panicked")?
        .map_err(|e| self.with_diagnostic(ctx.explain(e)))
    }

    /// Produces several specs through one producer connection; one summary per spec.
    ///
    /// The producer (and with it the broker connections and metadata) is kept for the next
    /// call on this client and dropped when this client is, or when a call fails. A client
    /// with an OAUTHBEARER token provider makes a new producer per call: its tokens are
    /// served from the producer's own poll loop and are short lived.
    pub async fn produce_specs(&self, specs: Vec<ProduceSpec>) -> Result<Vec<ProduceSummary>> {
        let shared = self.producer()?;
        // A produce that is cancelled (its future dropped) leaves messages queued in the
        // kept producer: drop the producer, as a per-call producer was dropped before.
        let mut guard = DropKept {
            slot: &self.producer,
            armed: true,
        };
        let out = match shared.producer.as_ref() {
            Some(p) => produce_on(p, specs)
                .await
                .map_err(|e| shared.ctx.explain(e))
                .map_err(|e| self.with_diagnostic(e)),
            None => Err(anyhow!("the Kafka producer was closed")),
        };
        guard.armed = out.is_err() || self.ctx.tokens.is_some();
        out
    }

    /// `e` with the localhost diagnostic added, when probing found one.
    fn with_diagnostic(&self, e: anyhow::Error) -> anyhow::Error {
        match &self.diagnostic {
            Some(d) => e.context(d.clone()),
            None => e,
        }
    }

    /// The kept producer, created on first use.
    fn producer(&self) -> Result<Arc<SharedProducer>> {
        let mut slot = self.producer.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(p) = slot.as_ref() {
            return Ok(p.clone());
        }
        let mut cfg = self.cfg.clone();
        cfg.set("message.timeout.ms", "30000");
        let ctx = self.fresh_ctx();
        let producer: FutureProducer<KafkaCtx> = cfg
            .create_with_context(ctx.clone())
            .context("creating Kafka producer")?;
        let shared = Arc::new(SharedProducer {
            producer: Some(producer),
            ctx,
        });
        *slot = Some(shared.clone());
        Ok(shared)
    }
}

/// Drops the client's kept producer when dropped while armed (a failed or cancelled call).
struct DropKept<'a> {
    slot: &'a std::sync::Mutex<Option<Arc<SharedProducer>>>,
    armed: bool,
}

impl Drop for DropKept<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        }
    }
}

/// A producer shared by the calls of one client. Dropping a producer flushes and joins
/// librdkafka threads, so the last owner hands it to the blocking pool.
struct SharedProducer {
    producer: Option<FutureProducer<KafkaCtx>>,
    ctx: KafkaCtx,
}

impl Drop for SharedProducer {
    fn drop(&mut self) {
        let Some(p) = self.producer.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(move || drop(p));
            }
            Err(_) => drop(p),
        }
    }
}

/// Drops `v` on the blocking pool (librdkafka destructors block).
async fn drop_blocking<T: Send + 'static>(v: T) {
    let _ = tokio::task::spawn_blocking(move || drop(v)).await;
}

/// Polls an OAUTHBEARER consumer until librdkafka has been handed a token.
/// librdkafka serves the token-refresh callback only from `poll()`, so metadata and
/// watermark calls made first would wait for a token that nobody provides.
fn prime_oauth(c: &BaseConsumer<KafkaCtx>) {
    let ctx = c.context();
    if ctx.tokens.is_none() {
        return;
    }
    let end = Instant::now() + Duration::from_secs(5);
    while !ctx.token_served.load(Ordering::Acquire) && Instant::now() < end {
        let _ = c.poll(Duration::from_millis(20));
    }
}

/// Hands an OAUTHBEARER token to an admin client up front.
///
/// The admin client's poll thread only serves the admin result queue. librdkafka's
/// token-refresh event lands on the main queue, which nobody polls, so without this the
/// admin client would wait for a token forever. Admin calls are short-lived, so one
/// token set here covers them.
fn set_admin_token(admin: &AdminClient<KafkaCtx>) -> Result<()> {
    let client = admin.inner();
    let ctx = client.context();
    let Some(p) = ctx.tokens.as_ref() else {
        return Ok(());
    };
    let t = p
        .token()
        .context("getting OAuth token for the admin client")?;
    let token = CString::new(t.token).context("OAuth token contains a NUL byte")?;
    let principal = CString::new(t.principal).context("OAuth principal contains a NUL byte")?;
    let mut err = [0 as c_char; 512];
    // SAFETY: the client pointer is valid for the lifetime of `admin`; the strings are
    // NUL-terminated and outlive the call; librdkafka copies them; `err` has the length passed.
    let code = unsafe {
        rdkafka::bindings::rd_kafka_oauthbearer_set_token(
            client.native_ptr(),
            token.as_ptr(),
            t.expires_at_ms,
            principal.as_ptr(),
            std::ptr::null_mut(),
            0,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if code != rdkafka::types::RDKafkaRespErr::RD_KAFKA_RESP_ERR_NO_ERROR {
        // SAFETY: librdkafka NUL-terminates the buffer it fills.
        let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy();
        bail!("librdkafka rejected the OAuth token: {msg}");
    }
    ctx.token_served.store(true, Ordering::Release);
    Ok(())
}

/// The result for the one resource a describe asked about, keeping the broker's error.
fn one_resource<T>(topic: &str, results: Vec<Result<T, RDKafkaErrorCode>>) -> Result<T> {
    match results.into_iter().next() {
        Some(Ok(r)) => Ok(r),
        Some(Err(e)) => Err(anyhow!("describing configs of topic {topic}: {e}")),
        None => Err(crate::insight::no_config(topic)),
    }
}

/// The offset a by-timestamp lookup gave for one partition; `high` when no message is that
/// late, an error when the broker reported one.
fn offset_for_time(found: Option<(Offset, Result<(), KafkaError>)>, high: i64) -> Result<i64> {
    let Some((offset, status)) = found else {
        return Ok(high);
    };
    status?;
    Ok(match offset {
        Offset::Offset(o) => o,
        _ => high,
    })
}

/// What to do with one polled message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step {
    /// Hand it to the handler.
    deliver: bool,
    /// Its partition is done: pause it.
    finished: bool,
}

/// Which partitions still have something to read, and where each one stops.
struct ReadPlan {
    /// Partitions being read.
    open: HashSet<i32>,
    /// Exclusive end offset of the partitions that have one.
    ends: HashMap<i32, i64>,
    stop_at_end: bool,
    until: Option<ReadUntil>,
    /// Messages in a row far past a timestamp bound, per partition.
    late: HashMap<i32, u32>,
}

impl ReadPlan {
    /// `partitions` holds `(id, start offset, high watermark)`. One whose start has
    /// already reached its end is left out, so it is never assigned.
    fn new(partitions: &[(i32, i64, i64)], stop_at_end: bool, until: Option<ReadUntil>) -> Self {
        let mut open = HashSet::new();
        let mut ends = HashMap::new();
        for &(p, start, high) in partitions {
            let wanted = match until {
                Some(ReadUntil::Offset(last)) => Some(last.saturating_add(1)),
                _ => None,
            };
            let end = match (stop_at_end.then_some(high), wanted) {
                (Some(h), Some(w)) => Some(h.min(w)),
                (h, w) => h.or(w),
            };
            if let Some(e) = end {
                if start >= e {
                    continue;
                }
                ends.insert(p, e);
            }
            open.insert(p);
        }
        Self {
            open,
            ends,
            stop_at_end,
            until,
            late: HashMap::new(),
        }
    }

    fn done(&self) -> bool {
        self.open.is_empty()
    }

    fn message(&mut self, partition: i32, offset: i64, timestamp: Option<i64>) -> Step {
        let mut step = Step {
            deliver: false,
            finished: false,
        };
        if !self.open.contains(&partition) {
            return step;
        }
        let end = self.ends.get(&partition).copied();
        // At or past the end: the offsets in between were compacted or never delivered.
        if end.is_some_and(|e| offset >= e) {
            step.finished = self.open.remove(&partition);
            return step;
        }
        step.deliver = true;
        let mut over = end.is_some_and(|e| offset.saturating_add(1) >= e);
        if let Some(ReadUntil::Timestamp(to)) = self.until {
            step.deliver = timestamp.is_none_or(|t| t <= to);
            let late = self.late.entry(partition).or_default();
            if timestamp.is_some_and(|t| t > to.saturating_add(ReadUntil::TIME_SKEW_MS)) {
                *late += 1;
                over |= *late >= ReadUntil::PAST_END_RUN;
            } else {
                *late = 0;
            }
        }
        if over {
            step.finished = self.open.remove(&partition);
        }
        step
    }

    /// A partition-EOF event; true when the partition is done.
    fn eof(&mut self, partition: i32) -> bool {
        self.stop_at_end && self.open.remove(&partition)
    }
}

/// Stops fetching a finished partition.
fn pause(consumer: &BaseConsumer<KafkaCtx>, topic: &str, partition: i32) -> Result<()> {
    let mut tpl = TopicPartitionList::new();
    tpl.add_partition(topic, partition);
    consumer.pause(&tpl).context("pausing a finished partition")
}

async fn produce_on(
    producer: &FutureProducer<KafkaCtx>,
    specs: Vec<ProduceSpec>,
) -> Result<Vec<ProduceSummary>> {
    let mut all = Vec::with_capacity(specs.len());
    for spec in specs {
        let count = spec.count.max(1);
        let mut summary = ProduceSummary::default();
        let mut pending: VecDeque<DeliveryFuture> = VecDeque::new();
        for _ in 0..count {
            loop {
                let mut rec: FutureRecord<'_, [u8], [u8]> = FutureRecord::to(&spec.destination);
                if let Some(k) = &spec.key {
                    rec = rec.key(k.as_slice());
                }
                if let Some(v) = &spec.value {
                    rec = rec.payload(v.as_slice());
                }
                if let Some(p) = spec.partition {
                    rec = rec.partition(p);
                }
                if !spec.headers.is_empty() {
                    let mut h = OwnedHeaders::new_with_capacity(spec.headers.len());
                    for (n, v) in &spec.headers {
                        h = h.insert(Header {
                            key: n,
                            value: Some(v.as_slice()),
                        });
                    }
                    rec = rec.headers(h);
                }
                match producer.send_result(rec) {
                    Ok(f) => {
                        pending.push_back(f);
                        break;
                    }
                    Err((KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull), _)) => {
                        // Local queue is full: wait for the oldest delivery, then retry.
                        match pending.pop_front() {
                            Some(f) => summary.record(finish(f).await?),
                            None => tokio::time::sleep(Duration::from_millis(5)).await,
                        }
                    }
                    Err((e, _)) => return Err(anyhow!(e).context("producing message")),
                }
            }
        }
        for f in pending {
            summary.record(finish(f).await?);
        }
        all.push(summary);
    }
    Ok(all)
}

async fn finish(f: DeliveryFuture) -> Result<ProduceReport> {
    match f.await.context("producer shut down before delivery")? {
        Ok(d) => Ok(ProduceReport {
            partition: d.partition,
            offset: d.offset,
        }),
        Err((e, _)) => Err(anyhow!(e).context("delivery failed")),
    }
}

/// Sets the flag when dropped.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Fetches topic metadata in short slices so a stop request is honoured while the
/// broker is slow or unreachable. `Ok(None)` means cancelled.
fn metadata_until(
    consumer: &BaseConsumer<KafkaCtx>,
    topic: &str,
    cancel: &AtomicBool,
) -> Result<Option<rdkafka::metadata::Metadata>> {
    let end = Instant::now() + META_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let left = end.saturating_duration_since(Instant::now());
        match consumer.fetch_metadata(Some(topic), left.min(CANCEL_TICK)) {
            Ok(md) => return Ok(Some(md)),
            // A short wait ends with one of these while the broker connection is
            // still coming up; keep trying until the full META_TIMEOUT has passed.
            Err(KafkaError::MetadataFetch(
                RDKafkaErrorCode::OperationTimedOut | RDKafkaErrorCode::BrokerTransportFailure,
            )) if left > CANCEL_TICK => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(anyhow!(e).context("fetching metadata")),
        }
    }
}

fn consume_blocking(
    consumer: &BaseConsumer<KafkaCtx>,
    spec: &ConsumeSpec,
    until: Option<ReadUntil>,
    mut handler: MessageHandler,
    cancel: &AtomicBool,
) -> Result<ConsumeSummary> {
    let topic = spec.destination.as_str();
    let Some(md) = metadata_until(consumer, topic, cancel)? else {
        return Ok(ConsumeSummary::default());
    };
    let t = md
        .topics()
        .iter()
        .find(|t| t.name() == topic)
        .ok_or_else(|| anyhow!("topic {topic} not found"))?;
    if let Some(e) = t.error() {
        bail!("topic {topic}: {}", RDKafkaErrorCode::from(e));
    }
    let mut ids: Vec<i32> = t.partitions().iter().map(|p| p.id()).collect();
    ids.sort_unstable();
    if let Some(want) = &spec.partitions {
        if let Some(bad) = want.iter().find(|p| !ids.contains(p)) {
            bail!("topic {topic} has no partition {bad}");
        }
        ids.retain(|p| want.contains(p));
    }

    // Resolve a concrete start offset per partition.
    let mut marks = Vec::with_capacity(ids.len());
    for &p in &ids {
        marks.push(
            consumer
                .fetch_watermarks(topic, p, META_TIMEOUT)
                .with_context(|| format!("watermarks for {topic}/{p}"))?,
        );
    }
    let mut start = vec![0i64; ids.len()];
    if let StartPosition::Timestamp(ts) = spec.start {
        let mut q = TopicPartitionList::new();
        for &p in &ids {
            q.add_partition_offset(topic, p, Offset::Offset(ts))?;
        }
        let res = consumer
            .offsets_for_times(q, META_TIMEOUT)
            .context("looking up offsets by timestamp")?;
        for (i, &p) in ids.iter().enumerate() {
            let found = res
                .find_partition(topic, p)
                .map(|e| (e.offset(), e.error()));
            start[i] = offset_for_time(found, marks[i].1)
                .with_context(|| format!("looking up offsets by timestamp for {topic}/{p}"))?;
        }
    } else {
        for i in 0..ids.len() {
            let (low, high) = marks[i];
            start[i] = match spec.start {
                StartPosition::Earliest => low,
                StartPosition::Latest => high,
                StartPosition::Offset(o) => o.clamp(low, high),
                StartPosition::Timestamp(_) => unreachable!("handled above"),
            };
        }
    }

    let positions: Vec<(i32, i64, i64)> = ids
        .iter()
        .enumerate()
        .map(|(i, &p)| (p, start[i], marks[i].1))
        .collect();
    let mut plan = ReadPlan::new(&positions, spec.stop_at_end, until);
    let mut tpl = TopicPartitionList::new();
    for &(p, from, _) in &positions {
        if plan.open.contains(&p) {
            tpl.add_partition_offset(topic, p, Offset::Offset(from))?;
        }
    }
    if plan.done() {
        return Ok(ConsumeSummary::default());
    }
    consumer.assign(&tpl).context("assigning partitions")?;

    let deadline = spec.max_duration.map(|d| Instant::now() + d);
    let mut summary = ConsumeSummary::default();
    let mut last: std::collections::BTreeMap<i32, i64> = Default::default();
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let wait = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    summary.timed_out = true;
                    break;
                }
                (d - now).min(CANCEL_TICK)
            }
            None => CANCEL_TICK,
        };
        let Some(res) = consumer.poll(wait) else {
            continue;
        };
        let m = match res {
            Ok(m) => m,
            Err(KafkaError::PartitionEOF(p)) => {
                if plan.eof(p) {
                    pause(consumer, topic, p)?;
                    if plan.done() {
                        break;
                    }
                }
                continue;
            }
            Err(e) => return Err(anyhow!(e).context("consuming")),
        };
        let step = plan.message(m.partition(), m.offset(), m.timestamp().to_millis());
        if step.finished {
            pause(consumer, topic, m.partition())?;
        }
        if !step.deliver {
            if plan.done() {
                break;
            }
            continue;
        }
        let mut headers = Vec::new();
        if let Some(h) = m.headers() {
            for i in 0..h.count() {
                if let Some(hd) = h.try_get(i) {
                    headers.push((
                        hd.key.to_string(),
                        hd.value.map(<[u8]>::to_vec).unwrap_or_default(),
                    ));
                }
            }
        }
        let msg = StreamMessage {
            destination: m.topic().to_string(),
            partition: m.partition(),
            offset: m.offset(),
            timestamp_ms: m.timestamp().to_millis(),
            key: m.key().map(<[u8]>::to_vec),
            value: m.payload().map(<[u8]>::to_vec),
            headers,
        };
        let (p, o) = (msg.partition, msg.offset);
        let flow = handler(msg);
        summary.received += 1;
        last.insert(p, o);
        if flow == Flow::Stop || plan.done() {
            break;
        }
    }

    if spec.commit && !last.is_empty() {
        let mut c = TopicPartitionList::new();
        for (p, o) in &last {
            c.add_partition_offset(topic, *p, Offset::Offset(o + 1))?;
        }
        consumer
            .commit(&c, CommitMode::Sync)
            .context("committing offsets")?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{OAuthTokenData, now_ms};
    use crate::insight::{SearchRange, SearchSpec, SearchStop, search_topic};
    use std::sync::atomic::AtomicUsize;

    struct Counting(Arc<AtomicUsize>);

    impl TokenProvider for Counting {
        fn token(&self) -> Result<OAuthTokenData> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(OAuthTokenData {
                token: "t".into(),
                principal: "p".into(),
                expires_at_ms: now_ms() + 3_600_000,
            })
        }
    }

    fn oauth_client(calls: &Arc<AtomicUsize>) -> KafkaClient {
        let mut cfg = ClientConfig::new();
        cfg.set("bootstrap.servers", "127.0.0.1:1")
            .set("security.protocol", "SASL_PLAINTEXT")
            .set("sasl.mechanism", "OAUTHBEARER");
        KafkaClient {
            cfg,
            ctx: KafkaCtx::new(Some(Arc::new(Counting(calls.clone())))),
            producer: std::sync::Mutex::default(),
            registry_fp: 0,
            diagnostic: None,
            registry: None,
        }
    }

    #[tokio::test]
    async fn oauth_token_is_served_before_blocking_calls_run() {
        let calls = Arc::new(AtomicUsize::new(0));
        let client = oauth_client(&calls);
        let seen = client
            .blocking(None, {
                let calls = calls.clone();
                move |_| Ok(calls.load(Ordering::SeqCst))
            })
            .await
            .unwrap();
        assert!(seen >= 1, "token callback must have run before the call");
    }

    #[tokio::test]
    async fn admin_client_gets_its_oauth_token_without_polling() {
        let calls = Arc::new(AtomicUsize::new(0));
        let client = oauth_client(&calls);
        let admin = client.admin().unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "admin must be handed a token"
        );
        assert!(admin.inner().context().token_served.load(Ordering::Acquire));
        drop_blocking(admin).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn consume_until_cancelled_up_front_returns_at_once() {
        // A listener that accepts connections but never answers: without the cancel
        // check before metadata, the consume would wait on the broker.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let profile = KafkaProfile {
            brokers: silent.local_addr().unwrap().to_string(),
            ..Default::default()
        };
        let client = KafkaClient::new(&profile).unwrap();
        let spec = ConsumeSpec {
            destination: "idle".into(),
            start: StartPosition::Latest,
            partitions: None,
            group: None,
            commit: false,
            stop_at_end: false,
            max_duration: Some(Duration::from_secs(600)),
        };
        let started = Instant::now();
        let out = client
            .consume_until(
                spec,
                Box::new(|_| Flow::Continue),
                Arc::new(AtomicBool::new(true)),
            )
            .await
            .unwrap();
        assert_eq!(out.received, 0);
        assert!(!out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(silent);
    }

    #[test]
    fn consumer_config_enables_partition_eof() {
        let client = oauth_client(&Arc::new(AtomicUsize::new(0)));
        let c = client.consumer_config("g");
        assert_eq!(c.get("enable.partition.eof"), Some("true"));
        assert_eq!(c.get("group.id"), Some("g"));
    }

    #[test]
    fn partition_eof_completes_until_end() {
        // A transactional topic's last offset is a commit marker that never arrives as a
        // message, so EOF is what finishes the partition.
        let mut plan = ReadPlan::new(&[(0, 0, 5), (1, 0, 5)], true, None);
        assert!(plan.eof(0) && !plan.done());
        assert!(plan.eof(1) && plan.done());
        let mut follow = ReadPlan::new(&[(0, 0, 5)], false, None);
        assert!(!follow.eof(0) && !follow.done());
    }

    #[test]
    fn finished_partitions_are_never_assigned() {
        let parts = [(0, 5, 5), (1, 3, 9), (2, 4, 9)];
        assert_eq!(ReadPlan::new(&parts, true, None).open, [1, 2].into());
        let bounded = ReadPlan::new(&parts, true, Some(ReadUntil::Offset(3)));
        assert_eq!(bounded.open, [1].into());
        // Following new messages: a partition at its end is still waited on.
        assert_eq!(ReadPlan::new(&parts, false, None).open.len(), 3);
    }

    #[test]
    fn a_partition_ends_at_its_bound() {
        let mut plan = ReadPlan::new(
            &[(0, 0, 100), (1, 0, 100)],
            true,
            Some(ReadUntil::Offset(1)),
        );
        let step = |deliver, finished| Step { deliver, finished };
        assert_eq!(plan.message(0, 0, None), step(true, false));
        assert_eq!(plan.message(0, 1, None), step(true, true));
        assert_eq!(plan.message(0, 2, None), step(false, false));
        // A compacted gap over the bound: nothing to deliver, partition done.
        assert_eq!(plan.message(1, 7, None), step(false, true));
        assert!(plan.done());
    }

    #[test]
    fn a_time_bound_needs_a_run_of_late_messages() {
        let mut plan = ReadPlan::new(&[(0, 0, 10_000)], true, Some(ReadUntil::Timestamp(50)));
        let late = Some(51 + ReadUntil::TIME_SKEW_MS);
        let run = i64::from(ReadUntil::PAST_END_RUN);
        for o in 0..run - 1 {
            assert!(!plan.message(0, o, late).finished);
        }
        // An in-range message starts the count again.
        let step = plan.message(0, run, Some(50));
        assert!(step.deliver && !step.finished);
        // Just past the bound: skipped, and no evidence that the partition has moved on.
        let step = plan.message(0, run + 1, Some(51));
        assert!(!step.deliver && !step.finished);
        for o in 0..run - 1 {
            assert!(!plan.message(0, run + 2 + o, late).finished);
        }
        assert!(plan.message(0, 3 * run, late).finished && plan.done());
    }

    #[test]
    fn timestamp_lookup_errors_are_not_read_as_no_message() {
        let failed = Err(KafkaError::OffsetFetch(
            RDKafkaErrorCode::UnknownTopicOrPartition,
        ));
        assert!(offset_for_time(Some((Offset::End, failed)), 9).is_err());
        assert_eq!(offset_for_time(Some((Offset::End, Ok(()))), 9).unwrap(), 9);
        assert_eq!(
            offset_for_time(Some((Offset::Offset(4), Ok(()))), 9).unwrap(),
            4
        );
        assert_eq!(offset_for_time(None, 9).unwrap(), 9);
    }

    #[test]
    fn a_broker_refusing_a_describe_is_reported() {
        let refused: Vec<Result<(), _>> = vec![Err(RDKafkaErrorCode::TopicAuthorizationFailed)];
        let e = one_resource("t", refused).unwrap_err();
        assert!(e.to_string().contains("authorization"), "{e}");
        assert!(one_resource::<()>("t", Vec::new()).is_err());
    }

    #[test]
    fn produce_summary_is_bounded() {
        let mut s = ProduceSummary::default();
        for i in 0..1000 {
            s.record(ProduceReport {
                partition: 0,
                offset: i,
            });
        }
        assert_eq!(s.count, 1000);
        assert_eq!(s.sample.len(), ProduceSummary::SAMPLE);
        assert_eq!(s.first.unwrap().offset, 0);
        assert_eq!(s.last.unwrap().offset, 999);
    }

    fn oauth_profile(token: Option<&str>, command: Option<&str>) -> KafkaProfile {
        KafkaProfile {
            brokers: "x:1".into(),
            sasl: Some(crate::config::SaslConfig {
                mechanism: Some(crate::config::SaslMechanism::OAuthBearer),
                oauth_token: token.map(str::to_owned),
                oauth_token_command: command.map(str::to_owned),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn print_of(p: &KafkaProfile) -> u64 {
        let trust = ProfileTrust {
            allow_token_command: true,
            allow_insecure_properties: false,
        };
        KafkaClient::with_trust(p, trust).unwrap().fingerprint()
    }

    #[test]
    fn the_key_covers_the_token_source_and_the_registry() {
        let a = print_of(&oauth_profile(Some("tok-a"), None));
        assert_eq!(a, print_of(&oauth_profile(Some("tok-a"), None)));
        assert_ne!(a, print_of(&oauth_profile(Some("tok-b"), None)));
        let c1 = print_of(&oauth_profile(None, Some("echo one")));
        assert_ne!(c1, print_of(&oauth_profile(None, Some("echo two"))));
        assert_ne!(c1, a);
        // Same librdkafka settings, another registry (or its credentials).
        let mut r1 = oauth_profile(Some("t"), None);
        r1.registry = Some(crate::registry::RegistryConfig {
            url: "http://r:8081".into(),
            password: Some("one".into()),
            ..Default::default()
        });
        let mut r2 = r1.clone();
        r2.registry.as_mut().unwrap().password = Some("two".into());
        assert_ne!(print_of(&r1), print_of(&r2));
    }

    #[test]
    fn msk_iam_regions_and_credentials_are_told_apart() {
        use crate::config::TokenProvider;
        let make =
            |region: &str, secret: &str| crate::msk_iam::MskIamProvider::for_test(region, secret);
        let a = make("eu-west-1", "s").fingerprint();
        assert_eq!(a, make("eu-west-1", "s").fingerprint());
        assert_ne!(a, make("us-east-1", "s").fingerprint());
        assert_ne!(a, make("eu-west-1", "other").fingerprint());
    }

    #[tokio::test]
    async fn a_cancelled_produce_drops_the_kept_producer() {
        let c = KafkaClient::new(&KafkaProfile {
            brokers: "127.0.0.1:1".into(),
            ..Default::default()
        })
        .unwrap();
        let spec = ProduceSpec {
            destination: "t".into(),
            value: Some(b"x".to_vec()),
            count: 1,
            ..Default::default()
        };
        // Nothing listens: the delivery never completes, so the timeout cancels it.
        let r = tokio::time::timeout(Duration::from_millis(300), c.produce_specs(vec![spec])).await;
        assert!(r.is_err(), "the produce was cancelled");
        assert!(c.producer.lock().unwrap().is_none());
    }

    #[test]
    fn a_dead_localhost_is_a_note_not_a_failure() {
        let mut c = KafkaClient::new(&KafkaProfile {
            brokers: "x:1".into(),
            ..Default::default()
        })
        .unwrap();
        c.diagnostic = Some("could not reach localhost:1: [::1]:1 (refused)".into());
        let e = c.with_diagnostic(anyhow!("timed out"));
        assert!(
            format!("{e:#}").contains("could not reach localhost:1"),
            "{e:#}"
        );
    }

    /// An in-process librdkafka mock broker (loopback only) holding `topic`, filled with
    /// `(partition, timestamp_ms, value)` records in order.
    async fn mock(
        partitions: i32,
        records: &[(i32, i64, &str)],
    ) -> (
        rdkafka::mocking::MockCluster<'static, rdkafka::producer::DefaultProducerContext>,
        KafkaClient,
    ) {
        let cluster = rdkafka::mocking::MockCluster::new(1).unwrap();
        cluster.create_topic("t", partitions, 1).unwrap();
        let producer: FutureProducer = ClientConfig::new()
            .set("bootstrap.servers", cluster.bootstrap_servers())
            .create()
            .unwrap();
        for &(p, ts, v) in records {
            producer
                .send(
                    FutureRecord::<(), str>::to("t")
                        .partition(p)
                        .timestamp(ts)
                        .payload(v),
                    Duration::from_secs(10),
                )
                .await
                .unwrap();
        }
        let client = KafkaClient::new(&KafkaProfile {
            brokers: cluster.bootstrap_servers(),
            ..Default::default()
        })
        .unwrap();
        (cluster, client)
    }

    fn needle() -> crate::filter::MessageFilter {
        crate::filter::MessageFilter {
            contains: Some("needle".into()),
            ..Default::default()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bounded_offset_search_reads_no_further_than_its_range() {
        // Partition 0 is long, 1 short with the only hit, 2 empty.
        let mut records = vec![(0, 1_000, "hay"); 300];
        records.extend([(1, 1_000, "hay"), (1, 1_000, "needle"), (1, 1_000, "hay")]);
        let (_cluster, client) = mock(3, &records).await;
        for partitions in [None, Some(vec![0, 1, 2])] {
            let mut spec = SearchSpec::new("t", needle());
            spec.partitions = partitions;
            spec.range = SearchRange::Offset {
                from: 0,
                to: Some(4),
            };
            spec.max_scan = 20;
            let r = search_topic(&client, spec).await.unwrap();
            assert_eq!(r.hits.len(), 1, "{:?}", r.stopped);
            assert_eq!(r.scanned, 8);
            assert_eq!(r.stopped, SearchStop::Exhausted);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bounded_time_search_reads_on_past_out_of_order_records() {
        let to = 1_000_000;
        let mut records = vec![(0, to + 10, "late"), (0, to - 10, "needle")];
        records.extend(vec![(1, to + 3_600_000, "later"); 1_500]);
        let (_cluster, client) = mock(2, &records).await;
        let mut spec = SearchSpec::new("t", needle());
        spec.range = SearchRange::Time {
            from: None,
            to: Some(to),
        };
        spec.max_scan = 100;
        let r = search_topic(&client, spec).await.unwrap();
        assert_eq!(r.hits.len(), 1, "{:?}", r.stopped);
        assert_eq!(r.scanned, 1);
        assert_eq!(r.stopped, SearchStop::Exhausted);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn group_lag_rejects_a_topic_that_does_not_exist() {
        let (_cluster, client) = mock(1, &[]).await;
        let e = client.group_lag("g", &["typo".into()]).await.unwrap_err();
        assert!(format!("{e:#}").contains("topic typo not found"), "{e:#}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn listing_and_consume_failures_carry_the_diagnostic() {
        let mut c = KafkaClient::new(&KafkaProfile {
            brokers: "127.0.0.1:1".into(),
            ..Default::default()
        })
        .unwrap();
        c.diagnostic = Some("could not reach localhost:1".into());
        let spec = ConsumeSpec {
            destination: "t".into(),
            start: StartPosition::Earliest,
            partitions: None,
            stop_at_end: false,
            max_duration: Some(Duration::from_secs(1)),
            group: None,
            commit: false,
        };
        let errors = [
            c.cluster().await.map(drop).unwrap_err(),
            c.groups().await.map(drop).unwrap_err(),
            c.consume(spec, Box::new(|_| Flow::Continue))
                .await
                .map(drop)
                .unwrap_err(),
        ];
        for e in errors {
            assert!(
                format!("{e:#}").contains("could not reach localhost:1"),
                "{e:#}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn topic_configs_failures_carry_the_diagnostic() {
        let mut c = KafkaClient::new(&KafkaProfile {
            brokers: "127.0.0.1:1".into(),
            ..Default::default()
        })
        .unwrap();
        c.diagnostic = Some("could not reach localhost:1".into());
        let e = c.topic_configs("t").await.unwrap_err();
        assert!(
            format!("{e:#}").contains("could not reach localhost:1"),
            "{e:#}"
        );
    }
}
