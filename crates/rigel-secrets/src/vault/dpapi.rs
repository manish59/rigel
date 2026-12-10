//! Windows: the master key sealed with DPAPI for the current user, in a file next to the
//! vaults. No Credential Manager and no prompts.

use std::io::{ErrorKind, Write};
use std::path::Path;

use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use super::key::{MasterKey, random_key};
use crate::{Result, SecretError};

/// How a DPAPI call failed.
enum Fail {
    /// The data cannot be unsealed by any retry (corrupt, or sealed for another user or
    /// profile): the key is definitely gone.
    Bad,
    /// Anything else (a transient or environmental failure): try again later.
    Transient(u32),
}

/// Last-error codes that mean "this blob is not valid for this user": ERROR_INVALID_DATA,
/// ERROR_DECRYPTION_FAILED, NTE_BAD_DATA. NTE_BAD_KEY_STATE (0x8009000B) is not here: on a
/// domain-joined machine it can be transient (offline after a password change).
fn is_definite(code: u32) -> bool {
    matches!(code, 13 | 6001 | 0x8009_0005)
}

/// Result of reading the key file.
enum Unseal {
    Key(MasterKey),
    NotFound,
    Bad,
    Transient(String),
}

/// Run a DPAPI call and copy out its result.
fn transform(data: &[u8], protect: bool) -> std::result::Result<Vec<u8>, Fail> {
    let Ok(len) = u32::try_from(data.len()) else {
        return Err(Fail::Bad);
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` points at `data` for the whole call (DPAPI only reads it); `out` is
    // filled by the OS and freed with LocalFree after copying. The description, entropy,
    // reserved and prompt arguments are null.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };
    if ok == 0 || out.pbData.is_null() {
        // SAFETY: reads the calling thread's last-error value.
        let code = unsafe { GetLastError() };
        return Err(if !protect && is_definite(code) {
            Fail::Bad
        } else {
            Fail::Transient(code)
        });
    }
    // SAFETY: on success the OS returns `cbData` readable bytes at `pbData`.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    // SAFETY: `pbData` was allocated by the OS for us and is not used afterwards.
    unsafe { LocalFree(out.pbData as _) };
    Ok(v)
}

fn unseal(path: &Path) -> Unseal {
    match std::fs::read(path) {
        Ok(sealed) => match transform(&sealed, false) {
            // A key of the wrong size is bad data, not a reason to retry.
            Ok(plain) => MasterKey::try_from(plain).map_or(Unseal::Bad, Unseal::Key),
            Err(Fail::Bad) => Unseal::Bad,
            Err(Fail::Transient(code)) => {
                let hint = if code == 0x8009_000B {
                    ". If your password was reset or you are off the company network, sign in \
                     on the network and Retry; otherwise reset all saved secrets."
                } else {
                    ""
                };
                Unseal::Transient(format!(
                    "Windows error {code:#x} while unlocking the key{hint}"
                ))
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Unseal::NotFound,
        // Any other read error is NOT "no key": never replace a key we merely failed to read.
        Err(e) => Unseal::Transient(format!("could not read the key file: {e}")),
    }
}

fn bad_key() -> SecretError {
    SecretError::KeyMissing(
        "Windows can no longer unlock the key that protects saved secrets (the profile may have \
         been rebuilt or restored); retry, or reset all saved secrets and enter them again"
            .into(),
    )
}

/// Read the DPAPI-sealed key at `path`. Created only when the file does not exist and no
/// vault does, with create-new semantics (never renamed over an existing key).
pub(super) fn load_or_create(path: &Path, vaults_exist: bool) -> Result<MasterKey> {
    match unseal(path) {
        Unseal::Key(k) => return Ok(k),
        Unseal::Bad => return Err(bad_key()),
        Unseal::Transient(m) => return Err(SecretError::KeyUnavailable(m)),
        Unseal::NotFound => {}
    }
    if vaults_exist {
        return Err(SecretError::KeyMissing(format!(
            "the key is missing, but saved secrets exist in {}. Reset ALL saved secrets (every \
             project and the GitHub sign-in) with `rigel secrets reset --all` and enter them \
             again",
            path.parent().unwrap_or(path).display()
        )));
    }
    let k = random_key()?;
    let sealed = transform(&k, true)
        .map_err(|_| SecretError::KeyUnavailable("Windows could not protect the new key".into()))?;
    match super::create_private(path) {
        Ok(mut f) => f
            .write_all(&sealed)
            .and_then(|()| f.sync_all())
            .map_err(|e| SecretError::KeyUnavailable(format!("could not save the key: {e}")))?,
        // Another process created it first: use theirs.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            return match unseal(path) {
                Unseal::Key(k) => Ok(k),
                Unseal::Bad => Err(bad_key()),
                Unseal::Transient(m) => Err(SecretError::KeyUnavailable(m)),
                Unseal::NotFound => Err(SecretError::KeyUnavailable(
                    "the key file disappeared; try again".into(),
                )),
            };
        }
        Err(e) => {
            return Err(SecretError::KeyUnavailable(format!(
                "could not save the key: {e}"
            )));
        }
    }
    Ok(k)
}

/// After a reset: set the key file aside only when it definitely cannot be unsealed any more
/// (never on a transient failure), so a new key can be made. A key that works is left alone.
pub(super) fn forget_if_unusable(path: &Path) {
    if matches!(unseal(path), Unseal::Bad) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let aside = path.with_extension(format!("dpapi.unreadable-{stamp}"));
        let _ = std::fs::rename(path, aside);
    }
}
