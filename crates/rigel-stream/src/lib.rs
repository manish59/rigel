//! Event-streaming clients. Kafka is implemented; other brokers (MQTT, AMQP,
//! NATS, Redis streams, cloud queues) plug in by implementing [`StreamClient`].

pub mod config;
pub mod filter;
pub mod insight;
pub mod kafka;
pub mod localhost;
pub mod msk_iam;
pub mod pipeline;
pub mod registry;

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;

/// A message read from a broker, undecoded.
#[derive(Debug, Clone, Serialize)]
pub struct StreamMessage {
    /// Topic / queue / subject the message came from.
    pub destination: String,
    /// Partition (0 for brokers without partitions).
    pub partition: i32,
    /// Position within the partition.
    pub offset: i64,
    /// Broker or producer timestamp in epoch milliseconds.
    pub timestamp_ms: Option<i64>,
    /// Message key.
    pub key: Option<Vec<u8>>,
    /// Message payload (`None` for tombstones).
    pub value: Option<Vec<u8>>,
    /// Headers in order (duplicates allowed).
    pub headers: Vec<(String, Vec<u8>)>,
}

/// Whether a consume handler wants more messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep reading.
    Continue,
    /// Stop after this message.
    Stop,
}

/// Where a consume starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartPosition {
    /// First retained message.
    Earliest,
    /// Only new messages.
    Latest,
    /// A specific offset in every selected partition.
    Offset(i64),
    /// First message at or after this epoch-millisecond timestamp.
    Timestamp(i64),
}

/// What to consume and when to stop.
#[derive(Debug, Clone)]
pub struct ConsumeSpec {
    /// Topic to read.
    pub destination: String,
    /// Starting position.
    pub start: StartPosition,
    /// Restrict to these partitions (all when `None`).
    pub partitions: Option<Vec<i32>>,
    /// Consumer group id. Without one a throwaway id is used and nothing is committed.
    pub group: Option<String>,
    /// Commit offsets of handled messages (requires `group`).
    pub commit: bool,
    /// Stop once every partition has reached the end as it was when we started.
    pub stop_at_end: bool,
    /// Stop after this long.
    pub max_duration: Option<Duration>,
}

/// Where a bounded read ends on each partition (see [`StreamClient::consume_bounded`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadUntil {
    /// The last offset wanted.
    Offset(i64),
    /// The last epoch-millisecond timestamp wanted. Producer timestamps may be out of
    /// order, so a partition ends only after [`ReadUntil::PAST_END_RUN`] messages in a
    /// row are more than [`ReadUntil::TIME_SKEW_MS`] later, or at its end.
    Timestamp(i64),
}

impl ReadUntil {
    /// How much later than the wanted timestamp a message must be to count towards
    /// ending its partition.
    pub const TIME_SKEW_MS: i64 = 5 * 60 * 1000;
    /// How many such messages in a row end a partition.
    pub const PAST_END_RUN: u32 = 1_000;
}

/// Outcome of a consume run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConsumeSummary {
    /// Messages handed to the handler.
    pub received: u64,
    /// True when the run ended because of the duration limit.
    pub timed_out: bool,
}

/// A message to produce.
#[derive(Debug, Clone, Default)]
pub struct ProduceSpec {
    /// Destination topic.
    pub destination: String,
    /// Message key.
    pub key: Option<Vec<u8>>,
    /// Message payload.
    pub value: Option<Vec<u8>>,
    /// Headers.
    pub headers: Vec<(String, Vec<u8>)>,
    /// Explicit partition (broker-chosen when `None`).
    pub partition: Option<i32>,
    /// Number of copies to send (at least 1).
    pub count: u32,
}

/// Where a produced message landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProduceReport {
    /// Partition written to.
    pub partition: i32,
    /// Offset assigned.
    pub offset: i64,
}

/// Outcome of producing one [`ProduceSpec`]; memory stays constant however large `count` is.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProduceSummary {
    /// Messages delivered.
    pub count: u64,
    /// First delivery report.
    pub first: Option<ProduceReport>,
    /// Last delivery report.
    pub last: Option<ProduceReport>,
    /// The first [`ProduceSummary::SAMPLE`] reports, in delivery order.
    pub sample: Vec<ProduceReport>,
}

impl ProduceSummary {
    /// How many individual reports are retained.
    pub const SAMPLE: usize = 20;

    /// Records one delivery.
    pub fn record(&mut self, r: ProduceReport) {
        self.count += 1;
        if self.first.is_none() {
            self.first = Some(r.clone());
        }
        if self.sample.len() < Self::SAMPLE {
            self.sample.push(r.clone());
        }
        self.last = Some(r);
    }
}

/// A readable destination (topic) with its partition count.
#[derive(Debug, Clone, Serialize)]
pub struct Destination {
    /// Name.
    pub name: String,
    /// Number of partitions.
    pub partitions: usize,
}

/// Handler invoked for each consumed message, on a blocking thread.
pub type MessageHandler = Box<dyn FnMut(StreamMessage) -> Flow + Send>;

/// Common surface every event-streaming backend implements.
pub trait StreamClient {
    /// Lists destinations (topics).
    fn list_destinations(&self) -> impl Future<Output = Result<Vec<Destination>>> + Send;
    /// Reads messages, passing each to `handler` until it stops or a limit hits.
    fn consume(
        &self,
        spec: ConsumeSpec,
        handler: MessageHandler,
    ) -> impl Future<Output = Result<ConsumeSummary>> + Send;
    /// Like [`Self::consume`], but each partition stops at `until`. A client that cannot
    /// bound its partitions reads as `consume` does, so the handler must still filter.
    fn consume_bounded(
        &self,
        spec: ConsumeSpec,
        until: Option<ReadUntil>,
        handler: MessageHandler,
    ) -> impl Future<Output = Result<ConsumeSummary>> + Send {
        let _ = until;
        self.consume(spec, handler)
    }
    /// Produces `spec.count` copies of a message.
    fn produce(&self, spec: ProduceSpec) -> impl Future<Output = Result<ProduceSummary>> + Send;
}
