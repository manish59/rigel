//! JWT bearer tokens signed per request (HS256/384/512).
//!
//! SPEC: docs/tasks/auth-jwt.md

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use rigel_model::{ApiKeyLocation, JwtAlgorithm, JwtAuth};
use rigel_script::Header;
use sha2::{Sha256, Sha384, Sha512};
use url::form_urlencoded;

use super::AuthError;
use crate::http::PreparedRequest;

/// Sign a token for `cfg` and attach it to `req` (header or query).
pub fn apply(cfg: &JwtAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    match cfg.location {
        ApiKeyLocation::Header => {
            if req
                .headers
                .iter()
                .any(|h| h.key.eq_ignore_ascii_case("authorization"))
            {
                return Ok(());
            }
            let token = encode(cfg)?;
            let prefix = cfg.header_prefix.as_deref().unwrap_or("Bearer");
            let value = if prefix.is_empty() {
                token
            } else {
                format!("{prefix} {token}")
            };
            req.headers.push(Header {
                key: "Authorization".to_owned(),
                value,
            });
        }
        ApiKeyLocation::Query => {
            let token = encode(cfg)?;
            let name = cfg.query_param.as_deref().unwrap_or("token");
            let pair: String = form_urlencoded::Serializer::new(String::new())
                .append_pair(name, &token)
                .finish();
            let (base, fragment) = match req.url.split_once('#') {
                Some((b, f)) => (b, Some(f)),
                None => (req.url.as_str(), None),
            };
            let mut url = String::with_capacity(req.url.len() + pair.len() + 1);
            url.push_str(base);
            if base.contains('?') {
                if !base.ends_with('?') && !base.ends_with('&') {
                    url.push('&');
                }
            } else {
                url.push('?');
            }
            url.push_str(&pair);
            if let Some(f) = fragment {
                url.push('#');
                url.push_str(f);
            }
            req.url = url;
        }
    }
    Ok(())
}

/// Build the compact JWS `header.payload.signature` for `cfg`.
pub fn encode(cfg: &JwtAuth) -> Result<String, AuthError> {
    if cfg.secret.is_empty() {
        return Err(AuthError::Config("jwt secret is empty".into()));
    }
    let alg = match cfg.algorithm {
        JwtAlgorithm::HS256 => "HS256",
        JwtAlgorithm::HS384 => "HS384",
        JwtAlgorithm::HS512 => "HS512",
        other => return Err(AuthError::Unimplemented(asymmetric_name(other))),
    };
    let claims: serde_json::Value = if cfg.payload.trim().is_empty() {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::from_str(&cfg.payload)
            .map_err(|e| AuthError::Config(format!("jwt payload is not valid JSON: {e}")))?
    };
    if !claims.is_object() {
        return Err(AuthError::Config(
            "jwt payload must be a JSON object".into(),
        ));
    }
    let payload = if cfg.payload.trim().is_empty() {
        b"{}".to_vec()
    } else {
        minify(&cfg.payload)
    };

    let header = format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#);
    let mut token = String::with_capacity(header.len() * 2 + payload.len() * 2 + 100);
    URL_SAFE_NO_PAD.encode_string(header, &mut token);
    token.push('.');
    URL_SAFE_NO_PAD.encode_string(&payload, &mut token);

    let key = cfg.secret.as_bytes();
    let sig = match cfg.algorithm {
        JwtAlgorithm::HS256 => hmac_sign::<Sha256>(key, token.as_bytes()),
        JwtAlgorithm::HS384 => hmac_sign::<Sha384>(key, token.as_bytes()),
        JwtAlgorithm::HS512 => hmac_sign::<Sha512>(key, token.as_bytes()),
        other => Err(AuthError::Unimplemented(asymmetric_name(other))),
    }?;
    token.push('.');
    URL_SAFE_NO_PAD.encode_string(sig, &mut token);
    Ok(token)
}

/// Remove JSON whitespace outside string literals, leaving everything else byte-exact.
fn asymmetric_name(_alg: JwtAlgorithm) -> &'static str {
    "JWT RS*/PS*/ES*"
}

fn minify(src: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let (mut in_str, mut esc) = (false, false);
    for &b in src.as_bytes() {
        if in_str {
            out.push(b);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
            out.push(b);
        } else if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            out.push(b);
        }
    }
    out
}

