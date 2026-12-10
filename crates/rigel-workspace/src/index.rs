//! Binary workspace index: everything the sidebar needs, without parsing
//! one TOML file per request.
//!
//! Cache file layout: `RGLX` magic, version (u32 LE), blake3 of the payload,
//! then the postcard payload. Anything that does not check out is treated as
//! "no cache" and rebuilt; a bad cache never produces an error.
//!
//! Staleness model: a request file is considered unchanged iff its
//! `(mtime_ns, len)` is identical. The stat happens *before* the read, so a
//! write racing with a scan is picked up by the next revalidation. A file
//! rewritten within one filesystem timestamp tick with identical length
//! would be missed (same trade-off as git's index without "racy" handling).
//! `rigel.toml` and `folder.toml` are tiny and re-read on every scan.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use directories::ProjectDirs;
use rigel_model::fs::{COLLECTION_FILE, FsError};
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;
use crate::util::{stamp, write_atomic};
use crate::walk::{Dir, Node, parse_toml, walk};

const MAGIC: &[u8; 4] = b"RGLX";
const INDEX_VERSION: u32 = 1;
const HEADER_LEN: usize = 4 + 4 + 32;

/// A request as shown in the sidebar, plus the file stamp used for validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRequest {
    /// Path relative to the collection root, `/`-separated.
    pub path: String,
    pub name: String,
    pub method: String,
    pub url: String,
    pub seq: u32,
    /// File modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: u64,
    /// File length in bytes.
    pub len: u64,
}

/// A folder in the sidebar tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexFolder {
    pub name: String,
    pub seq: u32,
    /// Path relative to the collection root; empty for the root.
    pub path: String,
    /// Children in display order (same order as `load_collection`).
    pub items: Vec<IndexItem>,
}

/// A child of an [`IndexFolder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexItem {
    Folder(IndexFolder),
    Request(IndexRequest),
}

impl IndexItem {
    fn key(&self) -> (u32, &str) {
        match self {
            IndexItem::Folder(f) => (f.seq, &f.name),
            IndexItem::Request(r) => (r.seq, &r.name),
        }
    }
}

/// Sidebar data for one collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceIndex {
    pub collection_name: String,
    pub root: IndexFolder,
    root_hash: [u8; 32],
}

/// Alias matching the task spec's `Index::open`.
pub type Index = WorkspaceIndex;

/// Where the index came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Loaded from the cache file (not yet revalidated).
    Cached,
    /// Built from disk (no usable cache).
    Built,
}

/// A file that could not be indexed (it is left out until it parses again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError {
    pub path: String,
    pub message: String,
}

/// What a revalidation found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexDelta {
    pub added: Vec<IndexRequest>,
    pub changed: Vec<IndexRequest>,
    /// Paths that disappeared (a rename shows up as removed + added).
    pub removed: Vec<String>,
    /// Folder set, folder names/seqs or the collection name changed.
    pub folders_changed: bool,
    /// Number of request files that were actually parsed.
    pub parsed: usize,
    /// Files that failed to parse and were left out of the index.
    pub errors: Vec<ScanError>,
}

impl IndexDelta {
    /// True when nothing visible changed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.changed.is_empty()
            && self.removed.is_empty()
            && !self.folders_changed
    }
}

/// A directory named by the environment variable `var` (empty or unset: none).
///
/// `RIGEL_CONFIG_DIR`, `RIGEL_CACHE_DIR` and `RIGEL_DATA_DIR` move Rigel's
/// per-user files, so tests and sandboxes never touch the real ones.
pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Private cache directory for Rigel: `RIGEL_CACHE_DIR`, else the OS location.
pub fn default_cache_dir() -> Option<PathBuf> {
    env_dir("RIGEL_CACHE_DIR")
        .or_else(|| ProjectDirs::from("dev", "rigel", "Rigel").map(|d| d.cache_dir().to_owned()))
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
}

#[derive(Deserialize)]
struct Head {
    name: String,
    #[serde(default)]
    seq: u32,
    #[serde(default)]
    method: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    kind: rigel_model::RequestKind,
}

type Lookup<'a> = HashMap<&'a str, &'a IndexRequest>;

