//! The secrets vault (ADR 0037): every secret value of a project lives in one encrypted
//! file in Rigel's app-data folder, sealed with AES-256-GCM under one master key that the OS
//! protects (one keychain item on macOS and Linux, DPAPI on Windows). Reading all of a
//! project's secrets therefore costs one keychain prompt per process, not one per secret.
//!
//! * File: `<secrets dir>/<project id>.vault`, mode 0600 on Unix. Layout: magic, version,
//!   96-bit random nonce, ciphertext and tag. The plaintext is a JSON map of
//!   [`SecretKey::account`] to value. The AAD is the format version plus the project id, so a
//!   vault copied to another project does not open.
//! * Writes are read-modify-write under a cross-process file lock (the app and the CLI share
//!   the files): lock, re-read from disk, change, write a temp file, fsync, rename, unlock.
//! * Reads are served from an in-memory copy per project, re-read when the file changes.
//! * Values are never logged, shown in `Debug` or put in an error.

#[cfg(windows)]
mod dpapi;
mod key;
mod keyring_backend;
#[cfg(test)]
mod tests;

pub use key::{KeyBackend, MasterKey};
pub use keyring_backend::{KEY_ACCOUNT, KEY_SERVICE, OsKeyBackend, key_file_fallback_in_use};

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use crate::{ResetReport, Result, SecretError, SecretKey, SecretStore};

const MAGIC: &[u8; 6] = b"RGLVLT";
const VERSION: u8 = 1;
const HEADER_LEN: usize = MAGIC.len() + 1 + NONCE_LEN;

/// Where vault files live: `RIGEL_SECRETS_DIR`, else `$RIGEL_DATA_DIR/secrets`, else the OS
/// per-user data folder (macOS `~/Library/Application Support/Rigel/secrets`, Windows
/// `%LOCALAPPDATA%\Rigel\secrets`, Linux `$XDG_DATA_HOME/rigel/secrets`).
pub fn default_dir() -> PathBuf {
    let set = |v: &str| {
        std::env::var_os(v)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    if let Some(d) = set("RIGEL_SECRETS_DIR") {
        return d;
    }
    if let Some(d) = set("RIGEL_DATA_DIR") {
        return d.join("secrets");
    }
    let leaf = if cfg!(target_os = "linux") {
        "rigel"
    } else {
        "Rigel"
    };
    directories::BaseDirs::new()
        .map(|b| b.data_local_dir().join(leaf).join("secrets"))
        .unwrap_or_else(|| std::env::temp_dir().join("rigel-secrets"))
}

/// File stamp used to notice another process rewriting a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    ino: u64,
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0;
    Some(Stamp {
        modified: m.modified().ok(),
        len: m.len(),
        ino,
    })
}

#[derive(Default)]
struct Cache {
    stamp: Option<Stamp>,
    map: Option<BTreeMap<String, String>>,
    /// The file at `stamp` is known not to open; not asked again until it changes or
    /// [`SecretStore::retry_key`].
    bad: Option<Bad>,
    /// The store's `retry_gen` this cache last caught up with.
    seen_retry: u64,
}

#[derive(Clone, Copy)]
enum Bad {
    Undecryptable,
    Newer,
}

impl Bad {
    fn of(e: &SecretError) -> Option<Self> {
        match e {
            SecretError::Undecryptable => Some(Self::Undecryptable),
            SecretError::NewerFormat => Some(Self::Newer),
            _ => None,
        }
    }
    fn error(self) -> SecretError {
        match self {
            Self::Undecryptable => SecretError::Undecryptable,
            Self::Newer => SecretError::NewerFormat,
        }
    }
}

/// One project's cache, plus an `invalidate` that found it busy (a load may sit in a keychain
/// call holding the lock): the load's user clears it as soon as it lets go.
#[derive(Default)]
struct SlotInner {
    cache: Mutex<Cache>,
    pending: std::sync::atomic::AtomicBool,
}

type Slot = Arc<SlotInner>;