fn hmac_sign<D>(key: &[u8], data: &[u8]) -> Result<Vec<u8>, AuthError>
where
    D: hmac::EagerHash,
    Hmac<D>: KeyInit + Mac,
{
    let mut mac = <Hmac<D> as KeyInit>::new_from_slice(key)
        .map_err(|e| AuthError::Config(format!("jwt secret: {e}")))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::PreparedBody;

    const VECTOR: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    const PAYLOAD: &str = r#"{"sub":"1234567890","name":"John Doe","iat":1516239022}"#;

    fn cfg(alg: JwtAlgorithm) -> JwtAuth {
        JwtAuth {
            algorithm: alg,
            secret: "your-256-bit-secret".into(),
            payload: PAYLOAD.into(),
            ..Default::default()
        }
    }

    fn req(url: &str) -> PreparedRequest {
        PreparedRequest {
            method: "GET".into(),
            url: url.into(),
            headers: vec![],
            body: PreparedBody::None,
        }
    }

    fn payload_of(token: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).unwrap())
            .unwrap()
    }

    #[test]
    fn jwt_io_vector() {
        assert_eq!(encode(&cfg(JwtAlgorithm::HS256)).unwrap(), VECTOR);
    }

    #[test]
    fn pretty_payload_same_token() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.payload =
            "{\n  \"sub\": \"1234567890\",\n  \"name\": \"John Doe\",\n  \"iat\": 1516239022\n}\n"
                .into();
        assert_eq!(encode(&c).unwrap(), VECTOR);
    }

    fn verify<D>(alg: JwtAlgorithm, name: &str)
    where
        D: hmac::EagerHash,
        Hmac<D>: KeyInit + Mac,
    {
        let c = cfg(alg);
        let t = encode(&c).unwrap();
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let hdr = URL_SAFE_NO_PAD.decode(parts[0]).unwrap();
        assert_eq!(
            String::from_utf8(hdr).unwrap(),
            format!(r#"{{"alg":"{name}","typ":"JWT"}}"#)
        );
        let signed = format!("{}.{}", parts[0], parts[1]);
        let expect = hmac_sign::<D>(c.secret.as_bytes(), signed.as_bytes()).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap(), expect);
    }

    #[test]
    fn hs384_and_hs512() {
        verify::<Sha384>(JwtAlgorithm::HS384, "HS384");
        verify::<Sha512>(JwtAlgorithm::HS512, "HS512");
        verify::<Sha256>(JwtAlgorithm::HS256, "HS256");
    }

    #[test]
    fn payload_text_preserved_exactly() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.payload = "{ \"id\": 123456789012345678901234,\n \"s\": \"a  b \\\" c\" }".into();
        assert_eq!(
            payload_of(&encode(&c).unwrap()),
            br#"{"id":123456789012345678901234,"s":"a  b \" c"}"#
        );
    }

    #[test]
    fn key_order_preserved() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.payload = r#"{"z":1,"a":2}"#.into();
        assert_eq!(payload_of(&encode(&c).unwrap()), br#"{"z":1,"a":2}"#);
    }

    #[test]
    fn empty_payload_is_empty_object() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.payload = "  \n".into();
        assert_eq!(payload_of(&encode(&c).unwrap()), b"{}");
    }

    #[test]
    fn bad_payloads_are_config_errors() {
        for p in ["[1]", "\"x\"", "{not json", "42"] {
            let mut c = cfg(JwtAlgorithm::HS256);
            c.payload = p.into();
            assert!(matches!(encode(&c), Err(AuthError::Config(_))), "{p}");
        }
    }

    #[test]
    fn empty_secret_is_config_error() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.secret.clear();
        assert!(matches!(encode(&c), Err(AuthError::Config(_))));
    }

    #[test]
    fn header_default_prefix() {
        let mut r = req("http://x/");
        apply(&cfg(JwtAlgorithm::HS256), &mut r).unwrap();
        assert_eq!(r.headers.len(), 1);
        assert_eq!(r.headers[0].key, "Authorization");
        assert_eq!(r.headers[0].value, format!("Bearer {VECTOR}"));
    }

    #[test]
    fn header_custom_and_empty_prefix() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.header_prefix = Some("JWT".into());
        let mut r = req("http://x/");
        apply(&c, &mut r).unwrap();
        assert_eq!(r.headers[0].value, format!("JWT {VECTOR}"));

        c.header_prefix = Some(String::new());
        let mut r = req("http://x/");
        apply(&c, &mut r).unwrap();
        assert_eq!(r.headers[0].value, VECTOR);
    }

    #[test]
    fn existing_authorization_untouched() {
        let mut r = req("http://x/");
        r.headers.push(Header {
            key: "authorization".into(),
            value: "Basic abc".into(),
        });
        apply(&cfg(JwtAlgorithm::HS256), &mut r).unwrap();
        assert_eq!(r.headers.len(), 1);
        assert_eq!(r.headers[0].value, "Basic abc");
        assert_eq!(r.url, "http://x/");
    }

    #[test]
    fn query_placement() {
        let mut c = cfg(JwtAlgorithm::HS256);
        c.location = ApiKeyLocation::Query;

        let mut r = req("http://x/p");
        apply(&c, &mut r).unwrap();
        assert_eq!(r.url, format!("http://x/p?token={VECTOR}"));
        assert!(r.headers.is_empty());

        let mut r = req("http://x/p?a=1");
        apply(&c, &mut r).unwrap();
        assert_eq!(r.url, format!("http://x/p?a=1&token={VECTOR}"));

        c.query_param = Some("access token".into());
        let mut r = req("http://x/p?a=1#frag");
        apply(&c, &mut r).unwrap();
        assert_eq!(r.url, format!("http://x/p?a=1&access+token={VECTOR}#frag"));
    }
}
