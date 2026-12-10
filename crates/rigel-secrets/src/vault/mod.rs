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
pub use keyring_backend::OsKeyBackend;

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use crate::{Result, SecretError, SecretKey, SecretStore};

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
}

type Slot = Arc<Mutex<Cache>>;

/// Store of secrets in encrypted per-project vault files.
pub struct VaultStore {
    dir: PathBuf,
    backend: Arc<dyn KeyBackend>,
    key: Mutex<Option<MasterKey>>,
    projects: Mutex<HashMap<String, Slot>>,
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
            key: Mutex::new(None),
            projects: Mutex::new(HashMap::new()),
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

    /// The master key, loaded from the backend once per store.
    fn master_key(&self) -> Result<MasterKey> {
        let mut g = lock(&self.key)?;
        if let Some(k) = *g {
            return Ok(k);
        }
        let k = self.backend.load_or_create()?;
        *g = Some(k);
        Ok(k)
    }

    fn read_disk(&self, scope: &str) -> Result<BTreeMap<String, String>> {
        let bytes = match std::fs::read(self.path_for(scope)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(io_err("could not read the secrets vault", &e)),
        };
        let key = self.master_key()?;
        open(&key, scope, &bytes).ok_or(SecretError::Undecryptable)
    }

    /// Run `f` on the current contents of a project's vault (cached while unchanged).
    fn with_map<R>(
        &self,
        scope: &str,
        f: impl FnOnce(&BTreeMap<String, String>) -> R,
    ) -> Result<R> {
        let slot = self.slot(scope)?;
        let mut c = lock(&slot)?;
        let path = self.path_for(scope);
        let now = stamp_of(&path);
        if c.map.is_none() || c.stamp != now {
            c.map = None;
            c.map = Some(self.read_disk(scope)?);
            c.stamp = now;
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
        let slot = self.slot(scope)?;
        let mut c = lock(&slot)?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| io_err("could not create the vault folder", &e))?;
        restrict_dir(&self.dir);
        let lock_path = self.dir.join(format!("{}.lock", file_stem(scope)));
        let _file_lock = FileLock::acquire(&lock_path)?;
        // Always the disk, never the cache: another process may have written since.
        let mut map = match self.read_disk(scope) {
            Ok(m) => m,
            // A vault nobody can open must not block saving: start a fresh one.
            Err(SecretError::Undecryptable) => BTreeMap::new(),
            Err(e) => return Err(e),
        };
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

    fn delete(&self, key: &SecretKey) -> Result<()> {
        if !self.path_for(&key.scope).exists() {
            return Ok(());
        }
        let account = key.account();
        self.modify(&key.scope, |m| m.remove(&account).is_some())
    }

    fn invalidate(&self, scope: &str) {
        if let Ok(slot) = self.slot(scope)
            && let Ok(mut c) = slot.lock()
        {
            *c = Cache::default();
        }
    }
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

/// Decrypt a vault; `None` for a wrong key, a tampered or foreign file.
fn open(key: &MasterKey, scope: &str, file: &[u8]) -> Option<BTreeMap<String, String>> {
    if file.len() < HEADER_LEN + AES_256_GCM.tag_len()
        || &file[..MAGIC.len()] != MAGIC
        || file[MAGIC.len()] != VERSION
    {
        return None;
    }
    let nonce: [u8; NONCE_LEN] = file[MAGIC.len() + 1..HEADER_LEN].try_into().ok()?;
    let mut buf = file[HEADER_LEN..].to_vec();
    let plain = cipher(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad(scope)),
            &mut buf,
        )
        .ok()?;
    serde_json::from_slice(plain).ok()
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