impl WorkspaceIndex {
    /// Load the cached index if valid, else build it from disk (and cache it).
    pub fn open(root: &Path, cache_dir: &Path) -> Result<(Self, Freshness), WorkspaceError> {
        let hash = root_hash(root);
        if let Some(idx) = read_cache(&cache_file(cache_dir, &hash), &hash) {
            return Ok((idx, Freshness::Cached));
        }
        let scan = scan(root, &HashMap::new(), hash)?;
        // Caching is best effort: a read-only cache dir must not block opening.
        let _ = scan.index.save(cache_dir);
        Ok((scan.index, Freshness::Built))
    }

    /// An index with no folders and no requests for `root` (a project without any
    /// top-level folder yet). Reads nothing besides canonicalizing `root`.
    pub fn empty(root: &Path, name: &str) -> Self {
        Self {
            collection_name: name.to_owned(),
            root: IndexFolder {
                name: name.to_owned(),
                seq: 0,
                path: String::new(),
                items: Vec::new(),
            },
            root_hash: root_hash(root),
        }
    }

    /// Persist this index atomically under `cache_dir`.
    pub fn save(&self, cache_dir: &Path) -> Result<(), WorkspaceError> {
        let payload = postcard::to_stdvec(self).map_err(|e| WorkspaceError::Encode {
            what: "index",
            message: e.to_string(),
        })?;
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&INDEX_VERSION.to_le_bytes());
        out.extend_from_slice(blake3::hash(&payload).as_bytes());
        out.extend_from_slice(&payload);
        let path = cache_file(cache_dir, &self.root_hash);
        crate::util::sweep_stale_tmp(cache_dir, crate::util::TMP_MAX_AGE);
        write_atomic(&path, &out).map_err(|source| WorkspaceError::Io { path, source })
    }

    /// Every request, depth first, in sidebar order.
    pub fn requests(&self) -> Vec<&IndexRequest> {
        fn go<'a>(f: &'a IndexFolder, out: &mut Vec<&'a IndexRequest>) {
            for item in &f.items {
                match item {
                    IndexItem::Folder(sub) => go(sub, out),
                    IndexItem::Request(r) => out.push(r),
                }
            }
        }
        let mut out = Vec::new();
        go(&self.root, &mut out);
        out
    }

    /// Forget the file stamps of `paths` so the next [`revalidate`](Self::revalidate)
    /// re-parses them. For writes the caller knows about (a sidebar reorder rewrites
    /// `seq`, keeping the file length): a rewrite within one timestamp tick would
    /// otherwise look unchanged.
    pub fn invalidate(&mut self, paths: &[&str]) {
        fn go(f: &mut IndexFolder, paths: &[&str]) {
            for item in &mut f.items {
                match item {
                    IndexItem::Folder(sub) => go(sub, paths),
                    IndexItem::Request(r) if paths.contains(&r.path.as_str()) => {
                        r.mtime_ns = 0;
                        r.len = 0;
                    }
                    IndexItem::Request(_) => {}
                }
            }
        }
        go(&mut self.root, paths);
    }

    /// Number of requests, without collecting them (the status bar and the
    /// sidebar ask on every frame; [`requests`](Self::requests) allocates).
    pub fn request_count(&self) -> usize {
        fn go(f: &IndexFolder) -> usize {
            f.items
                .iter()
                .map(|i| match i {
                    IndexItem::Folder(sub) => go(sub),
                    IndexItem::Request(_) => 1,
                })
                .sum()
        }
        go(&self.root)
    }

    fn folders(&self) -> Vec<(&str, &str, u32)> {
        fn go<'a>(f: &'a IndexFolder, out: &mut Vec<(&'a str, &'a str, u32)>) {
            out.push((&f.path, &f.name, f.seq));
            for item in &f.items {
                if let IndexItem::Folder(sub) = item {
                    go(sub, out);
                }
            }
        }
        let mut out = Vec::new();
        go(&self.root, &mut out);
        out
    }

    /// Stat every file in parallel and re-parse only added or changed ones.
    /// Returns the up-to-date index and what changed. The caller decides
    /// whether to [`save`](Self::save) it.
    pub fn revalidate(&self, root: &Path) -> Result<(Self, IndexDelta), WorkspaceError> {
        let old_reqs = self.requests();
        let old: Lookup = old_reqs.iter().map(|r| (r.path.as_str(), *r)).collect();
        let scan = scan(root, &old, self.root_hash)?;
        let new = scan.index;

        let new_reqs = new.requests();
        let mut delta = IndexDelta {
            parsed: scan.parsed,
            errors: scan.errors,
            ..IndexDelta::default()
        };
        let mut seen: HashSet<&str> = HashSet::with_capacity(new_reqs.len());
        for r in &new_reqs {
            seen.insert(&r.path);
            match old.get(r.path.as_str()) {
                None => delta.added.push((*r).clone()),
                Some(o) if *o != *r => delta.changed.push((*r).clone()),
                Some(_) => {}
            }
        }
        delta.removed = old_reqs
            .iter()
            .filter(|r| !seen.contains(r.path.as_str()))
            .map(|r| r.path.clone())
            .collect();
        delta.folders_changed =
            self.collection_name != new.collection_name || self.folders() != new.folders();
        drop(new_reqs);
        Ok((new, delta))
    }
}

