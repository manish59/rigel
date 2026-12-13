//! Publish clients kept between runs (Redis, MQTT, AMQP, NATS, Kafka producers).
//!
//! Connecting to a broker costs more than the publish itself, so a client that finished a
//! publish goes back here and the next publish through the same resolved settings leases it.
//! A client is used by one publish at a time (a second concurrent publish connects its own),
//! so no state is ever shared between two runs at once.
//!
//! The key holds the project and environment, the kind and a hash of every resolved setting
//! including credentials; only the hash is kept, never a value. Policy checks (production
//! publish, `allow_publish`, the host guard) run before a client is leased, on every call.
//! Consumers are not kept: a listener's position and consumer group belong to its run.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rigel_messaging::amqp::AmqpClient;
use rigel_messaging::mqtt::MqttClient;
use rigel_messaging::nats::NatsClient;
use rigel_queues::redis_client::RedisClient;
use rigel_stream::kafka::KafkaClient;

/// Most idle clients kept in all; the least recently used goes first.
const POOL_TOTAL: usize = 16;
/// Most idle clients kept per key.
const POOL_PER_KEY: usize = 2;
/// Idle limit for clients that reconnect by themselves (Kafka, NATS) or can be pinged (Redis).
const IDLE_LONG: Duration = Duration::from_secs(600);
/// Idle limit for clients that cannot tell they were dropped (MQTT, AMQP).
const IDLE_SHORT: Duration = Duration::from_secs(30);
/// A Redis client idle longer than this is pinged before reuse.
const PING_AFTER: Duration = Duration::from_secs(5);
/// Longest a ping or a close may take.
const QUICK: Duration = Duration::from_secs(3);

/// What identifies a kept client.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientKey {
    /// Project and environment (`pool_scope`).
    scope: String,
    kind: &'static str,
    /// Hash of the resolved settings, credentials included.
    fingerprint: u64,
}

impl ClientKey {
    /// The key of a client whose settings are already hashed to `fingerprint`.
    pub fn with_fingerprint(scope: &str, kind: &'static str, fingerprint: u64) -> Self {
        Self {
            scope: scope.to_owned(),
            kind,
            fingerprint,
        }
    }

    /// The key of a `kind` client opened with `settings` under `scope`. Only a hash of the
    /// settings is kept.
    pub fn new(scope: &str, kind: &'static str, settings: &toml::Table) -> Self {
        let mut h = DefaultHasher::new();
        settings.to_string().hash(&mut h);
        Self {
            scope: scope.to_owned(),
            kind,
            fingerprint: h.finish(),
        }
    }
}

/// A connected publish client.
pub enum Client {
    /// Redis (multiplexed connection).
    Redis(RedisClient),
    /// MQTT.
    Mqtt(MqttClient),
    /// AMQP (one channel with publisher confirms).
    Amqp(AmqpClient),
    /// NATS.
    Nats(NatsClient),
    /// Kafka; the producer inside is kept by the client.
    Kafka(KafkaClient),
}

impl Client {
    fn idle_limit(&self) -> Duration {
        match self {
            Self::Mqtt(_) | Self::Amqp(_) => IDLE_SHORT,
            _ => IDLE_LONG,
        }
    }

    async fn close(self) {
        let _ = tokio::time::timeout(QUICK, async {
            match self {
                Self::Amqp(c) => c.close().await,
                Self::Mqtt(c) => c.disconnect().await,
                // Dropping closes these (the Kafka producer on the blocking pool).
                Self::Redis(_) | Self::Nats(_) | Self::Kafka(_) => {}
            }
        })
        .await;
    }
}

struct Entry {
    key: ClientKey,
    client: Client,
    at: Instant,
}

/// Remove and return the clients of `v` that have been idle past their limit.
fn drain_expired(v: &mut Vec<Entry>) -> Vec<Client> {
    let mut stale = Vec::new();
    let mut i = 0;
    while i < v.len() {
        if v[i].at.elapsed() >= v[i].client.idle_limit() {
            stale.push(v.remove(i).client);
        } else {
            i += 1;
        }
    }
    stale
}

/// Idle publish clients shared by the runs of one process.
#[derive(Default)]
pub struct MessagePool {
    idle: Mutex<Vec<Entry>>,
    opened: AtomicU64,
    reused: AtomicU64,
}

