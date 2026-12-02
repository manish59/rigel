//! The shared, bounded capture store with queries and change notification.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::model::{Channel, Item, Payload};

/// Store limits and persistence.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// Keep at most this many items; the oldest are evicted first.
    pub max_items: usize,
    /// Largest accepted message / body in bytes (enforced by the servers).
    pub max_message_bytes: usize,
    /// Append every item to `<dir>/capture.jsonl` and reload it on start.
    pub persist_dir: Option<PathBuf>,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            max_items: 1000,
            max_message_bytes: 10 * 1024 * 1024,
            persist_dir: None,
        }
    }
}

/// Which items a query selects. Every set field must match.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Only this channel.
    pub channel: Option<Channel>,
    /// Only items of this run.
    pub run_id: Option<String>,
    /// Recipient contains this (case-insensitive): mail To/Cc/Bcc/envelope, SMS `to`.
    pub to: Option<String>,
    /// Sender contains this (case-insensitive).
    pub from: Option<String>,
    /// Mail subject matches this regex.
    pub subject: Option<Regex>,
    /// Webhook path: exact, or a prefix when the pattern ends with `*`.
    pub path: Option<String>,
    /// Webhook method (case-insensitive).
    pub method: Option<String>,
    /// Received at or after this time (ms since epoch).
    pub since_ms: Option<u64>,
    /// Received at or before this time (ms since epoch).
    pub until_ms: Option<u64>,
    /// Only items with an id greater than this.
    pub after_id: Option<u64>,
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

impl Filter {
    /// Whether `item` satisfies every set field.
    pub fn matches(&self, item: &Item) -> bool {
        if self.channel.is_some_and(|c| c != item.channel()) {
            return false;
        }
        if self
            .run_id
            .as_ref()
            .is_some_and(|r| item.run_id.as_ref() != Some(r))
        {
            return false;
        }
        if self.since_ms.is_some_and(|t| item.received_ms < t)
            || self.until_ms.is_some_and(|t| item.received_ms > t)
            || self.after_id.is_some_and(|i| item.id <= i)
        {
            return false;
        }
        match &item.payload {
            Payload::Mail(m) => {
                if let Some(to) = &self.to {
                    let hit = m.envelope_to.iter().any(|a| contains_ci(a, to))
                        || m.to
                            .iter()
                            .chain(&m.cc)
                            .chain(&m.bcc)
                            .any(|b| contains_ci(&b.address, to));
                    if !hit {
                        return false;
                    }
                }
                if let Some(from) = &self.from {
                    let hit = contains_ci(&m.envelope_from, from)
                        || m.from.iter().any(|b| contains_ci(&b.address, from));
                    if !hit {
                        return false;
                    }
                }
                if self
                    .subject
                    .as_ref()
                    .is_some_and(|r| !r.is_match(&m.subject))
                {
                    return false;
                }
                self.path.is_none() && self.method.is_none()
            }
            Payload::Webhook(w) => {
                if self.to.is_some() || self.from.is_some() || self.subject.is_some() {
                    return false;
                }
                if let Some(p) = &self.path {
                    let ok = match p.strip_suffix('*') {
                        Some(prefix) => w.path.starts_with(prefix),
                        None => &w.path == p,
                    };
                    if !ok {
                        return false;
                    }
                }
                self.method
                    .as_ref()
                    .is_none_or(|m| w.method.eq_ignore_ascii_case(m))
            }
            Payload::Sms(s) => {
                if self.to.as_ref().is_some_and(|t| !contains_ci(&s.to, t)) {
                    return false;
                }
                if self
                    .from
                    .as_ref()
                    .is_some_and(|f| !s.from.as_deref().is_some_and(|v| contains_ci(v, f)))
                {
                    return false;
                }
                self.subject.is_none() && self.path.is_none() && self.method.is_none()
            }
        }
    }

    /// Build a filter from the JSON a script passes (`{to, from, subject, path,
    /// method, runOnly, since, until}`). `current_run` is used when `runOnly` is true.
    pub fn from_json(
        channel: Channel,
        v: &Value,
        current_run: Option<&str>,
    ) -> Result<Self, String> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        let mut f = Filter {
            channel: Some(channel),
            to: s("to"),
            from: s("from"),
            path: s("path"),
            method: s("method"),
            since_ms: n("since"),
            until_ms: n("until"),
            after_id: n("afterId"),
            run_id: s("runId"),
            ..Filter::default()
        };
        if let Some(re) = s("subject") {
            f.subject = Some(Regex::new(&re).map_err(|e| format!("invalid subject regex: {e}"))?);
        }
        if v.get("runOnly").and_then(Value::as_bool) == Some(true) {
            f.run_id = Some(
                current_run
                    .ok_or("runOnly needs a run id (use `rigel run --capture`)")?
                    .to_owned(),
            );
        }
        Ok(f)
    }
}

