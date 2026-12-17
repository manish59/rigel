//! Verifying signed client assertions (RFC 7523) for the fake identity provider:
//! `private_key_jwt` client authentication and the JWT bearer grant (ADR 0044).
//!
//! A client registers its public key or certificate (PEM) in `services/oidc.toml`
//! (`public_key`); never a private key. Assertions are checked like Entra ID, Okta and
//! Google do: signature (RS256, PS256, ES256), `aud`, `exp`/`nbf`, lifetime, a single-use
//! `jti`, and, when a certificate is registered, the `x5t#S256` / `x5t` header.

use aws_lc_rs::signature::{self, UnparsedPublicKey, VerificationAlgorithm};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64};
use serde_json::Value;

/// Longest assertion lifetime accepted (`exp - now`), in seconds.
pub const MAX_LIFETIME_SECS: u64 = 3600;
/// Clock skew allowed on `nbf` / `iat`, in seconds.
const SKEW_SECS: u64 = 60;

/// A client's registered verification key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientKey {
    /// DER `SubjectPublicKeyInfo`.
    spki: Vec<u8>,
    /// DER certificate, when one was registered.
    cert: Option<Vec<u8>>,
}

/// The base64 body of the first PEM block labelled `label`.
fn pem_block(pem: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin)? + begin.len();
    let stop = start + pem[start..].find(&end)?;
    let b64: String = pem[start..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    STANDARD.decode(b64).ok()
}

/// One DER element at the start of `d`: (tag, content, rest).
fn der_element(d: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = d.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

/// The whole DER element (tag and length included) at the start of `d`.
fn der_whole(d: &[u8]) -> Option<&[u8]> {
    let (_, _, rest) = der_element(d)?;
    Some(&d[..d.len() - rest.len()])
}

/// The `subjectPublicKeyInfo` of an X.509 certificate (RFC 5280 §4.1).
fn spki_of_cert(cert: &[u8]) -> Option<Vec<u8>> {
    const SEQUENCE: u8 = 0x30;
    let (tag, cert_body, _) = der_element(cert)?;
    if tag != SEQUENCE {
        return None;
    }
    let (tag, mut tbs, _) = der_element(cert_body)?;
    if tag != SEQUENCE {
        return None;
    }
    // [0] version (optional), serial, signature, issuer, validity, subject, spki.
    if tbs.first() == Some(&0xa0) {
        tbs = der_element(tbs)?.2;
    }
    for _ in 0..5 {
        tbs = der_element(tbs)?.2;
    }
    let spki = der_whole(tbs)?;
    (spki.first() == Some(&SEQUENCE)).then(|| spki.to_vec())
}

impl ClientKey {
    /// Parse a registered PEM: `BEGIN CERTIFICATE` or `BEGIN PUBLIC KEY`. A private key is
    /// refused: `services/oidc.toml` is meant for git.
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        if pem.contains("PRIVATE KEY-----") {
            return Err(
                "public_key holds a private key: register the certificate or the \
                        public key (BEGIN CERTIFICATE / BEGIN PUBLIC KEY) only"
                    .into(),
            );
        }
        if let Some(cert) = pem_block(pem, "CERTIFICATE") {
            let spki = spki_of_cert(&cert).ok_or("public_key: unreadable certificate")?;
            return Ok(Self {
                spki,
                cert: Some(cert),
            });
        }
        let spki = pem_block(pem, "PUBLIC KEY")
            .ok_or("public_key must be a PEM certificate or public key")?;
        Ok(Self { spki, cert: None })
    }
}

/// Header and claims of a JWT, unverified (to find the client before verifying).
pub fn peek(jwt: &str) -> Option<(Value, Value)> {
    let mut it = jwt.split('.');
    let mut part =
        || -> Option<Value> { serde_json::from_slice(&B64.decode(it.next()?).ok()?).ok() };
    Some((part()?, part()?))
}

fn alg_of(name: &str) -> Option<&'static dyn VerificationAlgorithm> {
    Some(match name {
        "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        "PS256" => &signature::RSA_PSS_2048_8192_SHA256,
        "ES256" => &signature::ECDSA_P256_SHA256_FIXED,
        _ => return None,
    })
}

fn has_aud(claims: &Value, accepted: &[String]) -> bool {
    match claims.get("aud") {
        Some(Value::String(a)) => accepted.iter().any(|x| x == a),
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .any(|a| accepted.iter().any(|x| x == a)),
        _ => false,
    }
}