/// The master key as this process knows it: loaded once, or the reason it could not be (kept
/// so a locked keychain is not asked again on every read; [`SecretStore::retry_key`] clears it).
#[derive(Default)]
struct KeyState {
    key: Option<MasterKey>,
    failed: Option<SecretError>,
    /// The store's `retry_gen` this state last caught up with.
    seen_retry: u64,
}

/// Why a vault file did not open.
enum OpenFail {
    /// Wrong key, a changed file, or not a vault.
    Undecryptable,
    /// A format version this build does not know.
    Newer,
}

/// Store of secrets in encrypted per-project vault files.
pub struct VaultStore {
    dir: PathBuf,
    backend: Arc<dyn KeyBackend>,
    key: Mutex<KeyState>,
    projects: Mutex<HashMap<String, Slot>>,
    /// Bumped by `retry_key`, which never waits: the next key or cache use catches up.
    retry_gen: AtomicU64,
    #[cfg(test)]
    fail_write: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for VaultStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultStore")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| SecretError::Poisoned)
}

fn io_err(what: &str, e: &io::Error) -> SecretError {
    SecretError::Vault(format!("{what}: {e}"))
}

impl VaultStore {
    /// A store over `dir` whose master key comes from `backend`.
    pub fn new(dir: impl Into<PathBuf>, backend: Arc<dyn KeyBackend>) -> Self {
        Self {
            dir: dir.into(),
            backend,
            key: Mutex::new(KeyState::default()),
            projects: Mutex::new(HashMap::new()),
            retry_gen: AtomicU64::new(0),
            #[cfg(test)]
            fail_write: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The store the apps use: [`default_dir`] and the OS-protected master key.
    pub fn open_default() -> Self {
        let dir = default_dir();
        let backend = Arc::new(OsKeyBackend::new(dir.clone()));
        Self::new(dir, backend)
    }

    /// The vault file of a scope (project id).
    pub fn path_for(&self, scope: &str) -> PathBuf {
        self.dir.join(format!("{}.vault", file_stem(scope)))
    }

    fn slot(&self, scope: &str) -> Result<Slot> {
        let mut map = lock(&self.projects)?;
        Ok(map.entry(scope.to_owned()).or_default().clone())
    }

    /// The master key, loaded from the backend once per store. A failure is remembered (no
    /// new prompt on every call) until [`SecretStore::retry_key`].
    fn master_key(&self) -> Result<MasterKey> {
        let mut g = lock(&self.key)?;
        let rg = self.retry_gen.load(Ordering::SeqCst);
        if g.seen_retry != rg {
            g.seen_retry = rg;
            g.failed = None;
        }
        if let Some(k) = g.key {
            return Ok(k);
        }
        if let Some(again) = g.failed.as_ref().and_then(clone_key_error) {
            return Err(again);
        }
        match self.backend.load_or_create() {
            Ok(k) => {
                g.key = Some(k);
                Ok(k)
            }
            Err(e) => match clone_key_error(&e) {
                // Only a definite key problem is remembered; a lock-folder or I/O error is
                // returned as it is and tried again next time.
                Some(again) => {
                    g.failed = Some(e);
                    Err(again)
                }
                None => Err(e),
            },
        }
    }

    /// Ask the backend again (another process may have replaced the key). `Some(key)` only
    /// when it differs from the one in use.
    fn rotated_key(&self, current: &MasterKey) -> Result<Option<MasterKey>> {
        let fresh = self.backend.load_or_create()?;
        if &fresh == current {
            return Ok(None);
        }
        lock(&self.key)?.key = Some(fresh);
        Ok(Some(fresh))
    }

    /// Apply the `invalidate` / `retry_key` calls made while this cache was busy.
    fn catch_up(&self, slot: &SlotInner, c: &mut Cache) {
        if slot.pending.swap(false, Ordering::SeqCst) {
            *c = Cache::default();
        }
        let rg = self.retry_gen.load(Ordering::SeqCst);
        if c.seen_retry != rg {
            c.bad = None;
            c.seen_retry = rg;
        }
    }

    /// Clear a cache whose `invalidate` found it busy, now that its user has let go. Never
    /// waits: if another user holds it, that user flushes in turn.
    fn flush(&self, scope: &str) {
        let Ok(slot) = self.slot(scope) else {
            return;
        };
        if slot.pending.load(Ordering::SeqCst)
            && let Ok(mut c) = slot.cache.try_lock()
            && slot.pending.swap(false, Ordering::SeqCst)
        {
            *c = Cache::default();
        }
    }

    /// Whether a project's decrypted map is held in memory (tests).
    #[cfg(test)]
    fn is_cached(&self, scope: &str) -> bool {
        self.slot(scope)
            .ok()
            .and_then(|s| s.cache.lock().ok().map(|c| c.map.is_some()))
            .unwrap_or(false)
    }

    fn read_disk(&self, scope: &str) -> Result<BTreeMap<String, String>> {
        let bytes = match std::fs::read(self.path_for(scope)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(io_err("could not read the secrets vault", &e)),
        };
        let key = self.master_key()?;
        match open(&key, scope, &bytes) {
            Ok(m) => Ok(m),
            Err(OpenFail::Newer) => Err(SecretError::NewerFormat),
            Err(OpenFail::Undecryptable) => {
                // Before giving up, check the key was not replaced by another process.
                if let Ok(Some(fresh)) = self.rotated_key(&key)
                    && let Ok(m) = open(&fresh, scope, &bytes)
                {
                    return Ok(m);
                }
                Err(SecretError::Undecryptable)
            }
        }
    }

    /// Run `f` on the current contents of a project's vault (cached while unchanged).
    fn with_map<R>(
        &self,
        scope: &str,
        f: impl FnOnce(&BTreeMap<String, String>) -> R,
    ) -> Result<R> {
        let out = self.with_map_in(scope, f);
        self.flush(scope);
        out
    }

    fn with_map_in<R>(
        &self,
        scope: &str,
        f: impl FnOnce(&BTreeMap<String, String>) -> R,
    ) -> Result<R> {
        let slot = self.slot(scope)?;
        let mut c = lock(&slot.cache)?;
        self.catch_up(&slot, &mut c);
        let path = self.path_for(scope);
        let now = stamp_of(&path);
        if c.stamp == now
            && let Some(b) = c.bad
        {
            return Err(b.error());
        }
        if c.map.is_none() || c.stamp != now {
            c.map = None;
            c.bad = None;
            match self.read_disk(scope) {
                Ok(m) => {
                    c.map = Some(m);
                    c.stamp = now;
                }
                Err(e) => {
                    if let Some(b) = Bad::of(&e) {
                        c.bad = Some(b);
                        c.stamp = now;
                    }
                    return Err(e);
                }
            }
        }
        match c.map.as_ref() {
            Some(m) => Ok(f(m)),
            None => Ok(f(&BTreeMap::new())),
        }
    }

    /// Read-modify-write under the in-process and cross-process locks. `change` returns
    /// whether the map changed (and so must be written).
    fn modify(
        &self,
        scope: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> bool,
    ) -> Result<()> {
        let out = self.modify_in(scope, change);
        self.flush(scope);
        out
    }

    fn modify_in(
        &self,
        scope: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> bool,
    ) -> Result<()> {
        let slot = self.slot(scope)?;
        let mut c = lock(&slot.cache)?;
        self.catch_up(&slot, &mut c);
        if c.stamp == stamp_of(&self.path_for(scope))
            && let Some(b) = c.bad
        {
            return Err(b.error());
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| io_err("could not create the vault folder", &e))?;
        restrict_dir(&self.dir);
        let lock_path = self.dir.join(format!("{}.lock", file_stem(scope)));
        let _file_lock = FileLock::acquire(&lock_path)?;
        // Always the disk, never the cache: another process may have written since.
        // A vault that cannot be opened is never overwritten (that would destroy secrets
        // that a fixed key could still read): the error says how to reset it on purpose.
        let mut map = match self.read_disk(scope) {
            Ok(m) => m,
            Err(e) => {
                if let Some(b) = Bad::of(&e) {
                    c.bad = Some(b);
                    c.stamp = stamp_of(&self.path_for(scope));
                }
                return Err(e);
            }
        };
        c.bad = None;
        let path = self.path_for(scope);
        if !change(&mut map) {
            c.stamp = stamp_of(&path);
            c.map = Some(map);
            return Ok(());
        }
        let key = self.master_key()?;
        let bytes = seal(&key, scope, &map)?;
        #[cfg(test)]
        let fail = self.fail_write.load(Ordering::SeqCst);
        #[cfg(not(test))]
        let fail = false;
        write_atomic(&path, &bytes, fail)
            .map_err(|e| io_err("could not save the secrets vault", &e))?;
        c.stamp = stamp_of(&path);
        c.map = Some(map);
        Ok(())
    }
}

impl SecretStore for VaultStore {
    fn get(&self, key: &SecretKey) -> Result<Option<String>> {
        self.with_map(&key.scope, |m| m.get(&key.account()).cloned())
    }

    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        let account = key.account();
        self.modify(&key.scope, |m| {
            if m.get(&account).is_some_and(|v| v == value) {
                return false;
            }
            m.insert(account, value.to_owned());
            true
        })
    }

    fn contains(&self, key: &SecretKey) -> Result<bool> {
        let account = key.account();
        self.with_map(&key.scope, |m| {
            m.keys().any(|k| k.eq_ignore_ascii_case(&account))
        })
    }

    fn set_new(&self, key: &SecretKey, value: &str) -> Result<bool> {
        let account = key.account();
        let mut stored = false;
        self.modify(&key.scope, |m| {
            if m.keys().any(|k| k.eq_ignore_ascii_case(&account)) {
                return false;
            }
            m.insert(account, value.to_owned());
            stored = true;
            true
        })?;
        Ok(stored)
    }

    fn delete(&self, key: &SecretKey) -> Result<()> {
        if !self.path_for(&key.scope).exists() {
            return Ok(());
        }
        let account = key.account();
        self.modify(&key.scope, |m| m.remove(&account).is_some())
    }

    /// Never waits: callers are on the UI thread, and a load may sit in a keychain call
    /// holding the lock. A busy cache is marked and cleared by the load's user as soon as it
    /// lets go ([`Self::flush`]), so nothing stays in memory after a project closes.
    fn invalidate(&self, scope: &str) {
        let Ok(slot) = self.slot(scope) else {
            return;
        };
        slot.pending.store(true, Ordering::SeqCst);
        self.flush(scope);
    }

    /// Never waits (see [`Self::invalidate`]).
    fn retry_key(&self) {
        self.retry_gen.fetch_add(1, Ordering::SeqCst);
    }

    fn reset(&self, scope: &str, force: bool) -> Result<Option<String>> {
        *lock(&self.key)? = KeyState::default();
        match self.reset_one(scope, force, false, false)? {
            Reset::Aside(name) => Ok(Some(name)),
            Reset::NoFile => Ok(None),
            Reset::Readable => Err(SecretError::Vault(
                "this vault opens fine, so there is nothing to reset".into(),
            )),
            Reset::Newer => Err(SecretError::NewerFormat),
        }
    }

    fn reset_all(&self, force: bool) -> Result<ResetReport> {
        self.reset_all_impl(force, false)
    }

    fn reset_preview(&self, scope: Option<&str>, force: bool) -> Result<ResetReport> {
        match scope {
            None => self.reset_all_impl(force, true),
            Some(scope) => {
                let mut r = ResetReport::default();
                match self.reset_one(scope, force, false, true) {
                    Ok(Reset::Aside(n)) => r.set_aside.push(n),
                    Ok(Reset::Newer) => r.newer.push(format!("{}.vault", file_stem(scope))),
                    Ok(Reset::NoFile) => {}
                    Ok(Reset::Readable) => {
                        return Err(SecretError::Vault(
                            "this vault opens fine, so there is nothing to reset".into(),
                        ));
                    }
                    Err(e) => return Err(e),
                }
                Ok(r)
            }
        }
    }
}

/// What [`VaultStore::reset_one`] did.
enum Reset {
    NoFile,
    Readable,
    Newer,
    Aside(String),
}

impl VaultStore {
    /// Every directory entry whose real name ends in `.vault` (sync-conflict copies such as
    /// `p (1).vault` included), sorted. [`vault_exists`] counts exactly the same entries.
    fn vault_entries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".vault"))
            .collect();
        names.sort();
        names
    }

    fn reset_all_impl(&self, force: bool, dry: bool) -> Result<ResetReport> {
        *lock(&self.key)? = KeyState::default();
        let mut report = ResetReport::default();
        let mut strays = Vec::new();
        for name in self.vault_entries() {
            let stem = name.strip_suffix(".vault").unwrap_or(&name);
            // A canonical name maps to a scope, so the file can be tried with its key.
            let scope = scope_from_stem(stem).filter(|s| file_stem(s) == stem);
            let Some(scope) = scope else {
                strays.push(name);
                continue;
            };
            match self.reset_one(&scope, force, true, dry)? {
                Reset::Aside(n) => report.set_aside.push(n),
                Reset::Newer => report.newer.push(name),
                Reset::NoFile | Reset::Readable => {}
            }
        }
        // Files Rigel did not name itself can never be opened (the project id is part of
        // what seals them) and would block creating a new key: set them aside by real name.
        for name in strays {
            if dry {
                report.set_aside.push(name);
            } else {
                report.set_aside.push(set_aside(&self.dir.join(&name))?);
            }
        }
        if !dry {
            self.backend.forget_if_unusable();
            *lock(&self.key)? = KeyState::default();
        }
        Ok(report)
    }

    /// Set one vault aside if (and only if) it cannot be opened. A key that is merely
    /// unavailable refuses unless `force`; a readable vault is never set aside; a vault of a
    /// newer Rigel is reported, not touched; a missing key is only handled by a reset of
    /// everything (`all_ok`). With `dry` nothing is changed.
    fn reset_one(&self, scope: &str, force: bool, all_ok: bool, dry: bool) -> Result<Reset> {
        let slot = self.slot(scope)?;
        let mut c = lock(&slot.cache)?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| io_err("could not create the vault folder", &e))?;
        let lock_path = self.dir.join(format!("{}.lock", file_stem(scope)));
        let _file_lock = FileLock::acquire(&lock_path)?;
        let path = self.path_for(scope);
        *c = Cache::default();
        if !path.exists() {
            return Ok(Reset::NoFile);
        }
        match self.read_disk(scope) {
            Ok(_) => return Ok(Reset::Readable),
            Err(SecretError::Undecryptable) => {}
            Err(SecretError::KeyMissing(_)) if all_ok => {}
            Err(SecretError::NewerFormat) => return Ok(Reset::Newer),
            Err(e @ SecretError::KeyUnavailable(_)) if force => drop(e),
            Err(e) => return Err(e),
        }
        if dry {
            return Ok(Reset::Aside(format!("{}.vault", file_stem(scope))));
        }
        let name = set_aside(&path)?;
        if !all_ok {
            // A key that cannot be used any more goes aside too, and the process forgets
            // what it knew about the key.
            self.backend.forget_if_unusable();
            *lock(&self.key)? = KeyState::default();
        }
        Ok(Reset::Aside(name))
    }
}

