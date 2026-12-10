//! The capped network log: in memory for the session, mirrored on disk
//! (masked, bodies truncated) under the app's data directory.
//!
//! Every eviction rule lives in [`Store::enforce`]: at most
//! [`Limits::max_entries`] exchanges and [`Limits::max_bytes`] of stored
//! data, at most [`Limits::per_key`] attempts per request, oldest first.
//! In memory, body bytes past [`Limits::inline_cap`] are kept only while their
//! total stays under [`Limits::memory_bytes`] (newest first; "Save full body"
//! works until then); older bodies are cut to `inline_cap` in memory and read
//! back from their disk record (which holds the first `body_cap` bytes) when
//! an entry is opened (see [`Entry::cut_in_memory`] and [`Disk::read`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::Exchange;
use super::mask::{Masker, STARS};

/// Caps of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most exchanges kept.
    pub max_entries: usize,
    /// Most bytes of stored data (disk records).
    pub max_bytes: u64,
    /// Most attempts kept per request key.
    pub per_key: usize,
    /// Bodies are stored (and exported) cut to this many bytes.
    pub body_cap: usize,
    /// Body bytes every entry keeps in memory, whatever the budget.
    pub inline_cap: usize,
    /// Memory for body bytes past `inline_cap` (newest entries first); older
    /// bodies are cut to `inline_cap` in memory and read back from disk.
    pub memory_bytes: u64,
}

/// Default of [`Limits::memory_bytes`] (also the Settings default).
pub const DEFAULT_MEMORY_BYTES: u64 = 24 * 1024 * 1024;

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 1_000,
            max_bytes: 200 * 1024 * 1024,
            per_key: 100,
            body_cap: 1024 * 1024,
            inline_cap: 256 * 1024,
            memory_bytes: DEFAULT_MEMORY_BYTES,
        }
    }
}

/// One stored exchange.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The exchange (raw in memory; masked when loaded from disk).
    pub ex: Exchange,
    /// What was sent differs from the previous attempt of the same request.
    pub changed: bool,
    /// Bytes this entry counts against [`Limits::max_bytes`].
    pub stored_bytes: u64,
}

impl Entry {
    /// The full response body is still in memory (it was larger than the
    /// stored cap): "Save full body…" can write it.
    pub fn has_full_body(&self, limits: &Limits) -> bool {
        self.ex
            .response
            .as_ref()
            .is_some_and(|r| !r.body.truncated() && r.body.bytes.len() > limits.body_cap)
    }

    /// A body was cut in memory below what its disk record holds: read the
    /// record ([`Disk::read`]) to show it.
    pub fn cut_in_memory(&self, limits: &Limits) -> bool {
        let short = |b: &super::BodyData| {
            b.note.is_none() && (b.bytes.len() as u64) < b.size.min(limits.body_cap as u64)
        };
        short(&self.ex.request_body) || self.ex.response.as_ref().is_some_and(|r| short(&r.body))
    }

    /// Body bytes this entry holds in memory.
    pub fn memory_bytes(&self) -> u64 {
        (self.ex.request_body.bytes.len()
            + self.ex.response.as_ref().map_or(0, |r| r.body.bytes.len())) as u64
    }
}

/// What a push changed.
#[derive(Debug, Default)]
pub struct Pushed {
    /// The new entry.
    pub entry: Option<Arc<Entry>>,
    /// Ids that were evicted (their disk records should go).
    pub evicted: Vec<u64>,
}

/// The capped log.
#[derive(Debug, Default)]
pub struct Store {
    entries: VecDeque<Arc<Entry>>,
    bytes: u64,
    next_id: u64,
    limits: Limits,
    /// Bumped on every change, so views can cache derived lists.
    generation: u64,
}

fn stored_size(ex: &Exchange, cap: usize) -> u64 {
    let h = |hs: &[rigel_script::Header]| -> u64 {
        hs.iter()
            .map(|h| (h.key.len() + h.value.len() + 16) as u64)
            .sum()
    };
    let body = |b: &super::BodyData| {
        let n = b.bytes.len().min(cap) as u64;
        // Binary bodies are stored base64 (4/3).
        if std::str::from_utf8(&b.bytes[..b.bytes.len().min(cap)]).is_ok() {
            n
        } else {
            n * 4 / 3 + 4
        }
    };
    let mut n = 512 + (ex.url.len() * 2) as u64 + h(&ex.request_headers) + body(&ex.request_body);
    if let Some(r) = &ex.response {
        n += h(&r.headers) + body(&r.body);
    }
    n
}

