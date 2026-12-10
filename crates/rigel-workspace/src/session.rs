//! Session state: open tabs, drafts, scroll positions.
//!
//! Privacy note: drafts are stored as-is (including any secrets typed into
//! them) in the user's private app data directory. That is acceptable there,
//! unlike in collection files, which are committed to git. Do not put the
//! session file inside a collection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rigel_model::Request;
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;
use crate::response_cache::ResponseRef;
use crate::util::write_atomic;

/// Version of the session file layout; files of any other version are dropped.
pub const SESSION_VERSION: u32 = 2;

/// One open tab.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    /// Request file relative to its collection root; `None` for a scratch request.
    pub request_path: Option<String>,
    /// Index into [`SessionState::collections`].
    pub collection: usize,
    /// Unsaved edits (or the whole scratch request).
    #[serde(with = "draft_toml")]
    pub draft: Option<Request>,
    /// Hash of the request file as the draft was based on it (a stable hash of its bytes), so
    /// a change made while the app was closed still shows as a conflict after restore.
    pub file_hash: Option<u64>,
    /// Scroll offsets (request pane, response pane).
    pub scroll: (f32, f32),
    /// Last response, memory-mapped from the response cache on open.
    pub response: Option<ResponseRef>,
}

/// Everything needed to restore the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub version: u32,
    pub collections: Vec<PathBuf>,
    pub tabs: Vec<TabState>,
    pub active: Option<usize>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            collections: Vec::new(),
            tabs: Vec::new(),
            active: None,
        }
    }
}

/// `Request` uses internally tagged enums, which postcard cannot encode, so
/// drafts are stored as TOML text (the same format as the request files).
mod draft_toml {
    use rigel_model::Request;
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Request>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(r) => s.serialize_some(&toml::to_string(r).map_err(S::Error::custom)?),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Request>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|t| toml::from_str(&t).map_err(D::Error::custom))
            .transpose()
    }
}

/// Per-collection session file under `cache_dir`: opening another collection
/// never overwrites this collection's tabs and drafts.
pub fn session_file(cache_dir: &Path, root: &Path) -> PathBuf {
    // FNV-1a: stable across runs and Rust versions (unlike `DefaultHasher`).
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in root.as_os_str().as_encoded_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    cache_dir.join("sessions").join(format!("{h:016x}.bin"))
}

/// Background session writer: callers hand over a snapshot (cheap, on the UI
/// thread); a worker thread coalesces bursts and does the fsync'd write.
pub struct SessionWriter {
    shared: Arc<WriterShared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct WriterState {
    pending: HashMap<PathBuf, SessionState>,
    writing: bool,
    flush: bool,
    stop: bool,
}

#[derive(Default)]
struct WriterShared {
    state: Mutex<WriterState>,
    cv: Condvar,
    writes: AtomicUsize,
}

impl SessionWriter {
    /// Start a writer that waits `debounce` after the first submission of a burst.
    pub fn new(debounce: Duration) -> Self {
        let shared = Arc::new(WriterShared::default());
        let sh = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rigel-session".into())
            .spawn(move || writer_loop(&sh, debounce))
            .ok();
        Self { shared, thread }
    }

    /// Queue `state` for `path`; a newer submission replaces an unwritten one.
    pub fn submit(&self, path: PathBuf, state: SessionState) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.pending.insert(path, state);
            self.shared.cv.notify_all();
        }
    }

    /// Write everything queued now and wait for it (quit, window close).
    pub fn flush(&self) {
        let Ok(mut st) = self.shared.state.lock() else {
            return;
        };
        st.flush = true;
        self.shared.cv.notify_all();
        while !st.pending.is_empty() || st.writing {
            st = match self.shared.cv.wait(st) {
                Ok(g) => g,
                Err(_) => return,
            };
        }
        st.flush = false;
    }

    /// How many files have been written (tests, diagnostics).
    pub fn writes(&self) -> usize {
        self.shared.writes.load(Ordering::Relaxed)
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        self.flush();
        if let Ok(mut st) = self.shared.state.lock() {
            st.stop = true;
            self.shared.cv.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn writer_loop(sh: &WriterShared, debounce: Duration) {
    let Ok(mut st) = sh.state.lock() else { return };
    loop {
        while st.pending.is_empty() && !st.stop {
            st = match sh.cv.wait(st) {
                Ok(g) => g,
                Err(_) => return,
            };
        }
        if st.pending.is_empty() {
            return;
        }
        // Debounce: let a burst of submissions coalesce unless a flush is due.
        if !st.flush && !st.stop {
            st = match sh.cv.wait_timeout(st, debounce) {
                Ok((g, _)) => g,
                Err(_) => return,
            };
        }
        let batch = std::mem::take(&mut st.pending);
        st.writing = true;
        drop(st);
        for (path, state) in &batch {
            let _ = save_session(path, state);
            sh.writes.fetch_add(1, Ordering::Relaxed);
        }
        st = match sh.state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        st.writing = false;
        sh.cv.notify_all();
    }
}

/// Write the session atomically.
pub fn save_session(path: &Path, state: &SessionState) -> Result<(), WorkspaceError> {
    let bytes = postcard::to_stdvec(state).map_err(|e| WorkspaceError::Encode {
        what: "session",
        message: e.to_string(),
    })?;
    if let Some(dir) = path.parent() {
        crate::util::sweep_stale_tmp(dir, crate::util::TMP_MAX_AGE);
    }
    write_atomic(path, &bytes).map_err(|source| WorkspaceError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Load the session; a missing, corrupt or old-version file yields the default.
pub fn load_session(path: &Path) -> SessionState {
    std::fs::read(path)
        .ok()
        .and_then(|b| postcard::from_bytes::<SessionState>(&b).ok())
        .filter(|s| s.version == SESSION_VERSION)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(n: usize) -> SessionState {
        SessionState {
            tabs: vec![TabState::default(); n],
            ..SessionState::default()
        }
    }

    #[test]
    fn session_files_are_per_collection_and_stable() {
        let c = Path::new("/cache");
        let a = session_file(c, Path::new("/work/a"));
        let b = session_file(c, Path::new("/work/b"));
        assert_ne!(a, b);
        assert_eq!(a, session_file(c, Path::new("/work/a")));
        assert!(a.starts_with("/cache/sessions"));
    }

    #[test]
    fn writer_coalesces_bursts_and_flush_is_synchronous() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions").join("x.bin");
        let w = SessionWriter::new(Duration::from_millis(200));
        for n in 0..50 {
            w.submit(path.clone(), state(n));
        }
        w.flush();
        assert_eq!(load_session(&path).tabs.len(), 49, "last snapshot wins");
        // Coalesced: far fewer writes than snapshots. Not an exact count: on a slow CI
        // runner the 50 submits can span a debounce window or two (once got 3).
        assert!(w.writes() <= 5, "burst coalesced, got {}", w.writes());
    }

    #[test]
    fn two_collections_do_not_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let a = session_file(dir.path(), Path::new("/a"));
        let b = session_file(dir.path(), Path::new("/b"));
        let w = SessionWriter::new(Duration::from_millis(10));
        w.submit(a.clone(), state(2));
        w.submit(b.clone(), state(3));
        drop(w);
        assert_eq!(load_session(&a).tabs.len(), 2);
        assert_eq!(load_session(&b).tabs.len(), 3);
    }
}
