//! Read-only helpers for working with a stream: bounded search, message diff, replay
//! building, lag threshold checks and topic retention. Everything here is pure or runs
//! through the existing consume path; producing stays behind [`StreamClient::produce`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;

use crate::filter::MessageFilter;
use crate::kafka::GroupLag;
use crate::{
    ConsumeSpec, Flow, ProduceSpec, ReadUntil, StartPosition, StreamClient, StreamMessage,
};

// ---------------------------------------------------------------- search

/// The slice of a topic a search covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchRange {
    /// Epoch-millisecond timestamps, both ends inclusive; either may be open.
    ///
    /// Producer timestamps need not increase along a partition, so reading does not stop
    /// at the first later message: see [`ReadUntil::Timestamp`].
    Time {
        /// Earliest timestamp wanted.
        from: Option<i64>,
        /// Latest timestamp wanted.
        to: Option<i64>,
    },
    /// Offsets applied to every searched partition, both ends inclusive.
    Offset {
        /// First offset wanted.
        from: i64,
        /// Last offset wanted (open when `None`).
        to: Option<i64>,
    },
}

/// A text or JSONPath search across the partitions of one topic.
#[derive(Debug, Clone)]
pub struct SearchSpec {
    /// Topic to search.
    pub destination: String,
    /// Restrict to these partitions (all when `None`).
    pub partitions: Option<Vec<i32>>,
    /// Time or offset bounds.
    pub range: SearchRange,
    /// Conditions a message must meet (substring, JSONPath, key, headers).
    pub filter: MessageFilter,
    /// Hard cap on messages read, matching or not.
    pub max_scan: u64,
    /// Stop after this many matches.
    pub max_hits: usize,
    /// Wall-clock limit for the whole search.
    pub max_duration: Option<Duration>,
}

impl SearchSpec {
    /// Default cap on messages scanned.
    pub const DEFAULT_MAX_SCAN: u64 = 100_000;
    /// Largest scan cap accepted.
    pub const HARD_MAX_SCAN: u64 = 5_000_000;
    /// Default cap on matches returned.
    pub const DEFAULT_MAX_HITS: usize = 100;
    /// Largest match cap accepted.
    pub const HARD_MAX_HITS: usize = 10_000;
    /// Most key, value and header bytes the returned matches may hold together.
    pub const MAX_HIT_BYTES: usize = 64 * 1024 * 1024;

    /// A search of `destination` over its whole retained range with the default caps.
    pub fn new(destination: impl Into<String>, filter: MessageFilter) -> Self {
        Self {
            destination: destination.into(),
            partitions: None,
            range: SearchRange::Time {
                from: None,
                to: None,
            },
            filter,
            max_scan: Self::DEFAULT_MAX_SCAN,
            max_hits: Self::DEFAULT_MAX_HITS,
            max_duration: Some(Duration::from_secs(60)),
        }
    }

