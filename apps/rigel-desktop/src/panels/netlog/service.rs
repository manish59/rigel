//! The app's network log: the engine's [`Sink`] for every send, the capped
//! in-memory [`Store`] views read, and a writer thread that mirrors it to
//! disk under the app's data directory (never inside a collection).
//!
//! Recording pushes into the store on the sending task (cheap: no masking,
//! no I/O); masking, serialization and file writes happen on the writer
//! thread, off the UI thread.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use rigel_engine::netlog::store::{DEFAULT_MEMORY_BYTES, DIR_NAME, Disk, Entry, Limits, Store};
use rigel_engine::netlog::{Exchange, Sink};
use serde::{Deserialize, Serialize};

enum Job {
    Write(Arc<Entry>),
    Remove(Vec<u64>),
    Clear,
    SaveSettings(Settings),
}

/// Persisted switches of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Record exchanges.
    pub enabled: bool,
    /// Memory for bodies, in MiB (see [`Limits::memory_bytes`]).
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u32,
}

fn default_memory_mb() -> u32 {
    (DEFAULT_MEMORY_BYTES / (1024 * 1024)) as u32
}

/// Smallest and largest memory budget Settings accepts, in MiB.
pub const MEMORY_MB_RANGE: (u32, u32) = (4, 1024);

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            memory_mb: default_memory_mb(),
        }
    }
}

/// The network log service (one per process).
pub struct NetLog {
    store: Mutex<Store>,
    enabled: AtomicBool,
    settings: Mutex<Settings>,
    tx: Mutex<Sender<Job>>,
    dir: PathBuf,
}

fn settings_path(dir: &std::path::Path) -> PathBuf {
    dir.join("settings.json")
}