/// Rename `path` to `<name>.unreadable-<unix time>` (with a counter if that exists), never
/// overwriting anything. Returns the new file name.
fn set_aside(path: &Path) -> Result<String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for n in 0..1000 {
        let cand = if n == 0 {
            format!("{name}.unreadable-{stamp}")
        } else {
            format!("{name}.unreadable-{stamp}-{n}")
        };
        let target = dir.join(&cand);
        // create_new claims the name; the rename then replaces the empty placeholder.
        match create_private(&target) {
            Ok(_) => {
                return match std::fs::rename(path, &target) {
                    Ok(()) => Ok(cand),
                    Err(e) => {
                        let _ = std::fs::remove_file(&target);
                        Err(io_err("could not set the secrets vault aside", &e))
                    }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err("could not set the secrets vault aside", &e)),
        }
    }
    Err(SecretError::Vault(
        "could not find a free name to set the vault aside".into(),
    ))
}

/// The process-wide vault store every app and CLI command uses.
pub fn default_store() -> Arc<dyn SecretStore> {
    static STORE: OnceLock<Arc<VaultStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(VaultStore::open_default()))
        .clone()
}

/// File-name form of a scope: letters, digits, `-` and `_` stay; the rest becomes `%XX`.
fn file_stem(scope: &str) -> String {
    if scope.is_empty() {
        return "%empty".to_owned();
    }
    let mut out = String::with_capacity(scope.len());
    for b in scope.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn aad(scope: &str) -> Vec<u8> {
    let mut a = Vec::with_capacity(scope.len() + 12);
    a.extend_from_slice(b"rigel-vault");
    a.push(VERSION);
    a.extend_from_slice(scope.as_bytes());
    a
}

fn cipher(key: &MasterKey) -> Option<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .ok()
        .map(LessSafeKey::new)
}

