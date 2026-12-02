//! Token generation, hashing, password hashing and secret encryption.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::AppError;

/// `n` random bytes from the OS-seeded CSPRNG, base64url without padding.
pub fn random_token(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// SHA-256 of a high-entropy secret (tokens, session ids); fast hashing is fine
/// because the inputs are 256-bit random values, not passwords.
pub fn sha256(s: &str) -> Vec<u8> {
    Sha256::digest(s.as_bytes()).to_vec()
}

/// Constant-time string equality.
pub fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Hash a password with Argon2id (library defaults, random salt). CPU heavy:
/// call from `spawn_blocking`.
pub fn hash_password(pw: &str) -> Result<String, AppError> {
    Argon2::default()
        .hash_password(pw.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("argon2: {e}")))
}

/// Verify a password against a PHC string. CPU heavy: call from `spawn_blocking`.
pub fn verify_password(pw: &str, phc: &str) -> bool {
    Argon2::default()
        .verify_password(pw.as_bytes(), phc)
        .is_ok()
}

/// A valid hash used to equalise timing when the account does not exist.
pub fn dummy_hash() -> &'static str {
    use std::sync::OnceLock;
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| hash_password("rigel-dummy-password").unwrap_or_default())
}

/// Encrypt with AES-256-GCM; output is `nonce(12) || ciphertext`. `aad` binds the
/// ciphertext to its owner so rows cannot be swapped between orgs.
pub fn encrypt(key: &[u8; 32], aad: &[u8], plaintext: &str) -> Result<Vec<u8>, AppError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| AppError::Internal(e.to_string()))?;
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad,
            },
        )
        .map_err(|_| AppError::Internal("encrypt failed".into()))?;
    let mut out = nonce.to_vec();
    out.extend(ct);
    Ok(out)
}

/// Decrypt the output of [`encrypt`].
pub fn decrypt(key: &[u8; 32], aad: &[u8], blob: &[u8]) -> Result<String, AppError> {
    if blob.len() < 13 {
        return Err(AppError::Internal("ciphertext too short".into()));
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| AppError::Internal(e.to_string()))?;
    let (nonce, ct) = blob.split_at(12);
    let pt = cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| AppError::Internal("decrypt failed (wrong key or tampered row)".into()))?;
    String::from_utf8(pt).map_err(|_| AppError::Internal("secret is not utf-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a phc string"));
    }

    #[test]
    fn tokens_are_unique_and_long() {
        let a = random_token(32);
        assert_ne!(a, random_token(32));
        assert!(a.len() >= 43);
        assert_eq!(sha256(&a).len(), 32);
        assert!(ct_eq("a", "a") && !ct_eq("a", "b") && !ct_eq("a", "ab"));
    }

    #[test]
    fn encryption_binds_key_and_aad() {
        let k = [3u8; 32];
        let c = encrypt(&k, b"org-1", "s3cret").unwrap();
        assert_eq!(decrypt(&k, b"org-1", &c).unwrap(), "s3cret");
        assert!(decrypt(&k, b"org-2", &c).is_err());
        assert!(decrypt(&[4u8; 32], b"org-1", &c).is_err());
        let mut t = c.clone();
        let last = t.len() - 1;
        t[last] ^= 1;
        assert!(decrypt(&k, b"org-1", &t).is_err());
        assert_ne!(
            encrypt(&k, b"org-1", "s3cret").unwrap(),
            c,
            "fresh nonce each time"
        );
    }
}