impl NetLog {
    /// A log mirrored in `dir`, loading what is already there (on the writer
    /// thread, so startup never waits for it).
    pub fn open(dir: PathBuf, limits: Limits) -> Arc<Self> {
        let settings: Settings = std::fs::read(settings_path(&dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let (tx, rx) = channel();
        let mut limits = limits;
        limits.memory_bytes = u64::from(settings.memory_mb) * 1024 * 1024;
        let mut store = Store::new(limits);
        // New records never reuse the ids of the previous sessions' files.
        store.reserve_ids_after(Disk::new(dir.clone()).max_id());
        let log = Arc::new(Self {
            store: Mutex::new(store),
            enabled: AtomicBool::new(settings.enabled),
            settings: Mutex::new(settings),
            tx: Mutex::new(tx),
            dir: dir.clone(),
        });
        let weak = Arc::downgrade(&log);
        let _ = std::thread::Builder::new()
            .name("rigel-netlog".into())
            .spawn(move || writer(dir, limits, weak, rx));
        log
    }

    fn send(&self, job: Job) {
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }

    /// Where the records live.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Run `f` with the store locked (keep it short).
    pub fn with<R>(&self, f: impl FnOnce(&Store) -> R) -> R {
        f(&self.store.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Changes whenever the log changes.
    pub fn generation(&self) -> u64 {
        self.with(Store::generation)
    }

    /// Recording is on.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Turn recording on or off (remembered across launches).
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        self.update_settings(|s| s.enabled = on);
    }

    /// Memory budget for bodies, in MiB.
    pub fn memory_mb(&self) -> u32 {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .memory_mb
    }

    /// Change the memory budget for bodies (clamped to [`MEMORY_MB_RANGE`];
    /// applied at once, remembered across launches).
    pub fn set_memory_mb(&self, mb: u32) {
        let mb = mb.clamp(MEMORY_MB_RANGE.0, MEMORY_MB_RANGE.1);
        let evicted = {
            let mut st = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let mut lim = *st.limits();
            lim.memory_bytes = u64::from(mb) * 1024 * 1024;
            st.set_limits(lim)
        };
        if !evicted.is_empty() {
            self.send(Job::Remove(evicted));
        }
        self.update_settings(|s| s.memory_mb = mb);
    }

    /// Body bytes the log holds in memory now.
    pub fn memory_used(&self) -> u64 {
        self.with(Store::memory_bytes)
    }

    /// The disk record of `id` (masked, bodies up to the disk cap). Blocking
    /// file read: call off the UI thread.
    pub fn read_record(&self, id: u64) -> Option<Exchange> {
        Disk::new(self.dir.clone()).read(id)
    }

    fn update_settings(&self, f: impl FnOnce(&mut Settings)) {
        let s = {
            let mut s = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
            *s
        };
        self.send(Job::SaveSettings(s));
    }

    /// Delete every exchange, in memory and on disk.
    pub fn clear(&self) {
        self.store.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.send(Job::Clear);
    }

    /// Add an exchange (also used by tests and the demo).
    pub fn push(&self, ex: Exchange) -> Option<Arc<Entry>> {
        let pushed = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ex);
        if !pushed.evicted.is_empty() {
            self.send(Job::Remove(pushed.evicted));
        }
        if let Some(e) = &pushed.entry
            && !e.ex.masked
        {
            self.send(Job::Write(e.clone()));
        }
        pushed.entry
    }
}

impl Sink for NetLog {
    fn enabled(&self) -> bool {
        self.is_enabled()
    }

    fn record(&self, exchange: Exchange) {
        self.push(exchange);
    }
}

fn writer(dir: PathBuf, limits: Limits, log: std::sync::Weak<NetLog>, rx: Receiver<Job>) {
    let disk = Disk::new(dir.clone());
    // Load the previous sessions' records into the store first.
    if let Some(l) = log.upgrade() {
        let old = disk.load();
        let mut stale = Vec::new();
        {
            let mut store = l.store.lock().unwrap_or_else(|e| e.into_inner());
            // Records written this session (before loading finished) stay newest.
            let fresh: Vec<Arc<Entry>> = store.entries().iter().cloned().collect();
            store.clear();
            for ex in old {
                stale.extend(store.push(ex).evicted);
            }
            for e in fresh {
                let ex = e.ex.clone();
                stale.extend(store.push(ex).evicted);
            }
        }
        disk.remove(&stale);
    }
    drop(log);
    for job in rx {
        match job {
            Job::Write(e) => {
                if let Err(err) = disk.write(&e.ex, limits.body_cap) {
                    rigel_diag::log::warn(&format!("network log: cannot write a record: {err}"));
                }
            }
            Job::Remove(ids) => disk.remove(&ids),
            Job::Clear => disk.clear(),
            Job::SaveSettings(s) => {
                let _ = std::fs::create_dir_all(&dir);
                if let Ok(b) = serde_json::to_vec(&s) {
                    // Write then rename: a reader never sees a half-written file (and
                    // falls back to "enabled").
                    let path = settings_path(&dir);
                    let tmp = path.with_extension("tmp");
                    if std::fs::write(&tmp, b).is_ok() {
                        let _ = std::fs::rename(&tmp, &path);
                    }
                }
            }
        }
    }
}

/// The process-wide log (under the app's data directory).
pub fn netlog() -> &'static Arc<NetLog> {
    LOG.get_or_init(|| NetLog::open(crate::paths::data_dir().join(DIR_NAME), Limits::default()))
}

static LOG: OnceLock<Arc<NetLog>> = OnceLock::new();

/// Keep this process's log in `dir` instead of the app data dir. Demo, bench, scene and
/// smoke runs pass a throwaway directory so they never write into the user's real log.
/// Call before anything reads the log.
pub fn use_dir(dir: std::path::PathBuf) {
    let _ = LOG.set(NetLog::open(dir, Limits::default()));
}

/// Make the log the engine's sink for every send of this process.
pub fn install() {
    let log: Arc<dyn Sink> = netlog().clone();
    rigel_engine::netlog::set_global_sink(Some(log));
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use rigel_engine::netlog::{BodyData, ResponseData};

    fn ex(url: &str, secret: &str) -> Exchange {
        Exchange {
            key: Some("k".into()),
            method: "GET".into(),
            url: url.into(),
            response: Some(ResponseData {
                status: 200,
                body: BodyData::full(Bytes::from(format!("body {secret}"))),
                ..Default::default()
            }),
            secrets: vec![secret.into()],
            ..Default::default()
        }
    }

    fn wait_for(dir: &std::path::Path, n: usize) -> Vec<Exchange> {
        let disk = Disk::new(dir.to_path_buf());
        for _ in 0..200 {
            let got = disk.load();
            if got.len() == n {
                return got;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        disk.load()
    }

    #[test]
    fn records_are_written_masked_off_thread_and_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("netlog");
        let log = NetLog::open(dir.clone(), Limits::default());
        log.push(ex("http://h/1", "hunter2-secret"));
        log.push(ex("http://h/2", "hunter2-secret"));
        let on_disk = wait_for(&dir, 2);
        assert_eq!(on_disk.len(), 2);
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let text = std::fs::read_to_string(f.path()).unwrap();
            assert!(!text.contains("hunter2-secret"), "{text}");
        }
        // In memory the raw value is kept (for "reveal"); on disk it never is.
        assert!(log.with(|s| s.entries().iter().all(|e| !e.ex.masked)));
        drop(log);
        let again = NetLog::open(dir.clone(), Limits::default());
        for _ in 0..200 {
            if again.with(Store::len) == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(again.with(Store::len), 2);
        assert!(again.with(|s| s.entries().iter().all(|e| e.ex.masked)));
        again.clear();
        assert_eq!(wait_for(&dir, 0).len(), 0);
    }

    #[test]
    fn disabling_stops_recording_and_is_remembered() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("netlog");
        let log = NetLog::open(dir.clone(), Limits::default());
        assert!(Sink::enabled(&*log));
        log.set_enabled(false);
        assert!(!Sink::enabled(&*log));
        for _ in 0..200 {
            if settings_path(&dir).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let again = NetLog::open(dir, Limits::default());
        assert!(!again.is_enabled());
    }

    #[test]
    fn memory_budget_applies_at_once_and_is_remembered() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("netlog");
        let log = NetLog::open(dir.clone(), Limits::default());
        assert_eq!(log.memory_mb(), 24);
        let big = |i: usize| Exchange {
            key: Some("k".into()),
            method: "GET".into(),
            url: format!("http://h/{i}"),
            response: Some(ResponseData {
                status: 200,
                body: BodyData::full(Bytes::from(vec![b'x'; 3 * 1024 * 1024])),
                ..Default::default()
            }),
            ..Default::default()
        };
        for i in 0..20 {
            log.push(big(i));
        }
        assert!(log.memory_used() <= 24 * 1024 * 1024 + 20 * 256 * 1024);
        log.set_memory_mb(8);
        assert!(log.memory_used() <= 8 * 1024 * 1024 + 20 * 256 * 1024);
        // Out of range is clamped.
        log.set_memory_mb(1);
        assert_eq!(log.memory_mb(), MEMORY_MB_RANGE.0);
        log.set_memory_mb(16);
        // An old entry's body comes back from its disk record (up to the disk cap).
        let old = log.with(|s| s.entries().front().cloned()).unwrap();
        let lim = log.with(|s| *s.limits());
        assert!(old.cut_in_memory(&lim));
        let mut rec = None;
        for _ in 0..3000 {
            rec = log.read_record(old.ex.id);
            if rec.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rec = rec.expect("disk record");
        assert_eq!(
            rec.response.unwrap().body.bytes.len(),
            lim.body_cap,
            "the disk keeps more than memory"
        );
        for _ in 0..3000 {
            if std::fs::read(settings_path(&dir))
                .ok()
                .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
                .is_some_and(|s| s.memory_mb == 16)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(log);
        let again = NetLog::open(dir, Limits::default());
        assert_eq!(again.memory_mb(), 16);
        assert_eq!(again.with(|s| s.limits().memory_bytes), 16 * 1024 * 1024);
    }
}
