//! The fake identity provider's RS256 signing key and JWT encoding.
//!
//! One 2048-bit RSA key per project, kept in the per-user app config folder
//! (never in the project or its git repository): a test key that leaks from a
//! repository would let anyone mint tokens a developer's app trusts.

use std::path::Path;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};

/// An RS256 signing key with its JWKS form.
pub struct SigningKey {
    pair: KeyPair,
    kid: String,
    n: String,
    e: String,
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

impl SigningKey {
    /// A fresh 2048-bit key (in memory only).
    pub fn generate() -> anyhow::Result<Self> {
        let pair = KeyPair::generate(KeySize::Rsa2048)
            .map_err(|_| anyhow::anyhow!("cannot generate an RSA key"))?;
        Ok(Self::wrap(pair))
    }

    /// A key from PKCS#8 DER bytes.
    pub fn from_pkcs8(der: &[u8]) -> anyhow::Result<Self> {
        let pair =
            KeyPair::from_pkcs8(der).map_err(|e| anyhow::anyhow!("invalid signing key: {e}"))?;
        Ok(Self::wrap(pair))
    }

    /// PKCS#8 DER bytes of the private key.
    pub fn to_pkcs8(&self) -> anyhow::Result<Vec<u8>> {
        let der = self
            .pair
            .as_der()
            .map_err(|_| anyhow::anyhow!("cannot encode the signing key"))?;
        Ok(der.as_ref().to_vec())
    }

    /// Read the key at `path`, or create it (owner-only permissions on Unix).
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        if let Ok(der) = std::fs::read(path) {
            return Self::from_pkcs8(&der).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()));
        }
        let key = Self::generate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_private(path, &key.to_pkcs8()?)?;
        Ok(key)
    }

    fn wrap(pair: KeyPair) -> Self {
        let public = pair.public_key();
        let n_bytes = public.modulus().big_endian_without_leading_zero().to_vec();
        let e_bytes = public.exponent().big_endian_without_leading_zero().to_vec();
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &n_bytes);
        let kid = B64.encode(&digest.as_ref()[..12]);
        Self {
            pair,
            kid,
            n: B64.encode(&n_bytes),
            e: B64.encode(&e_bytes),
        }
    }

    /// Key id (`kid`), derived from the public key.
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The public key as a JWK Set.
    pub fn jwks(&self) -> Value {
        json!({ "keys": [{
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": self.kid,
            "n": self.n,
            "e": self.e,
        }]})
    }

    /// Encode and sign `claims` as a compact JWS (`RS256`). `typ` goes in the header.
    pub fn sign_jwt(&self, typ: &str, claims: &Value) -> anyhow::Result<String> {
        let header = json!({ "alg": "RS256", "kid": self.kid, "typ": typ });
        let signing_input = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(claims.to_string())
        );
        let mut sig = vec![0u8; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut sig,
            )
            .map_err(|_| anyhow::anyhow!("signing failed"))?;
        Ok(format!("{signing_input}.{}", B64.encode(sig)))
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// Base64url (no padding) of `bytes`.
pub fn b64url(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

/// Decode a JWT's claims without checking the signature (for scripts and tests).
pub fn decode_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = B64.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Verify an RS256 JWT against a JWK Set (as served by `jwks_uri`); returns its claims.
pub fn verify_jwt(jwt: &str, jwks: &Value) -> Result<Value, String> {
    let mut parts = jwt.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("not a compact JWS".into());
    };
    let header: Value = B64
        .decode(h)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("bad header")?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err("alg is not RS256".into());
    }
    let kid = header.get("kid").and_then(Value::as_str);
    let key = jwks
        .get("keys")
        .and_then(Value::as_array)
        .and_then(|ks| {
            ks.iter()
                .find(|k| kid.is_none() || k.get("kid").and_then(Value::as_str) == kid)
        })
        .ok_or("no matching key in the JWKS")?;
    let field = |k: &str| {
        key.get(k)
            .and_then(Value::as_str)
            .and_then(|v| B64.decode(v).ok())
            .ok_or_else(|| format!("JWK has no {k}"))
    };
    let public = aws_lc_rs::signature::RsaPublicKeyComponents {
        n: field("n")?,
        e: field("e")?,
    };
    let sig = B64.decode(s).map_err(|_| "bad signature encoding")?;
    public
        .verify(
            &aws_lc_rs::signature::RSA_PKCS1_2048_8192_SHA256,
            format!("{h}.{p}").as_bytes(),
            &sig,
        )
        .map_err(|_| "signature does not verify".to_owned())?;
    decode_claims(jwt).ok_or_else(|| "bad claims".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys/p.der");
        let k = SigningKey::load_or_create(&path).unwrap();
        let again = SigningKey::load_or_create(&path).unwrap();
        assert_eq!(k.kid(), again.kid(), "the stored key is reused");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "key file is owner-only");
        }
        let jwt = k.sign_jwt("JWT", &json!({"sub": "alice"})).unwrap();
        let claims = verify_jwt(&jwt, &again.jwks()).unwrap();
        assert_eq!(claims["sub"], "alice");
        let other = SigningKey::generate().unwrap();
        let mut jwks = other.jwks();
        jwks["keys"][0]["kid"] = json!(k.kid());
        assert!(verify_jwt(&jwt, &jwks).is_err());
    }
}