struct Scan {
    index: WorkspaceIndex,
    parsed: usize,
    errors: Vec<ScanError>,
}

fn scan(root: &Path, old: &Lookup, root_hash: [u8; 32]) -> Result<Scan, WorkspaceError> {
    let manifest_path = root.join(COLLECTION_FILE);
    if !manifest_path.is_file() {
        return Err(FsError::NotACollection(root.to_owned()).into());
    }
    let manifest: Manifest = parse_toml(&manifest_path)?;

    let parsed = AtomicUsize::new(0);
    let errors = Mutex::new(Vec::new());
    let fail = |rel: &str, message: String| {
        if let Ok(mut e) = errors.lock() {
            e.push(ScanError {
                path: rel.to_owned(),
                message,
            });
        }
        Ok(None)
    };

    let tree = walk(root, root, true, &|path: &Path, rel: &str| {
        // Stat first, then read: a concurrent write is caught next time.
        let md = match std::fs::metadata(path) {
            Ok(md) => md,
            Err(e) => return fail(rel, e.to_string()),
        };
        let (mtime_ns, len) = stamp(&md);
        if let Some(o) = old.get(rel)
            && o.mtime_ns == mtime_ns
            && o.len == len
        {
            return Ok(Some((*o).clone()));
        }
        parsed.fetch_add(1, Ordering::Relaxed);
        match parse_toml::<Head>(path) {
            Ok(h) => Ok(Some(IndexRequest {
                path: rel.to_owned(),
                name: h.name,
                // Non-HTTP items show their kind badge where the method goes.
                method: h.kind.badge().map_or(h.method, str::to_owned),
                url: h.url,
                seq: h.seq,
                mtime_ns,
                len,
            })),
            Err(e) => fail(rel, e.to_string()),
        }
    })?;

    let mut root_folder = into_folder(tree);
    root_folder.name = manifest.name.clone();
    let mut errors = errors.into_inner().unwrap_or_default();
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Scan {
        index: WorkspaceIndex {
            collection_name: manifest.name,
            root: root_folder,
            root_hash,
        },
        parsed: parsed.into_inner(),
        errors,
    })
}

fn into_folder(d: Dir<Option<IndexRequest>>) -> IndexFolder {
    let mut items: Vec<IndexItem> = d
        .items
        .into_iter()
        .filter_map(|n| match n {
            Node::Dir(sub) => Some(IndexItem::Folder(into_folder(*sub))),
            Node::Req(value) => value.map(IndexItem::Request),
        })
        .collect();
    items.sort_by(|a, b| a.key().cmp(&b.key()));
    IndexFolder {
        name: d.meta.name.unwrap_or(d.dir_name),
        seq: d.meta.seq,
        path: d.path,
        items,
    }
}

fn root_hash(root: &Path) -> [u8; 32] {
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    *blake3::hash(canon.as_os_str().as_encoded_bytes()).as_bytes()
}

fn cache_file(cache_dir: &Path, hash: &[u8; 32]) -> PathBuf {
    let hex = blake3::Hash::from_bytes(*hash).to_hex();
    cache_dir.join(format!("index-{}.bin", &hex.as_str()[..32]))
}

fn read_cache(path: &Path, hash: &[u8; 32]) -> Option<WorkspaceIndex> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < HEADER_LEN || &bytes[..4] != MAGIC {
        return None;
    }
    if bytes[4..8] != INDEX_VERSION.to_le_bytes() {
        return None;
    }
    let payload = &bytes[HEADER_LEN..];
    if blake3::hash(payload).as_bytes() != &bytes[8..HEADER_LEN] {
        return None;
    }
    let idx: WorkspaceIndex = postcard::from_bytes(payload).ok()?;
    (idx.root_hash == *hash).then_some(idx)
}