impl Store {
    /// An empty log with `limits`.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            next_id: 1,
            ..Self::default()
        }
    }

    /// Number new entries from after `id` (ids of records already on disk).
    pub fn reserve_ids_after(&mut self, id: u64) {
        self.next_id = self.next_id.max(id + 1);
    }

    /// The caps in force.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Change the caps (the memory budget from Settings) and apply them now;
    /// returns evicted ids.
    pub fn set_limits(&mut self, limits: Limits) -> Vec<u64> {
        self.limits = limits;
        self.generation += 1;
        self.enforce(None)
    }

    /// Body bytes held in memory by every entry (what the memory budget bounds,
    /// plus `inline_cap` per entry).
    pub fn memory_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.memory_bytes()).sum()
    }

    /// Changes on every push, eviction or clear.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Entries, oldest first.
    pub fn entries(&self) -> &VecDeque<Arc<Entry>> {
        &self.entries
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes counted against the cap.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The entry with `id`.
    pub fn get(&self, id: u64) -> Option<Arc<Entry>> {
        // Ids grow with position: binary search.
        let ix = self.entries.binary_search_by_key(&id, |e| e.ex.id).ok()?;
        self.entries.get(ix).cloned()
    }

    /// Attempts of request `key`, newest first.
    pub fn attempts(&self, key: &str) -> Vec<Arc<Entry>> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.ex.key.as_deref() == Some(key))
            .cloned()
            .collect()
    }

    /// Add an exchange (assigning its id unless it has one, as when loaded
    /// from disk), then evict what the caps require.
    pub fn push(&mut self, mut ex: Exchange) -> Pushed {
        if ex.id == 0 || self.entries.back().is_some_and(|b| b.ex.id >= ex.id) {
            ex.id = self.next_id;
        }
        self.next_id = ex.id + 1;
        let changed = match &ex.key {
            Some(k) => self
                .entries
                .iter()
                .rev()
                .find(|e| e.ex.key.as_deref() == Some(k.as_str()))
                .is_some_and(|prev| prev.ex.fingerprint != ex.fingerprint),
            None => false,
        };
        let stored_bytes = stored_size(&ex, self.limits.body_cap);
        let entry = Arc::new(Entry {
            ex,
            changed,
            stored_bytes,
        });
        self.bytes += stored_bytes;
        self.entries.push_back(entry.clone());
        self.generation += 1;
        let evicted = self.enforce(entry.ex.key.clone());
        Pushed {
            entry: Some(entry),
            evicted,
        }
    }

    /// Apply every cap; returns evicted ids. The one place eviction happens.
    fn enforce(&mut self, key: Option<String>) -> Vec<u64> {
        let mut evicted = Vec::new();
        // Per-request attempts: drop that request's oldest.
        if let Some(k) = key {
            let mut n = self
                .entries
                .iter()
                .filter(|e| e.ex.key.as_deref() == Some(k.as_str()))
                .count();
            while n > self.limits.per_key {
                if let Some(ix) = self
                    .entries
                    .iter()
                    .position(|e| e.ex.key.as_deref() == Some(k.as_str()))
                    && let Some(e) = self.entries.remove(ix)
                {
                    self.bytes -= e.stored_bytes;
                    evicted.push(e.ex.id);
                }
                n -= 1;
            }
        }
        // Whole log: oldest first.
        while self.entries.len() > self.limits.max_entries
            || (self.bytes > self.limits.max_bytes && self.entries.len() > 1)
        {
            let Some(e) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= e.stored_bytes;
            evicted.push(e.ex.id);
        }
        // Memory: body bytes past `inline_cap`, newest kept first; older
        // entries are cut to `inline_cap` (their disk record keeps more).
        let cap = self.limits.inline_cap;
        let mut budget = self.limits.memory_bytes;
        for e in self.entries.iter_mut().rev() {
            let big =
                e.ex.response
                    .as_ref()
                    .map_or(0, |r| r.body.bytes.len().saturating_sub(cap))
                    + e.ex.request_body.bytes.len().saturating_sub(cap);
            if big == 0 {
                continue;
            }
            if (big as u64) <= budget {
                budget -= big as u64;
                continue;
            }
            budget = 0;
            let mut ex = e.ex.clone();
            ex.request_body = ex.request_body.truncated_to(cap);
            if let Some(r) = ex.response.as_mut() {
                r.body = r.body.truncated_to(cap);
            }
            *e = Arc::new(Entry {
                ex,
                changed: e.changed,
                stored_bytes: e.stored_bytes,
            });
        }
        if !evicted.is_empty() {
            self.generation += 1;
        }
        evicted
    }

    /// Remove everything; returns the removed ids.
    pub fn clear(&mut self) -> Vec<u64> {
        let ids = self.entries.iter().map(|e| e.ex.id).collect();
        self.entries.clear();
        self.bytes = 0;
        self.generation += 1;
        ids
    }
}

