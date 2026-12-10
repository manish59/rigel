//! The OS-protected master key: one keychain item on macOS and Linux (service
//! `dev.rigel.Rigel`, account `Rigel Safe Storage`), DPAPI on Windows.

use std::path::PathBuf;

use super::key::{KeyBackend, MasterKey};
use crate::{Result, SecretError};

/// Keychain account of the master key.
pub const KEY_ACCOUNT: &str = "Rigel Safe Storage";

/// Master key kept by the operating system.
#[derive(Debug, Clone)]
pub struct OsKeyBackend {
    dir: PathBuf,
}

impl OsKeyBackend {
    /// Backend that keeps any key file next to the vaults in `dir`.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl KeyBackend for OsKeyBackend {
    fn load_or_create(&self) -> Result<MasterKey> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| SecretError::Vault(format!("could not create the vault folder: {e}")))?;
        // Two processes starting together must not each create a key.
        let _lock = super::FileLock::acquire(&self.dir.join(".master-key.lock"))?;
        platform(&self.dir)
    }
}

#[cfg(windows)]
fn platform(dir: &std::path::Path) -> Result<MasterKey> {
    super::dpapi::load_or_create(&dir.join("master.key.dpapi"))
}

#[cfg(not(windows))]
fn platform(dir: &std::path::Path) -> Result<MasterKey> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let decode = |s: &str| -> Result<MasterKey> {
        STANDARD
            .decode(s.trim())
            .ok()
            .and_then(|v| MasterKey::try_from(v).ok())
            .ok_or_else(|| SecretError::Vault("the saved master key is malformed".into()))
    };
    let file = dir.join("master.key");
    let via_keyring = (|| -> std::result::Result<MasterKey, String> {
        let entry = keyring::Entry::new(crate::SERVICE, KEY_ACCOUNT).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(s) => decode(&s).map_err(|e| e.to_string()),
            Err(keyring::Error::NoEntry) => {
                let k = super::key::random_key().map_err(|e| e.to_string())?;
                entry
                    .set_password(&STANDARD.encode(k))
                    .map_err(|e| e.to_string())?;
                Ok(k)
            }
            Err(e) => Err(e.to_string()),
        }
    })();
    match via_keyring {
        Ok(k) => Ok(k),
        Err(e) if cfg!(target_os = "linux") => {
            // No Secret Service (headless, minimal desktop): a private key file.
            warn_once(&e);
            file_key(&file, &decode)
        }
        Err(e) => Err(SecretError::Keychain(e)),
    }
}

#[cfg(not(windows))]
fn warn_once(why: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "rigel: no OS keychain available ({why}); keeping the secrets master key in a \
             private file (mode 0600) in Rigel's data folder instead"
        );
    }
}

#[cfg(not(windows))]
fn file_key(
    path: &std::path::Path,
    decode: &dyn Fn(&str) -> Result<MasterKey>,
) -> Result<MasterKey> {
    use base64::Engine as _;
    use std::io::Write;
    if let Ok(s) = std::fs::read_to_string(path) {
        return decode(&s);
    }
    let k = super::key::random_key()?;
    let mut f = super::create_private(path)
        .map_err(|e| SecretError::Vault(format!("could not save the master key: {e}")))?;
    f.write_all(
        base64::engine::general_purpose::STANDARD
            .encode(k)
            .as_bytes(),
    )
    .and_then(|()| f.sync_all())
    .map_err(|e| SecretError::Vault(format!("could not save the master key: {e}")))?;
    Ok(k)
}