    /// Checks the spec is bounded and sensible.
    pub fn validate(&self) -> Result<()> {
        if self.destination.trim().is_empty() {
            bail!("search needs a topic");
        }
        if self.max_scan == 0 || self.max_scan > Self::HARD_MAX_SCAN {
            bail!("max_scan must be between 1 and {}", Self::HARD_MAX_SCAN);
        }
        if self.max_hits == 0 || self.max_hits > Self::HARD_MAX_HITS {
            bail!("max_hits must be between 1 and {}", Self::HARD_MAX_HITS);
        }
        if self.filter.is_empty() {
            bail!("search needs a text, JSONPath, key or header condition");
        }
        match self.range {
            SearchRange::Time { from, to }
                if from.is_some_and(|t| t < 0) || to.is_some_and(|t| t < 0) =>
            {
                bail!("time range cannot use a negative timestamp")
            }
            SearchRange::Time {
                from: Some(f),
                to: Some(t),
            } if f > t => bail!("time range ends before it starts"),
            SearchRange::Offset { from, to } => {
                if from < 0 {
                    bail!("offset range cannot start below 0");
                }
                if to.is_some_and(|t| t < from) {
                    bail!("offset range ends before it starts");
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The consume request that reads this search's range.
    pub fn consume_spec(&self) -> ConsumeSpec {
        let start = match self.range {
            SearchRange::Time { from: Some(f), .. } => StartPosition::Timestamp(f),
            SearchRange::Time { from: None, .. } => StartPosition::Earliest,
            SearchRange::Offset { from, .. } => StartPosition::Offset(from),
        };
        ConsumeSpec {
            destination: self.destination.clone(),
            start,
            partitions: self.partitions.clone(),
            group: None,
            commit: false,
            stop_at_end: true,
            max_duration: self.max_duration,
        }
    }

    /// Where each partition stops being read, when the range has an end.
    pub fn read_until(&self) -> Option<ReadUntil> {
        match self.range {
            SearchRange::Time { to, .. } => to.map(ReadUntil::Timestamp),
            SearchRange::Offset { to, .. } => to.map(ReadUntil::Offset),
        }
    }

    fn in_range(&self, m: &StreamMessage) -> bool {
        match self.range {
            SearchRange::Time { from, to } => match m.timestamp_ms {
                Some(t) => from.is_none_or(|f| t >= f) && to.is_none_or(|e| t <= e),
                // No timestamp: cannot be placed in a bounded range.
                None => from.is_none() && to.is_none(),
            },
            SearchRange::Offset { from, to } => {
                m.offset >= from && to.is_none_or(|e| m.offset <= e)
            }
        }
    }

    /// True once `m` is past the end of the range on its partition. Only offsets are
    /// ordered, so a later timestamp says nothing about the messages after it.
    fn past_end(&self, m: &StreamMessage) -> bool {
        matches!(self.range, SearchRange::Offset { to: Some(e), .. } if m.offset > e)
    }
}

/// Why a search ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStop {
    /// Every partition was read to its end (or past the range).
    Exhausted,
    /// The scan cap was reached; matches may exist beyond it.
    ScanCap,
    /// The match cap was reached.
    HitCap,
    /// The next match would have passed [`SearchSpec::MAX_HIT_BYTES`].
    ByteCap,
    /// The time limit passed.
    TimedOut,
}

/// What a search found.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    /// Matching messages in arrival order.
    pub hits: Vec<StreamMessage>,
    /// Messages examined, matching or not. Those a client skipped as past the end of
    /// the range are not counted.
    pub scanned: u64,
    /// Why the search ended.
    pub stopped: SearchStop,
}

#[derive(Default)]
struct SearchState {
    hits: Vec<StreamMessage>,
    scanned: u64,
    hit_bytes: usize,
    hit_cap: bool,
    byte_cap: bool,
    scan_cap: bool,
    done_partitions: Vec<i32>,
}

/// Builds the handler and collects its results; the handler runs on a consume thread.
pub struct SearchCollector {
    spec: Arc<SearchSpec>,
    state: Arc<Mutex<SearchState>>,
}

impl SearchCollector {
    /// A collector for `spec` (validated first).
    pub fn new(spec: SearchSpec) -> Result<Self> {
        spec.validate()?;
        Ok(Self {
            spec: Arc::new(spec),
            state: Arc::default(),
        })
    }

    /// The handler to pass to a consume call.
    pub fn handler(&self) -> crate::MessageHandler {
        let spec = self.spec.clone();
        let state = self.state.clone();
        Box::new(move |msg| {
            let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
            st.scanned += 1;
            if spec.in_range(&msg) {
                if spec.filter.matches(&msg, None) {
                    st.hit_bytes = st.hit_bytes.saturating_add(message_bytes(&msg));
                    if st.hit_bytes > SearchSpec::MAX_HIT_BYTES {
                        st.byte_cap = true;
                        return Flow::Stop;
                    }
                    st.hits.push(msg);
                    if st.hits.len() >= spec.max_hits {
                        st.hit_cap = true;
                        return Flow::Stop;
                    }
                }
            } else if spec.past_end(&msg) && !st.done_partitions.contains(&msg.partition) {
                st.done_partitions.push(msg.partition);
                if let Some(ps) = &spec.partitions
                    && ps.iter().all(|p| st.done_partitions.contains(p))
                {
                    return Flow::Stop;
                }
            }
            if st.scanned >= spec.max_scan {
                st.scan_cap = true;
                return Flow::Stop;
            }
            Flow::Continue
        })
    }

    /// The results so far; `timed_out` comes from the consume summary.
    pub fn finish(&self, timed_out: bool) -> SearchResult {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let stopped = if st.hit_cap {
            SearchStop::HitCap
        } else if st.byte_cap {
            SearchStop::ByteCap
        } else if st.scan_cap {
            SearchStop::ScanCap
        } else if timed_out {
            SearchStop::TimedOut
        } else {
            SearchStop::Exhausted
        };
        SearchResult {
            hits: std::mem::take(&mut st.hits),
            scanned: st.scanned,
            stopped,
        }
    }
}

fn message_bytes(m: &StreamMessage) -> usize {
    let part = |v: &Option<Vec<u8>>| v.as_ref().map_or(0, Vec::len);
    let headers: usize = m.headers.iter().map(|(n, v)| n.len() + v.len()).sum();
    part(&m.key) + part(&m.value) + headers
}

/// Runs a bounded search through any client's consume path (never commits offsets).
pub async fn search_topic<C: StreamClient>(client: &C, spec: SearchSpec) -> Result<SearchResult> {
    let collector = SearchCollector::new(spec)?;
    let summary = client
        .consume_bounded(
            collector.spec.consume_spec(),
            collector.spec.read_until(),
            collector.handler(),
        )
        .await?;
    Ok(collector.finish(summary.timed_out))
}

// ---------------------------------------------------------------- diff

/// How one value changed between two messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Only in the second message.
    Added,
    /// Only in the first message.
    Removed,
    /// In both, with different content.
    Changed,
}

/// One difference inside the JSON value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ValueChange {
    /// JSONPath-like location, e.g. `$.items[1].sku`.
    pub path: String,
    /// Kind of change.
    pub kind: ChangeKind,
    /// Value in the first message.
    pub left: Option<Value>,
    /// Value in the second message.
    pub right: Option<Value>,
}

