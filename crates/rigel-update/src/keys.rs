//! Release signing keys: Ed25519 over the exact manifest bytes (ADR 0018).
//!
//! The public keys are compiled in. Two slots allow rotation: ship a build that trusts
//! the old and the new key, then start signing with the new one.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};

use crate::UpdateError;

/// Base64 Ed25519 public keys trusted for release manifests.
///
/// Empty until the project owner runs `rigel-release-sign keygen`, stores the seed in the
/// `RIGEL_UPDATE_SIGNING_KEY` Actions secret and pastes the public key here. While empty,
/// update checks fail with [`UpdateError::NoKeys`] instead of trusting anything.
pub const RELEASE_KEYS: &[&str] = &[];

/// Most keys trusted at once (current plus next, for rotation).
pub const MAX_KEYS: usize = 2;

/// Debug and test builds only: a base64 public key that replaces the compiled-in keys.
pub const TEST_KEY_ENV: &str = "RIGEL_UPDATE_TEST_PUBKEY";

/// A set of trusted Ed25519 public keys.
#[derive(Clone, Default)]
pub struct TrustedKeys(Vec<VerifyingKey>);

impl std::fmt::Debug for TrustedKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TrustedKeys({})", self.0.len())
    }
}

fn decode_key(text: &str) -> Result<VerifyingKey, UpdateError> {
    let raw = B64
        .decode(text.trim())
        .map_err(|e| UpdateError::Key(format!("public key is not base64: {e}")))?;
    let arr: [u8; 32] = raw
        .as_slice()
        .try_into()
        .map_err(|_| UpdateError::Key("public key must be 32 bytes".into()))?;
    VerifyingKey::from_bytes(&arr).map_err(|e| UpdateError::Key(format!("bad public key: {e}")))
}

fn decode_seed(text: &str) -> Result<SigningKey, UpdateError> {
    let raw = B64
        .decode(text.trim())
        .map_err(|_| UpdateError::Key("signing key is not base64".into()))?;
    let arr: [u8; 32] = raw
        .as_slice()
        .try_into()
        .map_err(|_| UpdateError::Key("signing key must be a 32-byte seed".into()))?;
    Ok(SigningKey::from_bytes(&arr))
}

impl TrustedKeys {
    /// The keys this build trusts: [`RELEASE_KEYS`], or in debug builds `RIGEL_UPDATE_TEST_PUBKEY`.
    pub fn release() -> Self {
        #[cfg(debug_assertions)]
        if let Ok(k) = std::env::var(TEST_KEY_ENV)
            && let Ok(keys) = Self::from_base64(&[k.as_str()])
        {
            return keys;
        }
        // Compiled-in constants: a bad entry is a build bug, caught by a test.
        Self(
            RELEASE_KEYS
                .iter()
                .filter_map(|k| decode_key(k).ok())
                .collect(),
        )
    }

    /// Keys from base64 strings (at most [`MAX_KEYS`]).
    pub fn from_base64(keys: &[&str]) -> Result<Self, UpdateError> {
        if keys.len() > MAX_KEYS {
            return Err(UpdateError::Key(format!("at most {MAX_KEYS} keys")));
        }
        keys.iter()
            .map(|k| decode_key(k))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    /// True when no key is configured (updates cannot be verified).
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Verify a detached base64 signature over `msg` with any trusted key (strict RFC 8032).
    pub fn verify(&self, msg: &[u8], sig_b64: &str) -> Result<(), UpdateError> {
        if self.0.is_empty() {
            return Err(UpdateError::NoKeys);
        }
        let raw = B64
            .decode(sig_b64.trim())
            .map_err(|_| UpdateError::Signature)?;
        let sig = Signature::from_slice(&raw).map_err(|_| UpdateError::Signature)?;
        if self.0.iter().any(|k| k.verify_strict(msg, &sig).is_ok()) {
            Ok(())
        } else {
            Err(UpdateError::Signature)
        }
    }
}

/// Sign `msg` with a base64 32-byte seed; returns the base64 signature.
pub fn sign(seed_b64: &str, msg: &[u8]) -> Result<String, UpdateError> {
    let key = decode_seed(seed_b64)?;
    Ok(B64.encode(key.sign(msg).to_bytes()))
}

/// The base64 public key for a base64 seed.
pub fn public_key(seed_b64: &str) -> Result<String, UpdateError> {
    Ok(B64.encode(decode_seed(seed_b64)?.verifying_key().to_bytes()))
}

/// A fresh key pair from the OS random source: `(seed, public key)`, both base64.
pub fn keygen() -> Result<(String, String), UpdateError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| UpdateError::Key(format!("no randomness: {e}")))?;
    let seed_b64 = B64.encode(seed);
    seed.fill(0);
    let public = public_key(&seed_b64)?;
    Ok((seed_b64, public))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    // RFC 8032 section 7.1, tests 1-3: (secret, public, message, signature).
    const VECTORS: [(&str, &str, &str, &str); 3] = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
        (
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            "af82",
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ),
    ];

    #[test]
    fn rfc8032_vectors_sign_and_verify() {
        for (sk, pk, msg, sig) in VECTORS {
            let seed = B64.encode(hex::decode(sk).unwrap());
            let msg = hex::decode(msg).unwrap();
            assert_eq!(
                public_key(&seed).unwrap(),
                B64.encode(hex::decode(pk).unwrap())
            );
            let ours = sign(&seed, &msg).unwrap();
            assert_eq!(B64.decode(&ours).unwrap(), hex::decode(sig).unwrap());
            let keys = TrustedKeys::from_base64(&[&B64.encode(hex::decode(pk).unwrap())]).unwrap();
            keys.verify(&msg, &ours).unwrap();
        }
    }

    #[test]
    fn wrong_key_and_tampering_fail() {
        let (seed, _) = keygen().unwrap();
        let (_, other_pub) = keygen().unwrap();
        let sig = sign(&seed, b"hello").unwrap();
        let wrong = TrustedKeys::from_base64(&[&other_pub]).unwrap();
        assert!(matches!(
            wrong.verify(b"hello", &sig),
            Err(UpdateError::Signature)
        ));
        let right = TrustedKeys::from_base64(&[&public_key(&seed).unwrap()]).unwrap();
        assert!(matches!(
            right.verify(b"hellp", &sig),
            Err(UpdateError::Signature)
        ));
        assert!(matches!(
            right.verify(b"hello", "garbage!"),
            Err(UpdateError::Signature)
        ));
        // Rotation: either of two keys verifies.
        let both = TrustedKeys::from_base64(&[&other_pub, &public_key(&seed).unwrap()]).unwrap();
        both.verify(b"hello", &sig).unwrap();
        assert!(TrustedKeys::from_base64(&[&other_pub, &other_pub, &other_pub]).is_err());
    }

    #[test]
    fn no_keys_means_no_trust() {
        assert!(matches!(
            TrustedKeys::default().verify(b"x", "AA=="),
            Err(UpdateError::NoKeys)
        ));
    }

    #[test]
    fn compiled_keys_are_valid() {
        for k in RELEASE_KEYS {
            decode_key(k).unwrap();
        }
        assert!(RELEASE_KEYS.len() <= MAX_KEYS);
    }

    #[test]
    fn bad_seed_is_an_error() {
        assert!(sign("not base64", b"x").is_err());
        assert!(sign(&B64.encode([1u8; 16]), b"x").is_err());
    }
}