impl MessagePool {
    /// An empty pool.
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::default()
    }

    /// How many idle clients are held.
    pub fn idle_count(&self) -> usize {
        self.idle.lock().map_or(0, |v| v.len())
    }

    /// How many times a call had to connect.
    pub fn opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }

    /// How many times a call reused a kept client.
    pub fn reused(&self) -> u64 {
        self.reused.load(Ordering::Relaxed)
    }

    /// Make every idle client look `by` older (tests of the idle limits).
    #[cfg(test)]
    fn age_all(&self, by: Duration) {
        if let Ok(mut v) = self.idle.lock() {
            for e in v.iter_mut() {
                e.at = e.at.checked_sub(by).unwrap_or(e.at);
            }
        }
    }

    pub(crate) fn count_open(&self) {
        self.opened.fetch_add(1, Ordering::Relaxed);
    }

    /// Lease the kept client for `key`, if one is alive. Expired and dead ones are closed.
    pub(crate) async fn take(&self, key: &ClientKey) -> Option<Client> {
        loop {
            let (found, stale) = self.pop(key);
            for c in stale {
                c.close().await;
            }
            let (client, at) = found?;
            if self.alive(&client, at).await {
                self.reused.fetch_add(1, Ordering::Relaxed);
                return Some(client);
            }
            client.close().await;
        }
    }

    /// Remove the newest idle client for `key` and every expired one.
    fn pop(&self, key: &ClientKey) -> (Option<(Client, Instant)>, Vec<Client>) {
        let Ok(mut v) = self.idle.lock() else {
            return (None, Vec::new());
        };
        let stale = drain_expired(&mut v);
        let found = v
            .iter()
            .rposition(|e| &e.key == key)
            .map(|i| v.remove(i))
            .map(|e| (e.client, e.at));
        (found, stale)
    }

    async fn alive(&self, c: &Client, at: Instant) -> bool {
        match c {
            Client::Redis(r) if at.elapsed() > PING_AFTER => {
                tokio::time::timeout(QUICK, r.command(&["PING".to_owned()]))
                    .await
                    .is_ok_and(|x| x.is_ok())
            }
            _ => true,
        }
    }

    /// Keep `client` for the next publish with `key`. Whatever the pool cannot hold (the key
    /// is full, or the pool is over its cap: the least recently used goes) is closed.
    pub(crate) async fn put(&self, key: ClientKey, client: Client) {
        let mut out = Vec::new();
        match self.idle.lock() {
            Ok(mut v) => {
                out.extend(drain_expired(&mut v));
                if v.iter().filter(|e| e.key == key).count() >= POOL_PER_KEY {
                    out.push(client);
                } else {
                    v.push(Entry {
                        key,
                        client,
                        at: Instant::now(),
                    });
                    while v.len() > POOL_TOTAL {
                        out.push(v.remove(0).client);
                    }
                }
            }
            Err(_) => out.push(client),
        }
        for c in out {
            c.close().await;
        }
    }

    /// Close every kept client whose project or environment is not `scope` (a project or
    /// environment switch: the old ones will not be asked for again soon).
    pub async fn evict_other_than(&self, scope: &str) {
        let gone: Vec<Client> = match self.idle.lock() {
            Ok(mut v) => {
                let mut gone = drain_expired(&mut v);
                let (keep, other): (Vec<_>, Vec<_>) =
                    v.drain(..).partition(|e| e.key.scope == scope);
                *v = keep;
                gone.extend(other.into_iter().map(|e| e.client));
                gone
            }
            Err(_) => Vec::new(),
        };
        for c in gone {
            c.close().await;
        }
    }

    /// Close the clients past their idle limit (the desktop calls this on a timer, so
    /// nothing stays open long after the last run).
    pub async fn sweep(&self) {
        let gone = self
            .idle
            .lock()
            .map(|mut v| drain_expired(&mut v))
            .unwrap_or_default();
        for c in gone {
            c.close().await;
        }
    }

    /// Close every kept client (the project closed, the app is quitting).
    pub async fn close_idle(&self) {
        let all: Vec<Client> = self
            .idle
            .lock()
            .map(|mut v| v.drain(..).map(|e| e.client).collect())
            .unwrap_or_default();
        for c in all {
            c.close().await;
        }
    }
}

