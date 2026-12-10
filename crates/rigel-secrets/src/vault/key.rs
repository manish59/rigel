//! Where the vault's master key comes from.

use crate::Result;

/// A 256-bit AES key.
pub type MasterKey = [u8; 32];

/// Source of the one master key (an OS keychain item, a DPAPI-protected file, or a fake in
/// tests). Called once per process by the store, which caches the result.
pub trait KeyBackend: Send + Sync {
    /// Read the key, creating and saving a fresh one on first use.
    fn load_or_create(&self) -> Result<MasterKey>;
    /// Called after a project vault was reset: move a stored key aside if it can no longer
    /// be used at all (Windows profile rebuilt). Never discards a key that still works.
    fn forget_if_unusable(&self) {}
}

/// 32 random bytes from the OS generator.
pub(crate) fn random_key() -> Result<MasterKey> {
    let mut k = [0u8; 32];
    aws_lc_rs::rand::fill(&mut k)
        .map_err(|_| crate::SecretError::Vault("the OS random generator failed".into()))?;
    Ok(k)
}