/// One header difference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderChange {
    /// Header name.
    pub name: String,
    /// Kind of change.
    pub kind: ChangeKind,
    /// Every value of the header in the first message, in order. A value that is not
    /// UTF-8 (or itself starts with `base64:`) is written as `base64:` plus its bytes.
    pub left: Option<Vec<String>>,
    /// Every value of the header in the second message, written like `left`.
    pub right: Option<Vec<String>>,
}

/// Structural difference of two messages.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageDiff {
    /// Key differs.
    pub key_changed: bool,
    /// Header differences by name.
    pub headers: Vec<HeaderChange>,
    /// True when both values parsed as JSON and were compared structurally.
    pub structural: bool,
    /// Value differences (a single root entry when not structural).
    pub value: Vec<ValueChange>,
    /// True when more than [`MAX_CHANGES`] value differences were cut off.
    pub truncated: bool,
}

impl MessageDiff {
    /// Most value differences reported.
    pub const MAX_CHANGES: usize = 500;

    /// True when the two messages are equal in key, headers and value.
    pub fn is_identical(&self) -> bool {
        !self.key_changed && self.headers.is_empty() && self.value.is_empty()
    }
}

/// Compares key, headers and value of two messages. Values that both parse as JSON are
/// compared structurally; otherwise as bytes.
pub fn diff_messages(a: &StreamMessage, b: &StreamMessage) -> MessageDiff {
    let mut value = Vec::new();
    let mut truncated = false;
    let parsed = match (&a.value, &b.value) {
        (Some(x), Some(y)) => serde_json::from_slice::<Value>(x)
            .ok()
            .zip(serde_json::from_slice::<Value>(y).ok()),
        _ => None,
    };
    let structural = parsed.is_some();
    match parsed {
        Some((x, y)) => diff_json("$", &x, &y, &mut value, &mut truncated),
        None => {
            if a.value != b.value {
                let render = |v: &Option<Vec<u8>>| {
                    v.as_ref()
                        .map(|b| Value::String(String::from_utf8_lossy(b).into_owned()))
                };
                let (left, right) = (render(&a.value), render(&b.value));
                let kind = match (&left, &right) {
                    (None, _) => ChangeKind::Added,
                    (_, None) => ChangeKind::Removed,
                    _ => ChangeKind::Changed,
                };
                value.push(ValueChange {
                    path: "$".into(),
                    kind,
                    left,
                    right,
                });
            }
        }
    }
    MessageDiff {
        key_changed: a.key != b.key,
        headers: diff_headers(&a.headers, &b.headers),
        structural,
        value,
        truncated,
    }
}

fn diff_headers(a: &[(String, Vec<u8>)], b: &[(String, Vec<u8>)]) -> Vec<HeaderChange> {
    fn group(h: &[(String, Vec<u8>)]) -> BTreeMap<&str, Vec<&[u8]>> {
        let mut m: BTreeMap<&str, Vec<&[u8]>> = BTreeMap::new();
        for (n, v) in h {
            m.entry(n).or_default().push(v);
        }
        m
    }
    fn show(values: &[&[u8]]) -> Vec<String> {
        values
            .iter()
            .map(|v| match std::str::from_utf8(v) {
                Ok(s) if !s.starts_with("base64:") => s.to_string(),
                _ => format!(
                    "base64:{}",
                    base64::engine::general_purpose::STANDARD.encode(v)
                ),
            })
            .collect()
    }
    let (ga, gb) = (group(a), group(b));
    let mut names: Vec<&str> = ga.keys().chain(gb.keys()).copied().collect();
    names.sort_unstable();
    names.dedup();
    let mut out = Vec::new();
    for n in names {
        let (l, r) = (ga.get(n), gb.get(n));
        if l == r {
            continue;
        }
        let kind = match (l, r) {
            (None, _) => ChangeKind::Added,
            (_, None) => ChangeKind::Removed,
            _ => ChangeKind::Changed,
        };
        out.push(HeaderChange {
            name: n.to_string(),
            kind,
            left: l.map(|v| show(v)),
            right: r.map(|v| show(v)),
        });
    }
    out
}

/// Records a change, building (and so cloning) it only while there is room.
fn push_change(
    out: &mut Vec<ValueChange>,
    truncated: &mut bool,
    change: impl FnOnce() -> ValueChange,
) {
    if out.len() >= MessageDiff::MAX_CHANGES {
        *truncated = true;
    } else {
        out.push(change());
    }
}

