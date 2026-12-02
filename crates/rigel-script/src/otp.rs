//! One-time passwords: HOTP (RFC 4226) and TOTP (RFC 6238).

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::{Sha256, Sha512};

/// HMAC hash for one-time passwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// HMAC-SHA1 (the default of every authenticator app).
    Sha1,
    /// HMAC-SHA256.
    Sha256,
    /// HMAC-SHA512.
    Sha512,
}

impl Algorithm {
    /// Parse `SHA1`, `SHA256` or `SHA512` (case-insensitive, `-` allowed).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_uppercase().replace('-', "").as_str() {
            "SHA1" => Ok(Self::Sha1),
            "SHA256" => Ok(Self::Sha256),
            "SHA512" => Ok(Self::Sha512),
            other => Err(format!("unsupported OTP algorithm {other:?}")),
        }
    }
}

fn mac<M: Mac + KeyInit>(key: &[u8], msg: &[u8]) -> Result<Vec<u8>, String> {
    let mut m = <M as KeyInit>::new_from_slice(key).map_err(|e| e.to_string())?;
    m.update(msg);
    Ok(m.finalize().into_bytes().to_vec())
}

/// HOTP value for `counter` (RFC 4226), `digits` in 1..=10.
pub fn hotp(key: &[u8], counter: u64, digits: u32, alg: Algorithm) -> Result<String, String> {
    if !(1..=10).contains(&digits) {
        return Err("digits must be between 1 and 10".into());
    }
    let msg = counter.to_be_bytes();
    let h = match alg {
        Algorithm::Sha1 => mac::<Hmac<Sha1>>(key, &msg)?,
        Algorithm::Sha256 => mac::<Hmac<Sha256>>(key, &msg)?,
        Algorithm::Sha512 => mac::<Hmac<Sha512>>(key, &msg)?,
    };
    let off = usize::from(h[h.len() - 1] & 0x0f);
    let bin = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    let code = u64::from(bin) % 10u64.pow(digits);
    Ok(format!("{code:0width$}", width = digits as usize))
}

/// TOTP value at Unix time `unix_secs` (RFC 6238).
pub fn totp(
    key: &[u8],
    unix_secs: u64,
    period: u64,
    digits: u32,
    alg: Algorithm,
) -> Result<String, String> {
    if period == 0 {
        return Err("period must be positive".into());
    }
    hotp(key, unix_secs / period, digits, alg)
}

/// Decode an RFC 4648 base32 secret (case-insensitive; spaces, dashes and
/// padding ignored).
pub fn base32_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32,
            '2'..='7' => c as u32 - '2' as u32 + 26,
            ' ' | '-' | '=' => continue,
            _ => return Err(format!("invalid base32 character {c:?}")),
        };
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    if out.is_empty() {
        return Err("empty OTP secret".into());
    }
    Ok(out)
}

/// Decode a secret per `encoding` (`base32`, `ascii`, `hex`).
pub fn decode_secret(secret: &str, encoding: &str) -> Result<Vec<u8>, String> {
    match encoding {
        "base32" => base32_decode(secret),
        "ascii" | "utf8" => Ok(secret.as_bytes().to_vec()),
        "hex" => {
            let clean: String = secret.chars().filter(|c| !c.is_whitespace()).collect();
            if !clean.len().is_multiple_of(2) || !clean.is_ascii() {
                return Err("invalid hex secret".into());
            }
            (0..clean.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).map_err(|e| e.to_string()))
                .collect()
        }
        other => Err(format!("unknown secret encoding {other:?}")),
    }
}

/// JSON entry point behind `pm.otp`: `{kind, secret, encoding, digits,
/// algorithm, counter | timestamp_ms, period}` in, the code (string) out.
pub fn compute(arg: &serde_json::Value) -> Result<String, String> {
    let text = |k: &str| arg.get(k).and_then(|v| v.as_str());
    let num = |k: &str| arg.get(k).and_then(serde_json::Value::as_u64);
    let key = decode_secret(
        text("secret").ok_or("secret is required")?,
        text("encoding").unwrap_or("base32"),
    )?;
    let digits = num("digits").unwrap_or(6) as u32;
    let alg = Algorithm::parse(text("algorithm").unwrap_or("SHA1"))?;
    match text("kind") {
        Some("hotp") => {
            let counter = text("counter")
                .ok_or("counter is required")?
                .parse::<u64>()
                .map_err(|e| format!("invalid counter: {e}"))?;
            hotp(&key, counter, digits, alg)
        }
        Some("totp") => {
            let ms = num("timestamp_ms").ok_or("timestamp is required")?;
            totp(&key, ms / 1000, num("period").unwrap_or(30), digits, alg)
        }
        _ => Err("unknown OTP kind".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S1: &[u8] = b"12345678901234567890";
    const S256: &[u8] = b"12345678901234567890123456789012";
    const S512: &[u8] = b"1234567890123456789012345678901234567890123456789012345678901234";

    #[test]
    fn rfc4226_vectors() {
        let want = [
            "755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583",
            "399871", "520489",
        ];
        for (i, w) in want.iter().enumerate() {
            assert_eq!(hotp(S1, i as u64, 6, Algorithm::Sha1).unwrap(), *w);
        }
    }

    #[test]
    fn rfc6238_vectors() {
        let cases: [(u64, &str, &str, &str); 6] = [
            (59, "94287082", "46119246", "90693936"),
            (1_111_111_109, "07081804", "68084774", "25091201"),
            (1_111_111_111, "14050471", "67062674", "99943326"),
            (1_234_567_890, "89005924", "91819424", "93441116"),
            (2_000_000_000, "69279037", "90698825", "38618901"),
            (20_000_000_000, "65353130", "77737706", "47863826"),
        ];
        for (t, a, b, c) in cases {
            assert_eq!(totp(S1, t, 30, 8, Algorithm::Sha1).unwrap(), a);
            assert_eq!(totp(S256, t, 30, 8, Algorithm::Sha256).unwrap(), b);
            assert_eq!(totp(S512, t, 30, 8, Algorithm::Sha512).unwrap(), c);
        }
    }

    #[test]
    fn base32_secret() {
        // RFC 4648: "foobar" -> MZXW6YTBOI======
        assert_eq!(base32_decode("mzxw 6ytb-oi======").unwrap(), b"foobar");
        assert!(base32_decode("!!").is_err());
        assert!(base32_decode("").is_err());
        let b32 = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(base32_decode(b32).unwrap(), S1);
    }

    #[test]
    fn rejects_bad_parameters() {
        assert!(hotp(S1, 0, 0, Algorithm::Sha1).is_err());
        assert!(hotp(S1, 0, 11, Algorithm::Sha1).is_err());
        assert!(totp(S1, 1, 0, 6, Algorithm::Sha1).is_err());
        assert!(Algorithm::parse("md5").is_err());
    }
}