#[derive(Debug)]
struct Inner {
    items: VecDeque<Arc<Item>>,
    next_id: u64,
    persist: Option<std::fs::File>,
}

/// Thread-safe capture store. Cheap to share through an `Arc`.
#[derive(Debug)]
pub struct CaptureStore {
    cfg: StoreConfig,
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Arc<Item>>,
}

/// Current time in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl CaptureStore {
    /// A store without persistence.
    pub fn new(cfg: StoreConfig) -> Arc<Self> {
        Self::open(cfg)
            .unwrap_or_else(|_| Self::build(StoreConfig::default(), VecDeque::new(), 1, None))
    }

    /// A store; loads and compacts `<persist_dir>/capture.jsonl` when set.
    pub fn open(cfg: StoreConfig) -> std::io::Result<Arc<Self>> {
        let mut items = VecDeque::new();
        let mut next_id = 1;
        let mut file = None;
        if let Some(dir) = &cfg.persist_dir {
            std::fs::create_dir_all(dir)?;
            let path = dir.join("capture.jsonl");
            if let Ok(text) = std::fs::read_to_string(&path) {
                for line in text.lines() {
                    if let Ok(item) = serde_json::from_str::<Item>(line) {
                        next_id = next_id.max(item.id + 1);
                        items.push_back(Arc::new(item));
                    }
                }
                while items.len() > cfg.max_items {
                    items.pop_front();
                }
            }
            let mut f = std::fs::File::create(&path)?;
            for it in &items {
                if let Ok(line) = serde_json::to_string(&**it) {
                    writeln!(f, "{line}")?;
                }
            }
            file = Some(OpenOptions::new().append(true).open(&path)?);
        }
        Ok(Self::build(cfg, items, next_id, file))
    }

    fn build(
        cfg: StoreConfig,
        items: VecDeque<Arc<Item>>,
        next_id: u64,
        persist: Option<std::fs::File>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            inner: Mutex::new(Inner {
                items,
                next_id,
                persist,
            }),
            tx: broadcast::channel(256).0,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The store's limits.
    pub fn config(&self) -> &StoreConfig {
        &self.cfg
    }

    /// Add an item, evict the oldest beyond `max_items`, and notify waiters.
    pub fn insert(&self, run_id: Option<String>, payload: Payload) -> Arc<Item> {
        let item = {
            let mut g = self.lock();
            let item = Arc::new(Item {
                id: g.next_id,
                run_id,
                received_ms: now_ms(),
                payload,
            });
            g.next_id += 1;
            if let Some(f) = g.persist.as_mut()
                && let Ok(line) = serde_json::to_string(&*item)
            {
                // Persistence is best effort; capture must not fail on a full disk.
                let _ = writeln!(f, "{line}");
            }
            g.items.push_back(item.clone());
            while g.items.len() > self.cfg.max_items {
                g.items.pop_front();
            }
            item
        };
        // No receivers is fine.
        let _ = self.tx.send(item.clone());
        item
    }

    /// Items matching `filter`, oldest first.
    pub fn list(&self, filter: &Filter) -> Vec<Arc<Item>> {
        self.lock()
            .items
            .iter()
            .filter(|i| filter.matches(i))
            .cloned()
            .collect()
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    /// True when nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove items matching `filter`; returns how many.
    pub fn clear(&self, filter: &Filter) -> usize {
        let mut g = self.lock();
        let before = g.items.len();
        g.items.retain(|i| !filter.matches(i));
        before - g.items.len()
    }

    /// Subscribe to every item inserted from now on (for a UI or a live printer).
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Item>> {
        self.tx.subscribe()
    }

    /// The first (oldest) item matching `filter`, waiting up to `timeout` for one
    /// to arrive. Wakes on insertion; there is no polling.
    pub async fn wait_for(&self, filter: &Filter, timeout: Duration) -> Option<Arc<Item>> {
        // Subscribe before the first check so nothing slips in between.
        let mut rx = self.tx.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(hit) = self.list(filter).into_iter().next() {
                return Some(hit);
            }
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) | Ok(Err(broadcast::error::RecvError::Closed)) => {
                    // One last look: the deadline can race an insert.
                    return self.list(filter).into_iter().next();
                }
                // New item or lagged: re-check the store.
                Ok(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Mail, Mailbox, Sms, Webhook};

    fn mail(to: &str, subject: &str) -> Payload {
        Payload::Mail(Box::new(Mail {
            to: vec![Mailbox {
                name: None,
                address: to.into(),
            }],
            envelope_to: vec![to.into()],
            subject: subject.into(),
            size: 100,
            ..Mail::default()
        }))
    }

    #[test]
    fn evicts_oldest_and_filters() {
        let s = CaptureStore::new(StoreConfig {
            max_items: 2,
            ..StoreConfig::default()
        });
        s.insert(Some("a".into()), mail("x@t", "one"));
        s.insert(Some("b".into()), mail("y@t", "two"));
        s.insert(Some("a".into()), mail("z@t", "three"));
        assert_eq!(s.len(), 2);
        let f = Filter {
            run_id: Some("a".into()),
            ..Filter::default()
        };
        assert_eq!(s.list(&f).len(), 1);
        let f = Filter {
            subject: Some(Regex::new("^tw").unwrap()),
            to: Some("Y@".into()),
            ..Filter::default()
        };
        assert_eq!(s.list(&f).len(), 1);
        assert_eq!(s.clear(&Filter::default()), 2);
    }

    #[test]
    fn time_window_and_other_channels() {
        let s = CaptureStore::new(StoreConfig::default());
        s.insert(None, mail("x@t", "m"));
        s.insert(
            None,
            Payload::Webhook(Webhook {
                method: "POST".into(),
                path: "/hooks/a/b".into(),
                ..Webhook::default()
            }),
        );
        s.insert(
            None,
            Payload::Sms(Sms {
                to: "+15550001".into(),
                ..Sms::default()
            }),
        );
        let t = now_ms();
        let f = Filter {
            since_ms: Some(t + 10_000),
            ..Filter::default()
        };
        assert!(s.list(&f).is_empty());
        let f = Filter {
            channel: Some(Channel::Webhook),
            path: Some("/hooks/a/*".into()),
            method: Some("post".into()),
            ..Filter::default()
        };
        assert_eq!(s.list(&f).len(), 1);
        let f = Filter {
            channel: Some(Channel::Sms),
            to: Some("0001".into()),
            ..Filter::default()
        };
        assert_eq!(s.list(&f).len(), 1);
    }

    #[test]
    fn persistence_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = StoreConfig {
            persist_dir: Some(dir.path().into()),
            ..StoreConfig::default()
        };
        {
            let s = CaptureStore::open(cfg.clone()).unwrap();
            s.insert(Some("r".into()), mail("x@t", "kept"));
            s.insert(
                None,
                Payload::Webhook(Webhook {
                    body: vec![0, 1, 2],
                    ..Webhook::default()
                }),
            );
        }
        let s = CaptureStore::open(cfg).unwrap();
        let all = s.list(&Filter::default());
        assert_eq!(all.len(), 2);
        let next = s.insert(None, mail("q@t", "new"));
        assert_eq!(next.id, 3);
        match &all[1].payload {
            Payload::Webhook(w) => assert_eq!(w.body, vec![0, 1, 2]),
            _ => panic!(),
        }
    }

    #[tokio::test]
    async fn wait_for_wakes_on_insert_and_times_out() {
        let s = CaptureStore::new(StoreConfig::default());
        let f = Filter {
            to: Some("late@t".into()),
            ..Filter::default()
        };
        let s2 = s.clone();
        let h = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            s2.insert(None, mail("other@t", "no"));
            s2.insert(None, mail("late@t", "yes"));
        });
        let hit = s.wait_for(&f, Duration::from_secs(5)).await.unwrap();
        assert!(matches!(&hit.payload, Payload::Mail(m) if m.subject == "yes"));
        h.await.unwrap();
        let f = Filter {
            to: Some("never@t".into()),
            ..Filter::default()
        };
        let t = std::time::Instant::now();
        assert!(s.wait_for(&f, Duration::from_millis(80)).await.is_none());
        assert!(t.elapsed() >= Duration::from_millis(70));
    }
}
