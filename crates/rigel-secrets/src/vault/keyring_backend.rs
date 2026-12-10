//! The OS-protected master key: one keychain item on macOS and Linux (service
//! `Rigel Safe Storage`, account `Rigel`), DPAPI on Windows.
//!
//! The rule everywhere: a key is created only when it provably does not exist, and never
//! next to saved secrets. Any other failure is "key unavailable" (nothing is changed), so a
//! locked keychain or a dismissed prompt can never make Rigel replace the key and strand
//! the saved secrets.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::key::{KeyBackend, MasterKey};
use crate::{Result, SecretError};

/// Keychain service of the master key. Deliberately not `dev.rigel.Rigel`, the service of
/// the old per-secret items that users may delete.
pub const KEY_SERVICE: &str = "Rigel Safe Storage";
/// Keychain account of the master key.
pub const KEY_ACCOUNT: &str = "Rigel";

static FALLBACK_IN_USE: AtomicBool = AtomicBool::new(false);

/// True when this process keeps the master key in a plain 0600 file because the system has
/// no keychain (Linux without a Secret Service). The app shows this once.
pub fn key_file_fallback_in_use() -> bool {
    FALLBACK_IN_USE.load(Ordering::Relaxed)
}

/// Master key kept by the operating system.
#[derive(Clone)]
pub struct OsKeyBackend {
    dir: PathBuf,
    /// A fake keychain (tests); `None` is the real one.
    ops: Option<Arc<dyn KeyringOps>>,
    /// The creation lock (tests); `None` is the fixed per-user one.
    lock: Option<PathBuf>,
    /// May a plain key file stand in when there is no keychain at all (Linux).
    file_fallback: bool,
}

impl OsKeyBackend {
    /// Backend that keeps any key file next to the vaults in `dir`.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            ops: None,
            lock: None,
            file_fallback: cfg!(target_os = "linux"),
        }
    }

    #[cfg(test)]
    fn with_ops(
        dir: PathBuf,
        ops: Arc<dyn KeyringOps>,
        lock: PathBuf,
        file_fallback: bool,
    ) -> Self {
        Self {
            dir,
            ops: Some(ops),
            lock: Some(lock),
            file_fallback,
        }
    }
}

/// One fixed per-user lock, independent of `RIGEL_SECRETS_DIR`, so two processes with
/// different vault folders still cannot create two keys for the one keychain item.
fn creation_lock_path() -> PathBuf {
    let base = directories::BaseDirs::new()
        .map(|b| b.data_local_dir().join("Rigel"))
        .unwrap_or_else(|| std::env::temp_dir().join("rigel-key-lock"));
    let _ = std::fs::create_dir_all(&base);
    base.join(".master-key.lock")
}

impl KeyBackend for OsKeyBackend {
    fn load_or_create(&self) -> Result<MasterKey> {
        let lock = self.lock.clone().unwrap_or_else(creation_lock_path);
        let _lock = super::FileLock::acquire(&lock)?;
        self.platform()
    }

    fn forget_if_unusable(&self) {
        #[cfg(windows)]
        super::dpapi::forget_if_unusable(&self.dir.join("master.key.dpapi"));
        // A key file that is not a key at all (a corrupt write) is set aside too.
        let file = self.dir.join("master.key");
        if let Ok(text) = std::fs::read_to_string(&file)
            && decode(&text).is_err()
        {
            let _ = super::set_aside(&file);
        }
    }
}

impl OsKeyBackend {
    #[cfg(windows)]
    fn platform(&self) -> Result<MasterKey> {
        let dir = &self.dir;
        std::fs::create_dir_all(dir)
            .map_err(|e| SecretError::Vault(format!("could not create the vault folder: {e}")))?;
        super::dpapi::load_or_create(&dir.join("master.key.dpapi"), super::vault_exists(dir))
    }

    #[cfg(not(windows))]
    fn platform(&self) -> Result<MasterKey> {
        match &self.ops {
            Some(ops) => load_with(&**ops, &self.dir, self.file_fallback),
            None => load_with(&RealKeyring, &self.dir, self.file_fallback),
        }
    }
}

/// Why a keychain call failed.
#[derive(Debug)]
pub(crate) enum KrError {
    /// There is no keychain service at all (no Secret Service / session bus).
    Absent,
    /// A session bus exists but nothing answers as a Secret Service (or it is locked).
    NoService,
    /// Anything else: locked, prompt dismissed, denied, a platform failure.
    Other(String),
}