fn diff_json(path: &str, a: &Value, b: &Value, out: &mut Vec<ValueChange>, trunc: &mut bool) {
    let removed = |path: String, v: &Value| ValueChange {
        path,
        kind: ChangeKind::Removed,
        left: Some(v.clone()),
        right: None,
    };
    let added = |path: String, v: &Value| ValueChange {
        path,
        kind: ChangeKind::Added,
        left: None,
        right: Some(v.clone()),
    };
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for k in keys {
                if *trunc {
                    break;
                }
                let p = format!("{path}.{k}");
                match (x.get(k), y.get(k)) {
                    (Some(l), Some(r)) => diff_json(&p, l, r, out, trunc),
                    (Some(l), None) => push_change(out, trunc, || removed(p, l)),
                    (None, Some(r)) => push_change(out, trunc, || added(p, r)),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for i in 0..x.len().max(y.len()) {
                if *trunc {
                    break;
                }
                let p = format!("{path}[{i}]");
                match (x.get(i), y.get(i)) {
                    (Some(l), Some(r)) => diff_json(&p, l, r, out, trunc),
                    (Some(l), None) => push_change(out, trunc, || removed(p, l)),
                    (None, Some(r)) => push_change(out, trunc, || added(p, r)),
                    (None, None) => {}
                }
            }
        }
        _ if a == b => {}
        _ => push_change(out, trunc, || ValueChange {
            path: path.to_string(),
            kind: ChangeKind::Changed,
            left: Some(a.clone()),
            right: Some(b.clone()),
        }),
    }
}

// ---------------------------------------------------------------- replay

/// What to do with the key when replaying.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ReplayKey {
    /// Keep the original key (same partitioning).
    #[default]
    Keep,
    /// Send without a key.
    Drop,
    /// Use this key.
    Set(Vec<u8>),
}

/// How to turn a consumed message into a produce request.
#[derive(Debug, Clone, Default)]
pub struct ReplayOptions {
    /// Topic to produce to.
    pub destination: String,
    /// Allow producing back to the source topic (off by default: it feeds consumers twice).
    pub allow_same_topic: bool,
    /// Key handling.
    pub key: ReplayKey,
    /// Copy the original headers.
    pub keep_headers: bool,
    /// Header names (case-sensitive) removed from the copy.
    pub drop_headers: Vec<String>,
    /// Headers appended after the copied ones.
    pub add_headers: Vec<(String, Vec<u8>)>,
    /// Add a `rigel-replay-source` header naming topic, partition and offset.
    pub mark_source: bool,
    /// Explicit target partition.
    pub partition: Option<i32>,
    /// Copies to send; 0 means 1.
    pub count: u32,
}

/// Most copies one replay may ask for.
pub const MAX_REPLAY_COUNT: u32 = 10_000;

/// Builds the [`ProduceSpec`] that replays `msg` as configured. Pure; nothing is sent.
pub fn build_replay(msg: &StreamMessage, opts: &ReplayOptions) -> Result<ProduceSpec> {
    let dest = opts.destination.trim();
    if dest.is_empty() {
        bail!("replay needs a destination topic");
    }
    if dest == msg.destination && !opts.allow_same_topic {
        bail!("replaying into the source topic {dest} is off; allow it explicitly");
    }
    if opts.count > MAX_REPLAY_COUNT {
        bail!("replay count is capped at {MAX_REPLAY_COUNT}");
    }
    if opts.partition.is_some_and(|p| p < 0) {
        bail!("partition cannot be negative");
    }
    let mut headers: Vec<(String, Vec<u8>)> = if opts.keep_headers {
        msg.headers
            .iter()
            .filter(|(n, _)| !opts.drop_headers.contains(n))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    headers.extend(opts.add_headers.iter().cloned());
    if opts.mark_source {
        headers.push((
            "rigel-replay-source".into(),
            format!("{}/{}/{}", msg.destination, msg.partition, msg.offset).into_bytes(),
        ));
    }
    Ok(ProduceSpec {
        destination: dest.to_string(),
        key: match &opts.key {
            ReplayKey::Keep => msg.key.clone(),
            ReplayKey::Drop => None,
            ReplayKey::Set(k) => Some(k.clone()),
        },
        value: msg.value.clone(),
        headers,
        partition: opts.partition,
        count: opts.count.max(1),
    })
}

// ---------------------------------------------------------------- lag

/// Limits a consumer group must stay under.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LagThresholds {
    /// Largest acceptable total lag.
    pub total: Option<i64>,
    /// Largest acceptable lag on any one partition.
    pub per_partition: Option<i64>,
}

/// Where a lag limit was exceeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum LagScope {
    /// The group's total lag.
    Total,
    /// One partition.
    Partition {
        /// Topic.
        topic: String,
        /// Partition id.
        partition: i32,
    },
}

/// A limit that was exceeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LagBreach {
    /// What exceeded.
    #[serde(flatten)]
    pub scope: LagScope,
    /// Observed lag.
    pub lag: i64,
    /// The limit.
    pub threshold: i64,
}

