//! Windows: the master key sealed with DPAPI for the current user, in a file next to the
//! vaults. No Credential Manager and no prompts.

use std::io::{ErrorKind, Write};
use std::path::Path;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use super::key::{MasterKey, random_key};
use crate::{Result, SecretError};

fn unseal_failed() -> SecretError {
    SecretError::KeyUnavailable(
        "Windows could not unlock the key that protects saved secrets (the Windows profile may \
         have been rebuilt or restored). Reset the project's secrets (`rigel secrets reset`) \
         and enter them again"
            .into(),
    )
}

/// Run a DPAPI call and copy out its result.
fn transform(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).ok()?,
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
        return None;
    }
    // SAFETY: on success the OS returns `cbData` readable bytes at `pbData`.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    // SAFETY: `pbData` was allocated by the OS for us and is not used afterwards.
    unsafe { LocalFree(out.pbData as _) };
    Some(v)
}

fn unseal(path: &Path) -> Result<Option<MasterKey>> {
    match std::fs::read(path) {
        Ok(sealed) => {
            let plain = transform(&sealed, false).ok_or_else(unseal_failed)?;
            MasterKey::try_from(plain)
                .map(Some)
                .map_err(|_| unseal_failed())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        // Any other read error is NOT "no key": never replace a key we merely failed to read.
        Err(e) => Err(SecretError::KeyUnavailable(format!(
            "could not read the key file: {e}"
        ))),
    }
}

/// Read the DPAPI-sealed key at `path`. Created only when the file does not exist and no
/// vault does, with create-new semantics (never renamed over an existing key).
pub(super) fn load_or_create(path: &Path, vaults_exist: bool) -> Result<MasterKey> {
    if let Some(k) = unseal(path)? {
        return Ok(k);
    }
    if vaults_exist {
        return Err(SecretError::KeyUnavailable(
            "the key is missing but saved secrets exist; reset the project's secrets \
             (`rigel secrets reset`) and enter them again"
                .into(),
        ));
    }
    let k = random_key()?;
    let sealed = transform(&k, true).ok_or_else(|| {
        SecretError::KeyUnavailable("Windows could not protect the new key".into())
    })?;
    match super::create_private(path) {
        Ok(mut f) => f
            .write_all(&sealed)
            .and_then(|()| f.sync_all())
            .map_err(|e| SecretError::KeyUnavailable(format!("could not save the key: {e}")))?,
        // Another process created it first: use theirs.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            return unseal(path)?.ok_or_else(unseal_failed);
        }
        Err(e) => {
            return Err(SecretError::KeyUnavailable(format!(
                "could not save the key: {e}"
            )));
        }
    }
    Ok(k)
}

/// After a reset: set the key file aside when it cannot be unsealed any more, so a new key
/// can be made. A key that still unseals is left alone.
pub(super) fn forget_if_unusable(path: &Path) {
    if matches!(unseal(path), Err(SecretError::KeyUnavailable(m)) if m.starts_with("Windows could not unlock"))
    {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let aside = path.with_extension(format!("dpapi.unreadable-{stamp}"));
        let _ = std::fs::rename(path, aside);
    }
}