/// The few keychain calls the master key needs (a fake in tests).
pub(crate) trait KeyringOps: Send + Sync {
    /// The stored key text, `None` when the item does not exist.
    fn get(&self) -> std::result::Result<Option<String>, KrError>;
    /// Create or replace the item.
    fn set(&self, value: &str) -> std::result::Result<(), KrError>;
}

#[cfg(not(windows))]
struct RealKeyring;

#[cfg(not(windows))]
impl RealKeyring {
    fn entry() -> std::result::Result<keyring::Entry, KrError> {
        keyring::Entry::new(KEY_SERVICE, KEY_ACCOUNT).map_err(|e| KrError::Other(e.to_string()))
    }
}

#[cfg(not(windows))]
fn classify(e: keyring::Error) -> KrError {
    match e {
        keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_)
            if no_session_bus() =>
        {
            KrError::Absent
        }
        keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_)
            if cfg!(target_os = "linux") =>
        {
            KrError::NoService
        }
        other => KrError::Other(other.to_string()),
    }
}

/// Linux: no D-Bus session at all, so no Secret Service can exist (headless, containers).
#[cfg(not(windows))]
fn no_session_bus() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let runtime_bus = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| Path::new(&d).join("bus"))
        .is_some_and(|p| p.exists());
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && !runtime_bus
}

#[cfg(not(windows))]
impl KeyringOps for RealKeyring {
    fn get(&self) -> std::result::Result<Option<String>, KrError> {
        match Self::entry()?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(classify(e)),
        }
    }
    fn set(&self, value: &str) -> std::result::Result<(), KrError> {
        Self::entry()?.set_password(value).map_err(classify)
    }
}

fn unavailable(what: impl std::fmt::Display) -> SecretError {
    SecretError::KeyUnavailable(what.to_string())
}

fn decode(s: &str) -> Result<MasterKey> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .ok()
        .and_then(|v| MasterKey::try_from(v).ok())
        .ok_or_else(|| {
            SecretError::KeyMissing(
                "the saved key is malformed (a corrupt keychain item or key file)".into(),
            )
        })
}

fn encode(k: &MasterKey) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(k)
}

fn missing_with_vaults(dir: &Path) -> SecretError {
    SecretError::KeyMissing(format!(
        "the key that unlocks your saved secrets is missing (they are in {}); restore it, or \
         reset all saved secrets and enter them again",
        dir.display()
    ))
}

/// The key file of the no-keychain fallback, when there is one.
fn read_key_file(dir: &Path) -> Result<Option<MasterKey>> {
    match std::fs::read_to_string(dir.join("master.key")) {
        Ok(s) => decode(&s).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unavailable(format!("could not read the key file: {e}"))),
    }
}

/// Read the key from the keychain, creating it only when there is none and no vault exists.
/// Linux without any keychain service falls back to a private key file under the same rules.
pub(crate) fn load_with(
    ops: &dyn KeyringOps,
    dir: &Path,
    file_fallback: bool,
) -> Result<MasterKey> {
    match ops.get() {
        Ok(Some(s)) => match decode(&s) {
            Ok(k) => Ok(k),
            // A malformed item guards nothing once no vault is left: replace it.
            Err(_) if !super::vault_exists(dir) => create_and_store(ops),
            Err(e) => Err(e),
        },
        Ok(None) => {
            // A key file left by an earlier run without a keychain still belongs to the vaults.
            match read_key_file(dir) {
                Ok(Some(k)) => return Ok(k),
                Ok(None) => {}
                Err(e) if super::vault_exists(dir) => return Err(e),
                Err(_) => {}
            }
            if super::vault_exists(dir) {
                return Err(missing_with_vaults(dir));
            }
            create_and_store(ops)
        }
        Err(KrError::Absent) if file_fallback => file_key(dir),
        Err(e) => Err(unavailable(describe(&e))),
    }
}

/// Make a new key, save it in the keychain and use what is stored afterwards (another process
/// may have won the race).
fn create_and_store(ops: &dyn KeyringOps) -> Result<MasterKey> {
    let k = super::key::random_key()?;
    ops.set(&encode(&k))
        .map_err(|e| unavailable(format!("could not save the key: {}", describe(&e))))?;
    match ops.get() {
        Ok(Some(s)) => decode(&s),
        _ => Err(unavailable("could not read back the key it just saved")),
    }
}

