//! JWT helpers for the auth-security generator: decode and forge expired tokens.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rigel_model::{JwtAlgorithm, JwtAuth};
use serde_json::{Value, json};

use crate::auth::jwt::encode;

/// A decoded (not verified) JWT.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// JOSE header.
    pub header: Value,
    /// Claims.
    pub payload: Value,
    /// Raw base64url signature segment.
    pub signature: String,
}

/// Decode the header and claims of a compact JWT without verifying it.
pub fn decode(token: &str) -> Result<Decoded, String> {
    let token = token.trim();
    let token = token.strip_prefix("Bearer ").unwrap_or(token);
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("not a JWT (expected three dot-separated segments)".into());
    };
    let seg = |s: &str| -> Result<Value, String> {
        let bytes = URL_SAFE_NO_PAD
            .decode(s.trim_end_matches('='))
            .map_err(|e| format!("invalid base64url segment: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("segment is not JSON: {e}"))
    };
    Ok(Decoded {
        header: seg(h)?,
        payload: seg(p)?,
        signature: s.to_owned(),
    })
}

/// Seconds an "expired" token is in the past.
pub const EXPIRED_AGO: i64 = 3600;

pub(crate) fn expire(claims: &mut Value, now: i64) {
    if let Value::Object(o) = claims {
        o.insert("exp".into(), json!(now - EXPIRED_AGO));
        o.insert("iat".into(), json!(now - 2 * EXPIRED_AGO));
        o.remove("nbf");
    }
}

/// An obviously expired token with no signature (`alg: none`), keeping the claims of `original`.
pub fn expired_unsigned(original: Option<&Decoded>, now: i64) -> String {
    let mut claims = original
        .map(|d| d.payload.clone())
        .unwrap_or_else(|| json!({ "sub": "rigel-auth-test" }));
    expire(&mut claims, now);
    let enc = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    format!(
        "{}.{}.",
        enc(&json!({ "alg": "none", "typ": "JWT" })),
        enc(&claims)
    )
}

fn hs_algorithm(name: &str) -> Option<JwtAlgorithm> {
    match name {
        "HS256" => Some(JwtAlgorithm::HS256),
        "HS384" => Some(JwtAlgorithm::HS384),
        "HS512" => Some(JwtAlgorithm::HS512),
        _ => None,
    }
}

/// Expire `original`, re-signing with `key` when it is an HMAC token and a key
/// is given; otherwise return an unsigned expired token. The bool is true
/// when the result is signed.
pub fn expired_resigned(original: &Decoded, key: Option<&str>, now: i64) -> (String, bool) {
    let alg = original
        .header
        .get("alg")
        .and_then(Value::as_str)
        .and_then(hs_algorithm);
    if let (Some(alg), Some(key)) = (alg, key.filter(|k| !k.is_empty())) {
        let mut claims = original.payload.clone();
        expire(&mut claims, now);
        let mut header = original.header.clone();
        if let Value::Object(h) = &mut header {
            h.remove("alg");
            h.remove("typ");
        }
        let cfg = JwtAuth {
            algorithm: alg,
            secret: key.to_owned(),
            header: if header.as_object().is_some_and(|o| o.is_empty()) {
                String::new()
            } else {
                header.to_string()
            },
            payload: claims.to_string(),
            ..Default::default()
        };
        if let Ok(t) = encode(&cfg) {
            return (t, true);
        }
    }
    (expired_unsigned(Some(original), now), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_jwt_io_example() {
        let t = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let d = decode(t).unwrap();
        assert_eq!(d.header["alg"], "HS256");
        assert_eq!(d.payload["name"], "John Doe");
        assert!(decode("a.b").is_err());
        assert!(decode("a.b.c").is_err());
    }

    #[test]
    fn resign_is_verifiable_and_expired() {
        let orig =
            decode("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.x").unwrap();
        let (tok, signed) = expired_resigned(&orig, Some("secret"), 1_700_000_000);
        assert!(signed);
        let d = decode(&tok).unwrap();
        assert_eq!(d.payload["exp"], 1_700_000_000 - EXPIRED_AGO);
        assert_eq!(d.payload["sub"], "1234567890");
        assert!(!d.signature.is_empty());
        let (tok2, signed2) = expired_resigned(&orig, None, 1_700_000_000);
        assert!(!signed2);
        assert!(tok2.ends_with('.'));
        assert_eq!(decode(&tok2).unwrap().header["alg"], "none");
    }
}
