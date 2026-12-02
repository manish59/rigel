//! Kafka client built on `rdkafka` (librdkafka).
//!
//! Blocking librdkafka calls (metadata, watermarks, polling) run on Tokio's
//! blocking pool so async threads are never stalled.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::error::Error;
use std::sync::Arc;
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

use crate::config::{KafkaProfile, TokenProvider};
use crate::registry::SchemaRegistry;
use crate::{
    ConsumeSpec, ConsumeSummary, Destination, Flow, MessageHandler, ProduceReport, ProduceSpec,
    StartPosition, StreamClient, StreamMessage,
};

const META_TIMEOUT: Duration = Duration::from_secs(10);

/// librdkafka client context; supplies OAUTHBEARER tokens (including AWS MSK IAM).
#[derive(Clone, Default)]
pub struct KafkaCtx {
    tokens: Option<Arc<dyn TokenProvider>>,
}

impl ClientContext for KafkaCtx {
    const ENABLE_REFRESH_OAUTH_TOKEN: bool = true;

    fn generate_oauth_token(&self, _cfg: Option<&str>) -> Result<OAuthToken, Box<dyn Error>> {
        let p = self
            .tokens
            .as_ref()
            .ok_or("no OAuth token provider configured")?;
        let t = p.token().map_err(|e| format!("{e:#}"))?;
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
    /// Schema Registry configured on the profile, if any.
    pub registry: Option<Arc<SchemaRegistry>>,
}

impl KafkaClient {
    /// Builds a client from a profile. Nothing connects until the first call.
    pub fn new(profile: &KafkaProfile) -> Result<Self> {
        let (cfg, tokens) = profile.to_client_config()?;
        let registry = match &profile.registry {
            Some(r) if !r.url.is_empty() => Some(Arc::new(SchemaRegistry::new(r.clone())?)),
            _ => None,
        };
        Ok(Self {
            cfg,
            ctx: KafkaCtx { tokens },
            registry,
        })
    }

    fn consumer(&self, group: &str) -> Result<BaseConsumer<KafkaCtx>> {
        let mut c = self.cfg.clone();
        c.set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "earliest");
        c.create_with_context(self.ctx.clone())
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
        tokio::task::spawn_blocking(move || f(&consumer))
            .await
            .context("blocking task panicked")?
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
            .await
            .context("describing topic configs")?;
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

    fn admin(&self) -> Result<AdminClient<KafkaCtx>> {
        self.cfg
            .create_with_context(self.ctx.clone())
            .context("creating Kafka admin client")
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
        let res = self
            .admin()?
            .create_topics(
                &[nt],
                &AdminOptions::new().request_timeout(Some(Duration::from_secs(30))),
            )
            .await
            .context("create topic request")?;
        for r in res {
            r.map_err(|(t, e)| anyhow!("creating {t}: {e}"))?;
        }
        Ok(())
    }

    /// Deletes a topic (destructive).
    pub async fn delete_topic(&self, name: &str) -> Result<()> {
        let res = self
            .admin()?
            .delete_topics(
                &[name],
                &AdminOptions::new().request_timeout(Some(Duration::from_secs(30))),
            )
            .await
            .context("delete topic request")?;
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

    /// Per-partition lag for `group` (restricted to `topics` when given).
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
        let group = match (&spec.group, spec.commit) {
            (Some(g), _) => g.clone(),
            (None, true) => bail!("committing offsets requires a consumer group"),
            (None, false) => Self::scratch_group(),
        };
        let consumer = self.consumer(&group)?;
        tokio::task::spawn_blocking(move || consume_blocking(&consumer, &spec, handler))
            .await
            .context("consume task panicked")?
    }

    async fn produce(&self, spec: ProduceSpec) -> Result<Vec<ProduceReport>> {
        let mut cfg = self.cfg.clone();
        cfg.set("message.timeout.ms", "30000");
        let producer: FutureProducer<KafkaCtx> = cfg
            .create_with_context(self.ctx.clone())
            .context("creating Kafka producer")?;
        let count = spec.count.max(1);
        let mut reports = Vec::with_capacity(count as usize);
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
                            Some(f) => reports.push(finish(f).await?),
                            None => tokio::time::sleep(Duration::from_millis(5)).await,
                        }
                    }
                    Err((e, _)) => return Err(anyhow!(e).context("producing message")),
                }
            }
        }
        for f in pending {
            reports.push(finish(f).await?);
        }
        Ok(reports)
    }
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

fn consume_blocking(
    consumer: &BaseConsumer<KafkaCtx>,
    spec: &ConsumeSpec,
    mut handler: MessageHandler,
) -> Result<ConsumeSummary> {
    let topic = spec.destination.as_str();
    let md = consumer
        .fetch_metadata(Some(topic), META_TIMEOUT)
        .context("fetching metadata")?;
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
            start[i] = match res.find_partition(topic, p).map(|e| e.offset()) {
                Some(Offset::Offset(o)) => o,
                _ => marks[i].1, // no message at/after the timestamp
            };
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

    let mut tpl = TopicPartitionList::new();
    let mut remaining: HashSet<i32> = HashSet::new();
    for (i, &p) in ids.iter().enumerate() {
        tpl.add_partition_offset(topic, p, Offset::Offset(start[i]))?;
        if start[i] < marks[i].1 {
            remaining.insert(p);
        }
    }
    let ends: std::collections::HashMap<i32, i64> =
        ids.iter().zip(&marks).map(|(&p, m)| (p, m.1)).collect();
    if spec.stop_at_end && remaining.is_empty() {
        return Ok(ConsumeSummary::default());
    }
    consumer.assign(&tpl).context("assigning partitions")?;

    let deadline = spec.max_duration.map(|d| Instant::now() + d);
    let mut summary = ConsumeSummary::default();
    let mut last: std::collections::BTreeMap<i32, i64> = Default::default();
    loop {
        let wait = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    summary.timed_out = true;
                    break;
                }
                (d - now).min(Duration::from_millis(200))
            }
            None => Duration::from_millis(200),
        };
        let Some(res) = consumer.poll(wait) else {
            continue;
        };
        let m = match res {
            Ok(m) => m,
            Err(KafkaError::PartitionEOF(_)) => continue,
            Err(e) => return Err(anyhow!(e).context("consuming")),
        };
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
        if flow == Flow::Stop {
            break;
        }
        if spec.stop_at_end && ends.get(&p).is_some_and(|&e| o + 1 >= e) {
            remaining.remove(&p);
            if remaining.is_empty() {
                break;
            }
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