fn describe(e: &KrError) -> String {
    match e {
        KrError::Absent => "no keychain is available on this system".to_owned(),
        KrError::NoService => "No Secret Service is running, or it is locked (install or unlock \
             gnome-keyring or KWallet), or set RIGEL_SECRET_<NAME> instead"
            .to_owned(),
        KrError::Other(m) => format!("the keychain refused ({m}); unlock it and retry"),
    }
}

/// The no-keychain fallback: a private key file in the vault folder.
fn file_key(dir: &Path) -> Result<MasterKey> {
    use std::io::Write;
    let path = dir.join("master.key");
    let read = || read_key_file(dir);
    FALLBACK_IN_USE.store(true, Ordering::Relaxed);
    warn_once();
    match read() {
        Ok(Some(k)) => return Ok(k),
        Ok(None) => {}
        Err(e) if super::vault_exists(dir) => return Err(e),
        // Malformed and nothing left to protect: set it aside and start a new one.
        Err(SecretError::KeyMissing(_)) => {
            super::set_aside(&path)?;
        }
        Err(e) => return Err(e),
    }
    if super::vault_exists(dir) {
        return Err(missing_with_vaults(dir));
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| SecretError::Vault(format!("could not create the vault folder: {e}")))?;
    let k = super::key::random_key()?;
    match super::create_private(&path) {
        Ok(mut f) => f
            .write_all(encode(&k).as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| unavailable(format!("could not save the key file: {e}")))?,
        // Another process created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return read()?.ok_or_else(|| unavailable("the key file is empty"));
        }
        Err(e) => return Err(unavailable(format!("could not save the key file: {e}"))),
    }
    Ok(k)
}

