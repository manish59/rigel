//! Windows: the master key sealed with DPAPI for the current user, in a file next to the
//! vaults. No Credential Manager and no prompts.

use std::path::Path;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use super::key::{MasterKey, random_key};
use crate::{Result, SecretError};

fn fail(what: &str) -> SecretError {
    SecretError::Vault(format!("Windows could not {what} the secrets master key"))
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

/// Read the DPAPI-sealed key at `path`, or create and seal a fresh one.
pub(super) fn load_or_create(path: &Path) -> Result<MasterKey> {
    if let Ok(sealed) = std::fs::read(path) {
        let plain = transform(&sealed, false).ok_or_else(|| fail("unseal"))?;
        return MasterKey::try_from(plain).map_err(|_| fail("unseal"));
    }
    let k = random_key()?;
    let sealed = transform(&k, true).ok_or_else(|| fail("seal"))?;
    super::write_atomic(path, &sealed, false)
        .map_err(|e| SecretError::Vault(format!("could not save the master key: {e}")))?;
    Ok(k)
}
