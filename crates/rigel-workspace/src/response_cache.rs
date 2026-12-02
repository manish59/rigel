//! Content-addressed response cache with memory-mapped bodies.
//!
//! Layout in one directory:
//! `<body-hash>.body` (raw body, shared by identical bodies) and
//! `<body-hash>.<meta-hash>.meta` (postcard of [`ResponseMeta`]).
//! Least-recently-used is tracked with the body file's mtime, refreshed on
//! `get`. Eviction runs after each `put` and never removes the entry just
//! written, so a single body larger than `max_bytes` is still kept.

use std::fs::{self, File};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use memmap2::Mmap;
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;
use crate::util::write_atomic;

/// Response metadata stored next to the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseMeta {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Total request time in microseconds.
    pub elapsed_us: u64,
    /// Body size in bytes. Overwritten with the real length by `put`.
    pub size: u64,
}

/// Handle to a cached response; small enough to live in the session file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseRef {
    body: String,
    meta: String,
}

enum Body {
    Mapped(Mmap),
    Empty,
}

/// A cached response whose body is memory-mapped (no copy on open).
pub struct CachedResponse {
    meta: ResponseMeta,
    body: Body,
}

impl CachedResponse {
    /// Status, headers, timing and size.
    pub fn meta(&self) -> &ResponseMeta {
        &self.meta
    }

    /// The body bytes, backed by the page cache.
    pub fn body(&self) -> &[u8] {
        match &self.body {
            Body::Mapped(m) => m.deref(),
            Body::Empty => &[],
        }
    }

    /// The underlying memory map (`None` for an empty body).
    pub fn mmap(&self) -> Option<&Mmap> {
        match &self.body {
            Body::Mapped(m) => Some(m),
            Body::Empty => None,
        }
    }
}

/// LRU-bounded response cache.
#[derive(Debug, Clone)]
pub struct ResponseCache {
    dir: PathBuf,
    max_bytes: u64,
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ResponseCache {
    /// A cache in `dir` (created on first `put`) holding at most `max_bytes`.
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        let dir = dir.into();
        crate::util::sweep_stale_tmp(&dir, crate::util::TMP_MAX_AGE);
        Self { dir, max_bytes }
    }

    fn body_path(&self, r: &ResponseRef) -> PathBuf {
        self.dir.join(format!("{}.body", r.body))
    }

    fn meta_path(&self, r: &ResponseRef) -> PathBuf {
        self.dir.join(format!("{}.{}.meta", r.body, r.meta))
    }

    /// Store a response. Identical bodies are stored once.
    pub fn put(&self, meta: &ResponseMeta, body: &[u8]) -> Result<ResponseRef, WorkspaceError> {
        let io = |path: &Path| {
            let path = path.to_owned();
            move |source| WorkspaceError::Io { path, source }
        };
        let mut meta = meta.clone();
        meta.size = body.len() as u64;
        let meta_bytes = postcard::to_stdvec(&meta).map_err(|e| WorkspaceError::Encode {
            what: "response meta",
            message: e.to_string(),
        })?;
        let r = ResponseRef {
            body: blake3::hash(body).to_hex().to_string(),
            meta: blake3::hash(&meta_bytes).to_hex()[..16].to_owned(),
        };

        let body_path = self.body_path(&r);
        match fs::metadata(&body_path) {
            Ok(md) if md.len() == body.len() as u64 => {
                if let Ok(f) = File::options().write(true).open(&body_path) {
                    let _ = f.set_modified(SystemTime::now());
                }
            }
            _ => write_atomic(&body_path, body).map_err(io(&body_path))?,
        }
        let meta_path = self.meta_path(&r);
        if !meta_path.exists() {
            write_atomic(&meta_path, &meta_bytes).map_err(io(&meta_path))?;
        }
        self.evict(&r.body);
        Ok(r)
    }

    /// Map a cached response. `None` if missing, evicted or corrupt.
    pub fn get(&self, r: &ResponseRef) -> Option<CachedResponse> {
        if !is_hex(&r.body, 64) || !is_hex(&r.meta, 16) {
            return None;
        }
        let meta: ResponseMeta = postcard::from_bytes(&fs::read(self.meta_path(r)).ok()?).ok()?;
        // Write access is needed to refresh the mtime (LRU) on Windows.
        let file = File::options()
            .read(true)
            .write(true)
            .open(self.body_path(r))
            .or_else(|_| File::open(self.body_path(r)))
            .ok()?;
        if file.metadata().ok()?.len() != meta.size {
            return None;
        }
        let body = if meta.size == 0 {
            Body::Empty
        } else {
            // SAFETY: cache files are only ever replaced by atomic rename and
            // deleted by unlink, never truncated or rewritten in place, so the
            // mapped bytes stay valid for the life of the mapping (barring
            // external tampering with the cache directory).
            #[allow(unsafe_code)]
            Body::Mapped(unsafe { Mmap::map(&file) }.ok()?)
        };
        let _ = file.set_modified(SystemTime::now());
        Some(CachedResponse { meta, body })
    }

    fn evict(&self, keep: &str) {
        struct Entry {
            hash: String,
            size: u64,
            mtime: SystemTime,
            metas: Vec<PathBuf>,
        }
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut bodies: Vec<Entry> = Vec::new();
        let mut metas: Vec<(String, PathBuf, u64)> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if let Some(hash) = name.strip_suffix(".body") {
                bodies.push(Entry {
                    hash: hash.to_owned(),
                    size: md.len(),
                    mtime: md.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    metas: Vec::new(),
                });
            } else if name.ends_with(".meta")
                && let Some((hash, _)) = name.split_once('.')
            {
                metas.push((hash.to_owned(), e.path(), md.len()));
            }
        }
        let mut total: u64 =
            bodies.iter().map(|b| b.size).sum::<u64>() + metas.iter().map(|m| m.2).sum::<u64>();
        if total <= self.max_bytes {
            return;
        }
        let mut by_hash: std::collections::HashMap<String, usize> = bodies
            .iter()
            .enumerate()
            .map(|(i, b)| (b.hash.clone(), i))
            .collect();
        for (hash, path, size) in metas {
            match by_hash.get(&hash) {
                Some(&i) => {
                    bodies[i].size += size;
                    bodies[i].metas.push(path);
                }
                None => {
                    // Orphaned meta (its body was evicted earlier).
                    if fs::remove_file(&path).is_ok() {
                        total = total.saturating_sub(size);
                    }
                }
            }
        }
        by_hash.clear();
        bodies.sort_by_key(|b| b.mtime);
        for b in bodies {
            if total <= self.max_bytes {
                break;
            }
            if b.hash == keep {
                continue;
            }
            let _ = fs::remove_file(self.dir.join(format!("{}.body", b.hash)));
            for m in &b.metas {
                let _ = fs::remove_file(m);
            }
            total = total.saturating_sub(b.size);
        }
    }
}