fn seal(key: &MasterKey, scope: &str, map: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    aws_lc_rs::rand::fill(&mut nonce)
        .map_err(|_| SecretError::Vault("the OS random generator failed".into()))?;
    let mut buf = serde_json::to_vec(map)
        .map_err(|_| SecretError::Vault("could not encode the secrets".into()))?;
    let c = cipher(key).ok_or_else(|| SecretError::Vault("invalid master key".into()))?;
    c.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad(scope)),
        &mut buf,
    )
    .map_err(|_| SecretError::Vault("encryption failed".into()))?;
    let mut out = Vec::with_capacity(HEADER_LEN + buf.len());
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&buf);
    Ok(out)
}

/// Decrypt a vault: wrong key, tampered or foreign file, or a newer format.
fn open(
    key: &MasterKey,
    scope: &str,
    file: &[u8],
) -> std::result::Result<BTreeMap<String, String>, OpenFail> {
    use OpenFail::{Newer, Undecryptable};
    if file.len() < MAGIC.len() + 1 || &file[..MAGIC.len()] != MAGIC {
        return Err(Undecryptable);
    }
    if file[MAGIC.len()] > VERSION {
        return Err(Newer);
    }
    if file[MAGIC.len()] != VERSION || file.len() < HEADER_LEN + AES_256_GCM.tag_len() {
        return Err(Undecryptable);
    }
    let nonce: [u8; NONCE_LEN] = file[MAGIC.len() + 1..HEADER_LEN]
        .try_into()
        .map_err(|_| Undecryptable)?;
    let mut buf = file[HEADER_LEN..].to_vec();
    let plain = cipher(key)
        .ok_or(Undecryptable)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad(scope)),
            &mut buf,
        )
        .map_err(|_| Undecryptable)?;
    serde_json::from_slice(plain).map_err(|_| Undecryptable)
}