/// Verify `jwt` against `key`: signature, header thumbprints, `aud` (one of `accepted`),
/// `exp` / `nbf` / `iat` and lifetime at `now`. Returns the claims. `jti` replay is the
/// caller's (it keeps the seen ids).
pub fn verify(jwt: &str, key: &ClientKey, accepted: &[String], now: u64) -> Result<Value, String> {
    let (h, p, s) = {
        let mut it = jwt.split('.');
        match (it.next(), it.next(), it.next(), it.next()) {
            (Some(h), Some(p), Some(s), None) => (h, p, s),
            _ => return Err("the assertion is not a compact JWS".into()),
        }
    };
    let (header, claims) = peek(jwt).ok_or("the assertion has an unreadable header or claims")?;
    let alg_name = header.get("alg").and_then(Value::as_str).unwrap_or("none");
    let alg = alg_of(alg_name)
        .ok_or_else(|| format!("assertion alg {alg_name:?} is not RS256, PS256 or ES256"))?;
    let sig = B64.decode(s).map_err(|_| "bad signature encoding")?;
    UnparsedPublicKey::new(alg, &key.spki)
        .verify(format!("{h}.{p}").as_bytes(), &sig)
        .map_err(|_| "the assertion signature does not verify with the registered key")?;
    if let Some(cert) = &key.cert {
        let want256 = B64.encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert));
        let want1 = B64.encode(aws_lc_rs::digest::digest(
            &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
            cert,
        ));
        for (k, want) in [("x5t#S256", &want256), ("x5t", &want1)] {
            if let Some(got) = header.get(k).and_then(Value::as_str)
                && got != want
            {
                return Err(format!("{k} does not match the registered certificate"));
            }
        }
    }
    if !has_aud(&claims, accepted) {
        return Err(format!(
            "assertion aud must be the token endpoint ({})",
            accepted.first().map(String::as_str).unwrap_or_default()
        ));
    }
    let num = |k: &str| claims.get(k).and_then(Value::as_u64);
    let exp = num("exp").ok_or("the assertion has no exp")?;
    if exp <= now {
        return Err("the assertion expired".into());
    }
    if exp > now + MAX_LIFETIME_SECS {
        return Err("the assertion lives too long (exp more than an hour ahead)".into());
    }
    if num("nbf").is_some_and(|n| n > now + SKEW_SECS) {
        return Err("the assertion is not valid yet (nbf)".into());
    }
    if num("iat").is_some_and(|n| n > now + SKEW_SECS) {
        return Err("the assertion was issued in the future (iat)".into());
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;

    fn spki_pem(spki: &[u8]) -> String {
        format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            STANDARD.encode(spki)
        )
    }

    /// A P-256 key generated for the test and its SPKI (an EC point wrapped in the fixed
    /// P-256 SPKI prefix).
    fn ec_key() -> (EcdsaKeyPair, Vec<u8>) {
        let doc =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, doc.as_ref()).unwrap();
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(kp.public_key().as_ref());
        (kp, spki)
    }

    fn sign(kp: &EcdsaKeyPair, header: &Value, claims: &Value) -> String {
        let input = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(claims.to_string())
        );
        let sig = kp.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", B64.encode(sig.as_ref()))
    }

    #[test]
    fn verifies_es256_and_checks_claims() {
        let (kp, spki) = ec_key();
        let key = ClientKey::from_pem(&spki_pem(&spki)).unwrap();
        let aud = vec!["http://idp/token".to_owned()];
        let now = 1_000_000;
        let ok = json!({"iss": "c", "sub": "c", "aud": "http://idp/token", "exp": now + 300, "iat": now, "jti": "1"});
        let h = json!({"alg": "ES256", "typ": "JWT"});
        assert_eq!(
            verify(&sign(&kp, &h, &ok), &key, &aud, now).unwrap()["iss"],
            "c"
        );
        for (field, v, why) in [
            ("aud", json!("http://other/token"), "aud"),
            ("exp", json!(now - 1), "expired"),
            ("exp", json!(now + 7200), "too long"),
            ("nbf", json!(now + 600), "nbf"),
        ] {
            let mut c = ok.clone();
            c[field] = v;
            let e = verify(&sign(&kp, &h, &c), &key, &aud, now).unwrap_err();
            assert!(e.contains(why), "{field}: {e}");
        }
        // Another key's signature, and a tampered token.
        let (other, _) = ec_key();
        assert!(verify(&sign(&other, &h, &ok), &key, &aud, now).is_err());
        let mut t = sign(&kp, &h, &ok);
        t.push('A');
        assert!(verify(&t, &key, &aud, now).is_err());
        // alg none / HS256 are refused.
        let none = format!(
            "{}.{}.",
            B64.encode(r#"{"alg":"none"}"#),
            B64.encode(ok.to_string())
        );
        assert!(verify(&none, &key, &aud, now).unwrap_err().contains("alg"));
    }

    #[test]
    fn registered_private_key_is_refused() {
        let e = ClientKey::from_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----")
            .unwrap_err();
        assert!(e.contains("private key"));
        assert!(ClientKey::from_pem("hello").is_err());
    }
}
