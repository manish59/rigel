//! Atlassian ASAP tokens: a short-lived asymmetric JWT sent as a Bearer token.
//!
//! SPEC: docs/tasks/auth-batch3.md (B)

use std::time::{SystemTime, UNIX_EPOCH};

use rigel_model::AsapAuth;
use rigel_script::Header;
use serde_json::{Map, Value};

use super::{AuthError, jwt, pem};
use crate::http::PreparedRequest;

/// Default token lifetime in seconds.
const DEFAULT_EXPIRY_SECS: u64 = 3600;

/// Sign a short-lived JWT and send it as a Bearer token.
pub fn apply(cfg: &AsapAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    if req
        .headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization"))
    {
        return Ok(());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let jti = uuid::Uuid::new_v4().to_string();
    let token = token_at(cfg, now, &jti)?;
    req.headers.push(Header {
        key: "Authorization".to_owned(),
        value: format!("Bearer {token}"),
    });
    Ok(())
}

/// Build the signed ASAP token for the given clock and `jti`.
fn token_at(cfg: &AsapAuth, now: u64, jti: &str) -> Result<String, AuthError> {
    if !pem::is_asymmetric(cfg.algorithm) {
        return Err(AuthError::Config(
            "ASAP requires an RS*, PS* or ES* algorithm".into(),
        ));
    }
    for (name, v) in [
        ("issuer", &cfg.issuer),
        ("audience", &cfg.audience),
        ("key id", &cfg.key_id),
        ("private key", &cfg.private_key),
    ] {
        if v.trim().is_empty() {
            return Err(AuthError::Config(format!("ASAP {name} is empty")));
        }
    }
    let expiry = cfg.expiry_secs.unwrap_or(DEFAULT_EXPIRY_SECS);
    let subject = cfg.subject.as_deref().filter(|s| !s.is_empty());

    let mut claims = Map::new();
    claims.insert("iss".into(), cfg.issuer.as_str().into());
    claims.insert("sub".into(), subject.unwrap_or(&cfg.issuer).into());
    claims.insert("aud".into(), cfg.audience.as_str().into());
    claims.insert("jti".into(), jti.into());
    claims.insert("iat".into(), now.into());
    claims.insert("exp".into(), now.saturating_add(expiry).into());
    claims.insert("nbf".into(), now.into());
    if !cfg.claims.trim().is_empty() {
        let v: Value = serde_json::from_str(&cfg.claims)
            .map_err(|e| AuthError::Config(format!("ASAP claims are not valid JSON: {e}")))?;
        let Value::Object(extra) = v else {
            return Err(AuthError::Config(
                "ASAP claims must be a JSON object".into(),
            ));
        };
        claims.extend(extra);
    }
    let payload =
        serde_json::to_vec(&claims).map_err(|e| AuthError::Config(format!("ASAP claims: {e}")))?;
    let header = jwt::build_header(cfg.algorithm, "", Some(&cfg.key_id))?;
    jwt::sign_compact(cfg.algorithm, &header, &payload, &cfg.private_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::pem::testkeys::RSA_PKCS8;
    use crate::http::PreparedBody;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use rigel_model::JwtAlgorithm;

    fn cfg() -> AsapAuth {
        AsapAuth {
            algorithm: JwtAlgorithm::RS256,
            issuer: "issuer/svc".into(),
            audience: "aud-svc".into(),
            key_id: "issuer/svc/key1".into(),
            private_key: RSA_PKCS8.into(),
            subject: None,
            claims: String::new(),
            expiry_secs: None,
        }
    }

    fn parts(token: &str) -> (Value, Value) {
        let mut it = token.split('.');
        let mut dec = || -> Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(it.next().unwrap()).unwrap()).unwrap()
        };
        (dec(), dec())
    }

    #[test]
    fn claims_and_header() {
        let t = token_at(&cfg(), 1_700_000_000, "jti-1").unwrap();
        let (h, c) = parts(&t);
        assert_eq!(
            h,
            serde_json::json!({"alg":"RS256","typ":"JWT","kid":"issuer/svc/key1"})
        );
        assert_eq!(
            c,
            serde_json::json!({
                "iss":"issuer/svc","sub":"issuer/svc","aud":"aud-svc","jti":"jti-1",
                "iat":1_700_000_000u64,"exp":1_700_003_600u64,"nbf":1_700_000_000u64
            })
        );
    }

    #[test]
    fn subject_expiry_and_extra_claims() {
        let mut c = cfg();
        c.algorithm = JwtAlgorithm::PS256;
        c.subject = Some("someone".into());
        c.expiry_secs = Some(60);
        c.claims = r#"{"scope":"read","exp":5}"#.into();
        let (h, claims) = parts(&token_at(&c, 100, "j").unwrap());
        assert_eq!(h["alg"], "PS256");
        assert_eq!(claims["sub"], "someone");
        assert_eq!(claims["iss"], "issuer/svc");
        assert_eq!(claims["scope"], "read");
        assert_eq!(claims["exp"], 5, "explicit claims win");
        assert_eq!(claims["nbf"], 100);
    }

    #[test]
    fn config_errors() {
        let mut c = cfg();
        c.algorithm = JwtAlgorithm::HS256;
        assert!(matches!(token_at(&c, 0, "j"), Err(AuthError::Config(_))));
        let mut c = cfg();
        c.private_key = "not a pem".into();
        assert!(matches!(token_at(&c, 0, "j"), Err(AuthError::Config(_))));
        let mut c = cfg();
        c.issuer.clear();
        assert!(matches!(token_at(&c, 0, "j"), Err(AuthError::Config(_))));
        let mut c = cfg();
        c.claims = "[1]".into();
        assert!(matches!(token_at(&c, 0, "j"), Err(AuthError::Config(_))));
    }

    #[test]
    fn apply_sets_bearer_with_fresh_jti() {
        let mk = || PreparedRequest {
            method: "GET".into(),
            url: "http://x/".into(),
            headers: vec![],
            body: PreparedBody::None,
        };
        let (mut a, mut b) = (mk(), mk());
        apply(&cfg(), &mut a).unwrap();
        apply(&cfg(), &mut b).unwrap();
        assert_eq!(a.headers[0].key, "Authorization");
        let (_, ca) = parts(a.headers[0].value.strip_prefix("Bearer ").unwrap());
        let (_, cb) = parts(b.headers[0].value.strip_prefix("Bearer ").unwrap());
        assert_ne!(ca["jti"], cb["jti"]);
        assert_eq!(
            ca["exp"].as_u64().unwrap() - ca["iat"].as_u64().unwrap(),
            3600
        );
    }
}