/// A copy of a definite key problem (errors are not `Clone`); `None` for anything else
/// (a lock-folder or I/O error), which is not remembered.
fn clone_key_error(e: &SecretError) -> Option<SecretError> {
    match e {
        SecretError::KeyUnavailable(m) => Some(SecretError::KeyUnavailable(m.clone())),
        SecretError::KeyMissing(m) => Some(SecretError::KeyMissing(m.clone())),
        _ => None,
    }
}

/// The scope a vault file name stands for (the reverse of [`file_stem`]).
fn scope_from_stem(stem: &str) -> Option<String> {
    if stem == "%empty" {
        return Some(String::new());
    }
    let b = stem.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = stem.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Whether any vault file exists in `dir` (a key must not be created beside saved secrets).
pub(crate) fn vault_exists(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".vault"))
    })
}

/// Cross-process exclusive lock on a sidecar file, released on drop.
pub(crate) struct FileLock(File);

impl FileLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|e| io_err("could not open the vault lock", &e))?;
        f.lock()
            .map_err(|e| io_err("could not lock the secrets vault", &e))?;
        Ok(Self(f))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Open a new private (0600 on Unix) file for writing.
pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// Write `bytes` to `path` atomically: temp file in the same folder, fsync, rename. A
/// failure leaves the old file untouched and no temp file behind. `fail` (tests) fails just
/// before the rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], fail: bool) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("vault"),
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = create_private(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if fail {
            return Err(io::Error::other("injected failure"));
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn restrict_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = dir;
}