/// The disk mirror: one masked JSON record per exchange in `dir`.
#[derive(Debug, Clone)]
pub struct Disk {
    dir: PathBuf,
}

/// Directory name of the log inside the app's data directory.
pub const DIR_NAME: &str = "netlog";

impl Disk {
    /// Records live in `dir` (created on first write).
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{id:016x}.json"))
    }

    /// The record as stored: masked with its known secrets, bodies cut to `cap`.
    pub fn record(ex: &Exchange, cap: usize) -> Exchange {
        // Cut first (with room for a secret that straddles the cut), so a
        // 30 MB body is not copied and scanned to keep 1 MB of it.
        let room = cap + ex.secrets.iter().map(String::len).max().unwrap_or(0);
        let mut cut = Exchange {
            request_body: ex.request_body.truncated_to(room),
            response: None,
            ..ex.clone_without_bodies()
        };
        cut.response = ex.response.as_ref().map(|r| super::ResponseData {
            body: r.body.truncated_to(room),
            ..r.clone_without_body()
        });
        let mut m = Masker::new(&ex.secrets, STARS).exchange(&cut);
        m.request_body = m.request_body.truncated_to(cap);
        if let Some(r) = m.response.as_mut() {
            r.body = r.body.truncated_to(cap);
        }
        m
    }

    /// Write one exchange (masked, truncated). Atomic: temp file, then rename.
    pub fn write(&self, ex: &Exchange, cap: usize) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let rec = Self::record(ex, cap);
        let path = self.file(ex.id);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(&rec)?)?;
        std::fs::rename(&tmp, &path)
    }

    /// The record with `id`, as stored (masked, bodies cut to `body_cap`).
    pub fn read(&self, id: u64) -> Option<Exchange> {
        let mut ex: Exchange = serde_json::from_slice(&std::fs::read(self.file(id)).ok()?).ok()?;
        ex.id = id;
        ex.masked = true;
        Some(ex)
    }

    /// Delete the records of `ids` (missing files are fine).
    pub fn remove(&self, ids: &[u64]) {
        for id in ids {
            let _ = std::fs::remove_file(self.file(*id));
        }
    }

    fn files(&self) -> Vec<(u64, PathBuf)> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<(u64, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let stem = p.file_stem()?.to_str()?.to_owned();
                (p.extension()? == "json")
                    .then(|| u64::from_str_radix(&stem, 16).ok().map(|id| (id, p)))
                    .flatten()
            })
            .collect();
        files.sort_by_key(|(id, _)| *id);
        files
    }

    /// Highest record id on disk (0 when empty); reads names only.
    pub fn max_id(&self) -> u64 {
        self.files().last().map_or(0, |(id, _)| *id)
    }

    /// Every readable record, oldest first (unreadable files are skipped).
    pub fn load(&self) -> Vec<Exchange> {
        self.files()
            .into_iter()
            .filter_map(|(id, p)| {
                let mut ex: Exchange = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
                ex.id = id;
                ex.masked = true;
                Some(ex)
            })
            .collect()
    }

    /// Delete every record.
    pub fn clear(&self) {
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                if e.path()
                    .extension()
                    .is_some_and(|x| x == "json" || x == "tmp")
                {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BodyData, ResponseData};
    use super::*;
    use bytes::Bytes;

    fn ex(key: Option<&str>, url: &str, body: usize) -> Exchange {
        let req_body = BodyData::full(Bytes::from(vec![b'a'; 8]));
        Exchange {
            key: key.map(str::to_owned),
            method: "GET".into(),
            url: url.into(),
            fingerprint: super::super::fingerprint("GET", url, &[], &req_body),
            request_body: req_body,
            response: Some(ResponseData {
                status: 200,
                body: BodyData::full(Bytes::from(vec![b'x'; body])),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn caps_entry_count_oldest_first() {
        let mut s = Store::new(Limits {
            max_entries: 3,
            ..Limits::default()
        });
        let mut evicted = vec![];
        for i in 0..5 {
            evicted.extend(s.push(ex(None, &format!("http://h/{i}"), 10)).evicted);
        }
        assert_eq!(s.len(), 3);
        assert_eq!(evicted, vec![1, 2]);
        assert_eq!(s.entries().front().unwrap().ex.url, "http://h/2");
        assert!(s.get(1).is_none());
        assert_eq!(s.get(4).unwrap().ex.url, "http://h/3");
    }

    #[test]
    fn caps_total_bytes() {
        let mut s = Store::new(Limits {
            max_bytes: 10_000,
            ..Limits::default()
        });
        for i in 0..10 {
            s.push(ex(None, &format!("http://h/{i}"), 3_000));
        }
        assert!(s.bytes() <= 10_000, "{}", s.bytes());
        assert!(s.len() < 10 && !s.is_empty());
        assert_eq!(s.entries().back().unwrap().ex.url, "http://h/9");
    }

    #[test]
    fn caps_attempts_per_request_and_keys_them() {
        let mut s = Store::new(Limits {
            per_key: 2,
            ..Limits::default()
        });
        s.push(ex(Some("a.req.toml"), "http://h/1", 1));
        s.push(ex(Some("b.req.toml"), "http://h/b", 1));
        s.push(ex(Some("a.req.toml"), "http://h/2", 1));
        let p = s.push(ex(Some("a.req.toml"), "http://h/3", 1));
        assert_eq!(p.evicted, vec![1]);
        let a = s.attempts("a.req.toml");
        assert_eq!(
            a.iter().map(|e| e.ex.url.as_str()).collect::<Vec<_>>(),
            vec!["http://h/3", "http://h/2"]
        );
        assert_eq!(s.attempts("b.req.toml").len(), 1);
        assert!(s.attempts("c").is_empty());
    }

    #[test]
    fn marks_attempts_that_changed() {
        let mut s = Store::new(Limits::default());
        let first = s.push(ex(Some("k"), "http://h/1", 1)).entry.unwrap();
        assert!(
            !first.changed,
            "the first attempt has nothing to differ from"
        );
        // An unrelated request in between does not matter.
        s.push(ex(Some("other"), "http://h/x", 1));
        let same = s.push(ex(Some("k"), "http://h/1", 1)).entry.unwrap();
        assert!(!same.changed);
        let moved = s.push(ex(Some("k"), "http://h/2", 1)).entry.unwrap();
        assert!(moved.changed);
    }

    #[test]
    fn editor_fingerprint_ignores_dynamic_values_but_not_edits() {
        use rigel_model::{KeyValue, Request};
        let a = Request::new("r", "POST", "{{base}}/x?id={{$guid}}");
        let same = a.clone();
        let mut edited = a.clone();
        edited.headers.push(KeyValue::new("X-Debug", "1"));
        let f = super::super::request_fingerprint;
        assert_eq!(f(&a), f(&same));
        assert_ne!(f(&a), f(&edited));
    }

    #[test]
    fn fingerprint_ignores_per_send_noise() {
        use rigel_script::Header;
        let h = |k: &str, v: &str| Header {
            key: k.into(),
            value: v.into(),
        };
        let b = BodyData::default();
        let a = super::super::fingerprint("GET", "u", &[h("traceparent", "1"), h("A", "1")], &b);
        let c = super::super::fingerprint("GET", "u", &[h("traceparent", "2"), h("a", "1")], &b);
        assert_eq!(a, c);
        let d = super::super::fingerprint("GET", "u", &[h("A", "2")], &b);
        assert_ne!(a, d);
    }

    #[test]
    fn big_bodies_are_cut_in_memory_beyond_the_budget() {
        let mut s = Store::new(Limits {
            body_cap: 100,
            inline_cap: 100,
            memory_bytes: 1_000,
            ..Limits::default()
        });
        s.push(ex(None, "http://h/old", 900));
        s.push(ex(None, "http://h/new", 900));
        let old = s.get(1).unwrap();
        let new = s.get(2).unwrap();
        let lim = *s.limits();
        assert!(new.has_full_body(&lim));
        assert!(!old.has_full_body(&lim));
        let ob = &old.ex.response.as_ref().unwrap().body;
        assert_eq!(ob.bytes.len(), 100);
        assert_eq!(ob.size, 900);
        assert!(ob.truncated());
    }

    #[test]
    fn disk_records_are_masked_truncated_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let disk = Disk::new(dir.path().join(DIR_NAME));
        let mut e = ex(Some("k"), "http://h/1?token=hunter2-secret", 5_000);
        e.id = 7;
        e.secrets = vec!["hunter2-secret".into()];
        disk.write(&e, 1_000).unwrap();
        let mut e2 = ex(None, "http://h/2", 10);
        e2.id = 9;
        disk.write(&e2, 1_000).unwrap();
        let raw =
            std::fs::read_to_string(dir.path().join(DIR_NAME).join(format!("{:016x}.json", 7)))
                .unwrap();
        assert!(!raw.contains("hunter2-secret"), "{raw}");
        let back = disk.load();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].id, 7);
        assert!(back[0].masked);
        let body = &back[0].response.as_ref().unwrap().body;
        assert_eq!(body.size, 5_000);
        assert_eq!(body.bytes.len(), 1_000);
        assert!(body.truncated());
        disk.remove(&[7]);
        assert_eq!(disk.load().len(), 1);
        disk.clear();
        assert!(disk.load().is_empty());
        // Reloaded records keep their ids and the store continues after them.
        let mut s = Store::new(Limits::default());
        for r in back {
            s.push(r);
        }
        assert_eq!(s.push(ex(None, "http://h/3", 1)).entry.unwrap().ex.id, 10);
    }

    #[test]
    fn memory_stays_under_the_budget_and_cut_bodies_read_back_from_disk() {
        // Repeated 30 MB responses (BUG-012), scaled down 1000x.
        let lim = Limits {
            body_cap: 1_000,
            inline_cap: 256,
            memory_bytes: 24_000,
            ..Limits::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let disk = Disk::new(dir.path().join(DIR_NAME));
        let mut s = Store::new(lim);
        for i in 0..50 {
            let p = s.push(ex(Some("k"), &format!("http://h/{i}"), 30_000));
            let e = p.entry.unwrap();
            disk.write(&e.ex, lim.body_cap).unwrap();
        }
        // Every entry keeps `inline_cap`; the bytes past it fit the budget.
        let held = s.memory_bytes();
        let bound = lim.memory_bytes + (s.len() * (lim.inline_cap + 8)) as u64;
        assert!(held <= bound, "{held} > {bound}");
        let old = s.entries().front().unwrap().clone();
        assert!(old.cut_in_memory(&lim));
        assert_eq!(old.ex.response.as_ref().unwrap().body.bytes.len(), 256);
        let rec = disk.read(old.ex.id).unwrap();
        let body = &rec.response.as_ref().unwrap().body;
        assert_eq!(body.bytes.len(), 1_000);
        assert_eq!(body.size, 30_000);
        assert!(disk.read(9_999).is_none());
        // A smaller budget applies at once; a body under `inline_cap` is never cut.
        let small = Limits {
            memory_bytes: 0,
            ..lim
        };
        s.set_limits(small);
        assert!(s.entries().iter().all(|e| e.memory_bytes() <= 2 * 256));
        let tiny = s.push(ex(None, "http://h/tiny", 100)).entry.unwrap();
        assert!(!tiny.cut_in_memory(&small));
    }
}