fn warn_once() {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "rigel: no OS keychain is available; the key that protects saved secrets is kept in \
             a private file (mode 0600) in Rigel's data folder. Anyone who can read your files \
             can read your secrets."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        item: Mutex<Option<String>>,
        get_err: Mutex<Option<fn() -> KrError>>,
        gets: Mutex<usize>,
    }

    impl Fake {
        fn new(item: Option<&str>) -> Self {
            Self {
                item: Mutex::new(item.map(str::to_owned)),
                get_err: Mutex::new(None),
                gets: Mutex::new(0),
            }
        }
        fn failing(e: fn() -> KrError) -> Self {
            let f = Self::new(None);
            *f.get_err.lock().unwrap() = Some(e);
            f
        }
    }

    impl KeyringOps for Fake {
        fn get(&self) -> std::result::Result<Option<String>, KrError> {
            *self.gets.lock().unwrap() += 1;
            if let Some(e) = *self.get_err.lock().unwrap() {
                return Err(e());
            }
            Ok(self.item.lock().unwrap().clone())
        }
        fn set(&self, value: &str) -> std::result::Result<(), KrError> {
            *self.item.lock().unwrap() = Some(value.to_owned());
            Ok(())
        }
    }

    fn locked() -> KrError {
        KrError::Other("locked".into())
    }
    fn absent() -> KrError {
        KrError::Absent
    }

    #[test]
    fn creates_the_key_once_when_nothing_exists_and_reads_back_what_is_stored() {
        let t = tempfile::tempdir().unwrap();
        let f = Fake::new(None);
        let k1 = load_with(&f, t.path(), false).unwrap();
        let k2 = load_with(&f, t.path(), false).unwrap();
        assert_eq!(k1, k2);
    }

    #[test]
    fn a_locked_keychain_never_creates_a_key_or_a_key_file() {
        let t = tempfile::tempdir().unwrap();
        let f = Fake::failing(locked);
        let e = load_with(&f, t.path(), true).unwrap_err();
        assert!(matches!(e, SecretError::KeyUnavailable(_)), "{e}");
        assert!(f.item.lock().unwrap().is_none());
        assert!(!t.path().join("master.key").exists());
    }

    #[test]
    fn a_missing_item_next_to_saved_vaults_is_unavailable_not_a_new_key() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("p.vault"), b"x").unwrap();
        let f = Fake::new(None);
        let e = load_with(&f, t.path(), false).unwrap_err();
        assert!(matches!(e, SecretError::KeyMissing(_)), "{e}");
        let text = e.to_string();
        assert!(text.contains("rigel secrets reset --all") && text.contains("GitHub"));
        assert!(
            text.contains(&t.path().display().to_string()),
            "names the folder"
        );
        assert!(f.item.lock().unwrap().is_none(), "no key was created");
    }

    #[test]
    fn a_key_file_beside_vaults_is_used_when_the_keychain_item_is_missing() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("p.vault"), b"x").unwrap();
        std::fs::write(t.path().join("master.key"), encode(&[3; 32])).unwrap();
        let f = Fake::new(None);
        assert_eq!(load_with(&f, t.path(), true).unwrap(), [3; 32]);
        assert!(
            f.item.lock().unwrap().is_none(),
            "the keychain was not written"
        );
    }

    #[test]
    fn a_bus_without_a_secret_service_says_what_to_do() {
        let msg = describe(&KrError::NoService);
        assert!(msg.contains("No Secret Service") && msg.contains("RIGEL_SECRET_<NAME>"));
    }

    #[test]
    fn the_key_file_is_used_only_without_any_keychain_and_never_beside_vaults() {
        let t = tempfile::tempdir().unwrap();
        let f = Fake::failing(absent);
        let k = load_with(&f, t.path(), true).unwrap();
        assert_eq!(load_with(&f, t.path(), true).unwrap(), k, "stable");
        // Not allowed off Linux.
        assert!(load_with(&f, t.path(), false).is_err());
        // With a vault but no key file: refuse rather than invent a key.
        let t2 = tempfile::tempdir().unwrap();
        std::fs::write(t2.path().join("p.vault"), b"x").unwrap();
        assert!(load_with(&f, t2.path(), true).is_err());
        assert!(!t2.path().join("master.key").exists());
    }

    #[test]
    fn a_malformed_stored_key_beside_vaults_is_missing_not_replaced() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("p.vault"), b"x").unwrap();
        let f = Fake::new(Some("not base64 of 32 bytes"));
        let e = load_with(&f, t.path(), false).unwrap_err();
        assert!(matches!(e, SecretError::KeyMissing(_)), "{e}");
        assert_eq!(
            f.item.lock().unwrap().as_deref(),
            Some("not base64 of 32 bytes")
        );
    }

    #[test]
    fn a_malformed_stored_key_with_no_vault_left_is_replaced_once() {
        let t = tempfile::tempdir().unwrap();
        let f = Fake::new(Some("garbage"));
        let k = load_with(&f, t.path(), false).unwrap();
        assert_eq!(load_with(&f, t.path(), false).unwrap(), k);
    }

    /// A malformed key (keychain item, or key file) must not strand the user: reset --all,
    /// then saving works again.
    fn reset_all_then_set_works(item: Option<&str>, key_file: Option<&str>, fallback: bool) {
        use crate::{SecretKey, SecretStore, VaultStore};
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("secrets");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.vault"), b"not a vault").unwrap();
        // A sync-conflict copy under a name Rigel never made.
        std::fs::write(dir.join("p (1).vault"), b"copy").unwrap();
        if let Some(kf) = key_file {
            std::fs::write(dir.join("master.key"), kf).unwrap();
        }
        let ops: Arc<dyn KeyringOps> = Arc::new(if fallback {
            Fake::failing(absent)
        } else {
            Fake::new(item)
        });
        let backend = OsKeyBackend::with_ops(dir.clone(), ops, t.path().join("lock"), fallback);
        let store = VaultStore::new(&dir, Arc::new(backend));
        let key = SecretKey::new("p", None, "x");
        let e = store.set(&key, "v").unwrap_err();
        assert!(matches!(e, SecretError::KeyMissing(_)), "{e}");
        let r = store.reset_all(false).unwrap();
        assert_eq!(r.set_aside.len(), 2, "{r:?}");
        store.set(&key, "v").unwrap();
        assert_eq!(store.get(&key).unwrap().as_deref(), Some("v"));
    }

    #[test]
    fn malformed_keychain_item_then_reset_all_then_set_works() {
        reset_all_then_set_works(Some("garbage"), None, false);
    }

    #[test]
    fn malformed_key_file_then_reset_all_then_set_works() {
        reset_all_then_set_works(None, Some("garbage"), true);
    }
}