impl std::fmt::Debug for MessagePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MessagePool({} idle)", self.idle_count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &str) -> toml::Table {
        s.parse().unwrap()
    }

    fn kept() -> Client {
        // A Kafka client builds without a broker: it connects on first use.
        let p = rigel_stream::config::KafkaProfile {
            brokers: "127.0.0.1:1".into(),
            ..Default::default()
        };
        Client::Kafka(KafkaClient::new(&p).unwrap())
    }

    #[test]
    fn the_key_changes_with_any_setting_and_never_holds_one() {
        let a = ClientKey::new(
            "p|dev",
            "redis",
            &table("url = \"redis://h\"\npassword = \"s3cr3t\""),
        );
        let b = ClientKey::new(
            "p|dev",
            "redis",
            &table("url = \"redis://h\"\npassword = \"other\""),
        );
        let same = ClientKey::new(
            "p|dev",
            "redis",
            &table("url = \"redis://h\"\npassword = \"s3cr3t\""),
        );
        assert_ne!(a, b, "a changed password is another client");
        assert_eq!(a, same);
        assert_ne!(
            a,
            ClientKey::new(
                "p|prod",
                "redis",
                &table("url = \"redis://h\"\npassword = \"s3cr3t\"")
            )
        );
        assert!(!format!("{a:?}").contains("s3cr3t"));
    }

    #[tokio::test]
    async fn a_kept_client_is_leased_once_and_counts_as_reuse() {
        let pool = MessagePool::new();
        let key = ClientKey::new("s", "kafka", &table("a = 1"));
        assert!(pool.take(&key).await.is_none());
        pool.put(key.clone(), kept()).await;
        assert_eq!(pool.idle_count(), 1);
        assert!(pool.take(&key).await.is_some());
        assert!(pool.take(&key).await.is_none(), "leased: not shared");
        assert_eq!(pool.reused(), 1);
    }

    #[tokio::test]
    async fn the_pool_is_bounded_per_key_and_in_total() {
        let pool = MessagePool::new();
        let one = ClientKey::new("s", "kafka", &table("a = 1"));
        for _ in 0..5 {
            pool.put(one.clone(), kept()).await;
        }
        assert_eq!(pool.idle_count(), POOL_PER_KEY);
        for i in 0..40 {
            pool.put(
                ClientKey::new("s", "kafka", &table(&format!("a = {}", i + 10))),
                kept(),
            )
            .await;
        }
        assert!(pool.idle_count() <= POOL_TOTAL);
    }

    #[tokio::test]
    async fn an_idle_client_expires() {
        let pool = MessagePool::new();
        let key = ClientKey::new("s", "kafka", &table("a = 1"));
        pool.put(key.clone(), kept()).await;
        pool.age_all(IDLE_LONG + Duration::from_secs(1));
        assert!(pool.take(&key).await.is_none());
        assert_eq!(pool.idle_count(), 0, "the expired client was closed");
    }

    #[tokio::test]
    async fn a_sweep_closes_expired_clients_only() {
        let pool = MessagePool::new();
        pool.put(ClientKey::new("s", "kafka", &table("a = 1")), kept())
            .await;
        pool.sweep().await;
        assert_eq!(pool.idle_count(), 1, "fresh ones stay");
        pool.age_all(IDLE_LONG + Duration::from_secs(1));
        pool.sweep().await;
        assert_eq!(pool.idle_count(), 0);
        // put sweeps too: an expired entry does not take a slot.
        pool.put(ClientKey::new("s", "kafka", &table("a = 2")), kept())
            .await;
        pool.age_all(IDLE_LONG + Duration::from_secs(1));
        pool.put(ClientKey::new("s", "kafka", &table("a = 3")), kept())
            .await;
        assert_eq!(pool.idle_count(), 1);
    }

    #[tokio::test]
    async fn a_switch_or_close_drops_what_was_kept() {
        let pool = MessagePool::new();
        let dev = ClientKey::new("p|dev", "kafka", &table("a = 1"));
        let prod = ClientKey::new("p|prod", "kafka", &table("a = 1"));
        pool.put(dev.clone(), kept()).await;
        pool.put(prod.clone(), kept()).await;
        pool.evict_other_than("p|dev").await;
        assert!(pool.take(&prod).await.is_none());
        assert!(pool.take(&dev).await.is_some());
        pool.put(dev, kept()).await;
        pool.close_idle().await;
        assert_eq!(pool.idle_count(), 0);
    }
}