/// Returns every limit `lag` exceeds (strictly greater), total first, then partitions in
/// order. A negative limit is an error.
pub fn check_lag(lag: &GroupLag, limits: &LagThresholds) -> Result<Vec<LagBreach>> {
    if [limits.total, limits.per_partition]
        .iter()
        .any(|t| t.is_some_and(|t| t < 0))
    {
        bail!("lag thresholds cannot be negative");
    }
    let mut out = Vec::new();
    if let Some(t) = limits.total
        && lag.total_lag > t
    {
        out.push(LagBreach {
            scope: LagScope::Total,
            lag: lag.total_lag,
            threshold: t,
        });
    }
    if let Some(t) = limits.per_partition {
        for p in lag.partitions.iter().filter(|p| p.lag > t) {
            out.push(LagBreach {
                scope: LagScope::Partition {
                    topic: p.topic.clone(),
                    partition: p.partition,
                },
                lag: p.lag,
                threshold: t,
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- topic config

/// One topic configuration entry; sensitive values are never included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicConfigEntry {
    /// Config name, e.g. `retention.ms`.
    pub name: String,
    /// Value.
    pub value: String,
    /// Where the value comes from (e.g. `dynamic_topic`, `default`).
    pub source: String,
    /// True when it is the broker default.
    pub is_default: bool,
    /// True when it cannot be changed.
    pub read_only: bool,
}

/// Retention and cleanup settings of a topic, parsed from its configs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Retention {
    /// `cleanup.policy`.
    pub cleanup_policy: Option<String>,
    /// `retention.ms` (None means keep forever, -1).
    pub retention_ms: Option<i64>,
    /// `retention.bytes` per partition (None means unlimited, -1).
    pub retention_bytes: Option<i64>,
    /// `segment.ms`.
    pub segment_ms: Option<i64>,
    /// `segment.bytes`.
    pub segment_bytes: Option<i64>,
    /// `max.message.bytes`.
    pub max_message_bytes: Option<i64>,
    /// `min.insync.replicas`.
    pub min_insync_replicas: Option<i64>,
    /// `retention.ms` as text such as `7d`, or `forever`.
    pub retention_human: Option<String>,
}

impl Retention {
    /// Reads the retention settings out of a config map (as in `TopicInfo::configs`).
    pub fn from_configs(c: &BTreeMap<String, String>) -> Self {
        let num = |k: &str| c.get(k).and_then(|v| v.trim().parse::<i64>().ok());
        let limit = |k: &str| num(k).filter(|v| *v >= 0);
        let ret_raw = num("retention.ms");
        Self {
            cleanup_policy: c.get("cleanup.policy").cloned(),
            retention_ms: ret_raw.filter(|v| *v >= 0),
            retention_bytes: limit("retention.bytes"),
            segment_ms: limit("segment.ms"),
            segment_bytes: limit("segment.bytes"),
            max_message_bytes: limit("max.message.bytes"),
            min_insync_replicas: limit("min.insync.replicas"),
            retention_human: ret_raw.map(|v| {
                if v < 0 {
                    "forever".to_string()
                } else {
                    human_duration_ms(v)
                }
            }),
        }
    }
}

/// Formats milliseconds as the largest exact-ish units, e.g. `7d`, `1d 12h`, `90s`.
pub fn human_duration_ms(ms: i64) -> String {
    if ms <= 0 {
        return "0s".into();
    }
    let mut secs = ms / 1000;
    if secs == 0 {
        return format!("{ms}ms");
    }
    let mut parts = Vec::new();
    for (unit, size) in [("d", 86_400), ("h", 3_600), ("m", 60), ("s", 1)] {
        if secs >= size {
            parts.push(format!("{}{unit}", secs / size));
            secs %= size;
        }
    }
    parts.truncate(2);
    parts.join(" ")
}

/// Converts an admin source name into the snake_case label used in [`TopicConfigEntry`].
pub(crate) fn source_label(debug_name: &str) -> String {
    let mut out = String::new();
    for (i, ch) in debug_name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// Errors when a topic config lookup returned nothing usable.
pub(crate) fn no_config(topic: &str) -> anyhow::Error {
    anyhow!("no configuration returned for topic {topic}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::JsonPathFilter;
    use crate::kafka::PartitionLag;

    fn m(partition: i32, offset: i64, ts: Option<i64>, value: &str) -> StreamMessage {
        StreamMessage {
            destination: "orders".into(),
            partition,
            offset,
            timestamp_ms: ts,
            key: Some(b"k".to_vec()),
            value: Some(value.as_bytes().to_vec()),
            headers: vec![("a".into(), b"1".to_vec())],
        }
    }

    fn contains(s: &str) -> MessageFilter {
        MessageFilter {
            contains: Some(s.into()),
            ..Default::default()
        }
    }

    fn feed(c: &SearchCollector, msgs: Vec<StreamMessage>) {
        let mut h = c.handler();
        for x in msgs {
            if h(x) == Flow::Stop {
                break;
            }
        }
    }

    #[test]
    fn validate_rejects_unbounded_or_empty() {
        assert!(
            SearchSpec::new("t", MessageFilter::default())
                .validate()
                .is_err()
        );
        let mut s = SearchSpec::new("t", contains("x"));
        s.max_scan = 0;
        assert!(s.validate().is_err());
        s.max_scan = SearchSpec::HARD_MAX_SCAN + 1;
        assert!(s.validate().is_err());
        let mut s = SearchSpec::new("t", contains("x"));
        s.range = SearchRange::Time {
            from: Some(5),
            to: Some(1),
        };
        assert!(s.validate().is_err());
        s.range = SearchRange::Offset {
            from: 5,
            to: Some(1),
        };
        assert!(s.validate().is_err());
        assert!(SearchSpec::new("t", contains("x")).validate().is_ok());
    }

    #[test]
    fn consume_spec_starts_where_the_range_does() {
        let mut s = SearchSpec::new("t", contains("x"));
        assert_eq!(s.consume_spec().start, StartPosition::Earliest);
        s.range = SearchRange::Time {
            from: Some(10),
            to: None,
        };
        assert_eq!(s.consume_spec().start, StartPosition::Timestamp(10));
        s.range = SearchRange::Offset {
            from: 3,
            to: Some(9),
        };
        let c = s.consume_spec();
        assert_eq!(c.start, StartPosition::Offset(3));
        assert!(!c.commit && c.group.is_none() && c.stop_at_end);
    }

    #[test]
    fn finds_text_and_jsonpath_hits_within_time_range() {
        let mut spec = SearchSpec::new("orders", contains("needle"));
        spec.range = SearchRange::Time {
            from: Some(100),
            to: Some(200),
        };
        let c = SearchCollector::new(spec).unwrap();
        feed(
            &c,
            vec![
                m(0, 0, Some(50), "needle early"),
                m(0, 1, Some(150), "needle in range"),
                m(1, 0, Some(160), "hay"),
                m(1, 1, Some(300), "needle late"),
            ],
        );
        let r = c.finish(false);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].offset, 1);
        assert_eq!(r.scanned, 4);
        assert_eq!(r.stopped, SearchStop::Exhausted);

        let spec = SearchSpec::new(
            "orders",
            MessageFilter {
                jsonpath: Some(JsonPathFilter::new("$.n", Some("2")).unwrap()),
                ..Default::default()
            },
        );
        let c = SearchCollector::new(spec).unwrap();
        feed(
            &c,
            vec![m(0, 0, None, r#"{"n":1}"#), m(2, 0, None, r#"{"n":2}"#)],
        );
        assert_eq!(c.finish(false).hits[0].partition, 2);
    }

    #[test]
    fn offset_range_is_inclusive() {
        let mut spec = SearchSpec::new("orders", contains("x"));
        spec.range = SearchRange::Offset {
            from: 2,
            to: Some(3),
        };
        let c = SearchCollector::new(spec).unwrap();
        feed(&c, (0..6).map(|o| m(0, o, None, "x")).collect());
        let offs: Vec<i64> = c.finish(false).hits.iter().map(|h| h.offset).collect();
        assert_eq!(offs, vec![2, 3]);
    }

    #[test]
    fn scan_cap_is_hard_and_reported() {
        let mut spec = SearchSpec::new("orders", contains("zzz"));
        spec.max_scan = 3;
        let c = SearchCollector::new(spec).unwrap();
        feed(&c, (0..10).map(|o| m(0, o, None, "hay")).collect());
        let r = c.finish(false);
        assert_eq!(r.scanned, 3);
        assert_eq!(r.stopped, SearchStop::ScanCap);
    }

    #[test]
    fn hit_cap_stops_early() {
        let mut spec = SearchSpec::new("orders", contains("x"));
        spec.max_hits = 2;
        let c = SearchCollector::new(spec).unwrap();
        feed(&c, (0..10).map(|o| m(0, o, None, "x")).collect());
        let r = c.finish(false);
        assert_eq!(r.hits.len(), 2);
        assert_eq!(r.stopped, SearchStop::HitCap);
    }

    #[test]
    fn explicit_partitions_stop_once_all_are_past_the_end() {
        let mut spec = SearchSpec::new("orders", contains("x"));
        spec.partitions = Some(vec![0, 1]);
        spec.range = SearchRange::Offset {
            from: 0,
            to: Some(1),
        };
        let c = SearchCollector::new(spec).unwrap();
        let mut h = c.handler();
        assert_eq!(h(m(0, 2, None, "x")), Flow::Continue);
        assert_eq!(h(m(1, 5, None, "x")), Flow::Stop);
        assert_eq!(c.finish(false).scanned, 2);
    }

    #[test]
    fn timeout_is_reported() {
        let c = SearchCollector::new(SearchSpec::new("t", contains("x"))).unwrap();
        assert_eq!(c.finish(true).stopped, SearchStop::TimedOut);
    }

    #[test]
    fn diff_json_values_structurally() {
        let a = m(
            0,
            0,
            None,
            r#"{"id":1,"tags":["a","b"],"gone":true,"n":{"x":1}}"#,
        );
        let b = m(0, 1, None, r#"{"id":2,"tags":["a"],"new":1,"n":{"x":1}}"#);
        let d = diff_messages(&a, &b);
        assert!(d.structural && !d.key_changed && d.headers.is_empty());
        let by: BTreeMap<&str, ChangeKind> =
            d.value.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(by["$.id"], ChangeKind::Changed);
        assert_eq!(by["$.tags[1]"], ChangeKind::Removed);
        assert_eq!(by["$.gone"], ChangeKind::Removed);
        assert_eq!(by["$.new"], ChangeKind::Added);
        assert_eq!(d.value.len(), 4);
        assert!(!d.is_identical());
    }

    #[test]
    fn diff_identical_and_key_header_changes() {
        let a = m(0, 0, None, r#"{"a":1}"#);
        assert!(diff_messages(&a, &a.clone()).is_identical());
        let mut b = a.clone();
        b.key = Some(b"other".to_vec());
        b.headers = vec![("a".into(), b"2".to_vec()), ("z".into(), b"9".to_vec())];
        let d = diff_messages(&a, &b);
        assert!(d.key_changed);
        assert_eq!(d.headers.len(), 2);
        assert_eq!(d.headers[0].kind, ChangeKind::Changed);
        assert_eq!(d.headers[1].kind, ChangeKind::Added);
        assert_eq!(d.headers[1].right, Some(vec!["9".to_string()]));
    }

    #[test]
    fn diff_non_json_and_tombstones() {
        let a = m(0, 0, None, "plain one");
        let b = m(0, 0, None, "plain two");
        let d = diff_messages(&a, &b);
        assert!(!d.structural);
        assert_eq!(d.value.len(), 1);
        let mut t = b.clone();
        t.value = None;
        let d = diff_messages(&b, &t);
        assert_eq!(d.value[0].kind, ChangeKind::Removed);
    }

    #[test]
    fn diff_truncates() {
        let big = |off: i64| {
            let items: Vec<String> = (0..600).map(|i| (i + off).to_string()).collect();
            m(0, 0, None, &format!("[{}]", items.join(",")))
        };
        let d = diff_messages(&big(0), &big(1));
        assert_eq!(d.value.len(), MessageDiff::MAX_CHANGES);
        assert!(d.truncated);
    }

    #[test]
    fn a_full_diff_builds_no_more_changes() {
        let change = || ValueChange {
            path: "$".into(),
            kind: ChangeKind::Changed,
            left: None,
            right: None,
        };
        let mut out = vec![change(); MessageDiff::MAX_CHANGES];
        let mut truncated = false;
        push_change(&mut out, &mut truncated, || {
            panic!("built a dropped change")
        });
        assert!(truncated);
    }

    #[test]
    fn replay_copies_and_adjusts() {
        let src = m(2, 41, Some(1), "payload");
        let opts = ReplayOptions {
            destination: "orders-dlq".into(),
            keep_headers: true,
            add_headers: vec![("x".into(), b"y".to_vec())],
            mark_source: true,
            partition: Some(1),
            count: 0,
            ..Default::default()
        };
        let p = build_replay(&src, &opts).unwrap();
        assert_eq!(p.destination, "orders-dlq");
        assert_eq!(p.key.as_deref(), Some(&b"k"[..]));
        assert_eq!(p.value, src.value);
        assert_eq!(p.count, 1);
        assert_eq!(p.partition, Some(1));
        assert_eq!(p.headers.len(), 3);
        assert_eq!(p.headers[2].1, b"orders/2/41".to_vec());
    }

    #[test]
    fn replay_key_and_header_handling() {
        let src = m(0, 0, None, "v");
        let mut o = ReplayOptions {
            destination: "other".into(),
            keep_headers: true,
            drop_headers: vec!["a".into()],
            key: ReplayKey::Drop,
            ..Default::default()
        };
        let p = build_replay(&src, &o).unwrap();
        assert!(p.key.is_none() && p.headers.is_empty());
        o.key = ReplayKey::Set(b"new".to_vec());
        o.keep_headers = false;
        let p = build_replay(&src, &o).unwrap();
        assert_eq!(p.key.as_deref(), Some(&b"new"[..]));
        assert!(p.headers.is_empty());
    }

    #[test]
    fn replay_guards() {
        let src = m(0, 0, None, "v");
        let mut o = ReplayOptions::default();
        assert!(build_replay(&src, &o).is_err());
        o.destination = "orders".into();
        assert!(build_replay(&src, &o).is_err());
        o.allow_same_topic = true;
        assert!(build_replay(&src, &o).is_ok());
        o.count = MAX_REPLAY_COUNT + 1;
        assert!(build_replay(&src, &o).is_err());
        o.count = 1;
        o.partition = Some(-1);
        assert!(build_replay(&src, &o).is_err());
    }

    fn lag(parts: &[(&str, i32, i64)]) -> GroupLag {
        let partitions: Vec<PartitionLag> = parts
            .iter()
            .map(|(t, p, l)| PartitionLag {
                topic: (*t).into(),
                partition: *p,
                committed: Some(0),
                end: *l,
                lag: *l,
            })
            .collect();
        GroupLag {
            group: "g".into(),
            state: "Stable".into(),
            total_lag: partitions.iter().map(|p| p.lag).sum(),
            partitions,
        }
    }

    #[test]
    fn lag_breaches() {
        let l = lag(&[("t", 0, 5), ("t", 1, 50), ("t", 2, 10)]);
        let b = check_lag(
            &l,
            &LagThresholds {
                total: Some(60),
                per_partition: Some(10),
            },
        )
        .unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].scope, LagScope::Total);
        assert_eq!(b[0].lag, 65);
        assert_eq!(
            b[1].scope,
            LagScope::Partition {
                topic: "t".into(),
                partition: 1
            }
        );
        assert!(check_lag(&l, &LagThresholds::default()).unwrap().is_empty());
        for (total, per_partition) in [(Some(-1), None), (None, Some(-1))] {
            let limits = LagThresholds {
                total,
                per_partition,
            };
            assert!(check_lag(&l, &limits).is_err());
        }
        let eq = check_lag(
            &l,
            &LagThresholds {
                total: Some(65),
                per_partition: Some(50),
            },
        )
        .unwrap();
        assert!(eq.is_empty());
    }

    #[test]
    fn retention_parsing() {
        let c: BTreeMap<String, String> = [
            ("retention.ms", "604800000"),
            ("retention.bytes", "-1"),
            ("cleanup.policy", "delete"),
            ("segment.bytes", "1073741824"),
            ("min.insync.replicas", "2"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let r = Retention::from_configs(&c);
        assert_eq!(r.retention_ms, Some(604_800_000));
        assert_eq!(r.retention_human.as_deref(), Some("7d"));
        assert_eq!(r.retention_bytes, None);
        assert_eq!(r.cleanup_policy.as_deref(), Some("delete"));
        assert_eq!(r.min_insync_replicas, Some(2));
        let mut f = BTreeMap::new();
        f.insert("retention.ms".to_string(), "-1".to_string());
        let r = Retention::from_configs(&f);
        assert_eq!(r.retention_ms, None);
        assert_eq!(r.retention_human.as_deref(), Some("forever"));
        assert_eq!(
            Retention::from_configs(&BTreeMap::new()),
            Retention::default()
        );
    }

    #[test]
    fn durations_and_labels() {
        assert_eq!(human_duration_ms(129_600_000), "1d 12h");
        assert_eq!(human_duration_ms(90_000), "1m 30s");
        assert_eq!(human_duration_ms(500), "500ms");
        assert_eq!(source_label("DynamicTopic"), "dynamic_topic");
        assert_eq!(source_label("Default"), "default");
    }

    #[test]
    fn a_time_range_does_not_end_at_the_first_later_timestamp() {
        let mut spec = SearchSpec::new("orders", contains("x"));
        spec.partitions = Some(vec![0]);
        spec.range = SearchRange::Time {
            from: None,
            to: Some(200),
        };
        let c = SearchCollector::new(spec).unwrap();
        feed(&c, vec![m(0, 0, Some(300), "x"), m(0, 1, Some(150), "x")]);
        assert_eq!(c.finish(false).hits.len(), 1);
    }

    #[test]
    fn validate_rejects_negative_timestamps_and_huge_hit_caps() {
        let mut s = SearchSpec::new("t", contains("x"));
        for (from, to) in [(Some(-1), None), (None, Some(-2))] {
            s.range = SearchRange::Time { from, to };
            assert!(s.validate().is_err());
        }
        let mut s = SearchSpec::new("t", contains("x"));
        s.max_hits = usize::MAX;
        assert!(s.validate().is_err());
    }

    #[test]
    fn hits_are_capped_in_bytes() {
        let c = SearchCollector::new(SearchSpec::new("t", contains("x"))).unwrap();
        let big = "x".repeat(1024 * 1024);
        feed(&c, (0..100).map(|o| m(0, o, None, &big)).collect());
        let r = c.finish(false);
        assert!(r.hits.len() <= 64, "{}", r.hits.len());
    }

    #[test]
    fn diff_tells_binary_headers_apart() {
        let mut a = m(0, 0, None, "v");
        let mut b = a.clone();
        a.headers = vec![("h".into(), vec![0xff])];
        b.headers = vec![("h".into(), vec![0xfe])];
        let d = diff_messages(&a, &b);
        assert_eq!(d.headers.len(), 1);
        assert_ne!(d.headers[0].left, d.headers[0].right);
    }

    #[test]
    fn diff_keeps_repeated_headers_apart_from_one_with_a_comma() {
        let mut a = m(0, 0, None, "v");
        let mut b = a.clone();
        a.headers = vec![("h".into(), b"a, b".to_vec())];
        b.headers = vec![("h".into(), b"a".to_vec()), ("h".into(), b"b".to_vec())];
        let d = diff_messages(&a, &b);
        assert_ne!(d.headers[0].left, d.headers[0].right);
    }
}
