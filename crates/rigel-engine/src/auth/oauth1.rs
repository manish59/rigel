//! OAuth 1.0a signing (RFC 5849).

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use rigel_model::{JwtAlgorithm, OAuth1Auth, OAuth1Placement, OAuth1SignatureMethod};
use rigel_script::Header;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use url::Url;

use super::{AuthError, pem};
use crate::http::{PreparedBody, PreparedRequest};

/// Percent-encode per RFC 3986 (only unreserved characters are left alone).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn hmac_b64<M: Mac + KeyInit>(key: &[u8], data: &[u8]) -> Result<String, AuthError> {
    let mut m = <M as KeyInit>::new_from_slice(key)
        .map_err(|_| AuthError::Config("OAuth 1.0: invalid HMAC key".into()))?;
    m.update(data);
    Ok(STANDARD.encode(m.finalize().into_bytes()))
}

/// Build the RFC 5849 §3.4.1 signature base string. `params` are raw
/// (decoded) name/value pairs: query + form body + `oauth_*` (no realm/signature).
pub fn base_string(method: &str, url: &Url, params: &[(String, String)]) -> String {
    let mut base = format!("{}://{}", url.scheme(), url.host_str().unwrap_or(""));
    // `Url::port` is already `None` for the scheme's default port.
    if let Some(p) = url.port() {
        let _ = write!(base, ":{p}");
    }
    base.push_str(url.path());
    let mut enc: Vec<(String, String)> =
        params.iter().map(|(k, v)| (encode(k), encode(v))).collect();
    enc.sort();
    let normalized = enc
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    format!(
        "{}&{}&{}",
        method.to_ascii_uppercase(),
        encode(&base),
        encode(&normalized)
    )
}

/// Compute the `oauth_signature` value for a base string.
pub fn signature(cfg: &OAuth1Auth, base: &str) -> Result<String, AuthError> {
    let key = format!(
        "{}&{}",
        encode(&cfg.consumer_secret),
        encode(&cfg.token_secret)
    );
    match cfg.signature_method {
        OAuth1SignatureMethod::Plaintext => Ok(key),
        OAuth1SignatureMethod::HmacSha1 => hmac_b64::<Hmac<Sha1>>(key.as_bytes(), base.as_bytes()),
        OAuth1SignatureMethod::HmacSha256 => {
            hmac_b64::<Hmac<Sha256>>(key.as_bytes(), base.as_bytes())
        }
        OAuth1SignatureMethod::HmacSha512 => {
            hmac_b64::<Hmac<Sha512>>(key.as_bytes(), base.as_bytes())
        }
        OAuth1SignatureMethod::RsaSha1 => rsa_sha1(&cfg.consumer_secret, base.as_bytes()),
        OAuth1SignatureMethod::RsaSha256 => {
            rsa_via_pem(JwtAlgorithm::RS256, &cfg.consumer_secret, base.as_bytes())
        }
        OAuth1SignatureMethod::RsaSha512 => {
            rsa_via_pem(JwtAlgorithm::RS512, &cfg.consumer_secret, base.as_bytes())
        }
    }
}

/// RSASSA-PKCS1-v1_5 with SHA-256/512 through the shared PEM signer (RFC 5849 §3.4.3).
fn rsa_via_pem(alg: JwtAlgorithm, pem: &str, data: &[u8]) -> Result<String, AuthError> {
    Ok(STANDARD.encode(pem::sign(alg, pem, data)?))
}

/// RSASSA-PKCS1-v1_5 with SHA-1 (not offered by `pem`, which serves JOSE).
fn rsa_sha1(pem_text: &str, data: &[u8]) -> Result<String, AuthError> {
    use rsa::pkcs1::DecodeRsaPrivateKey;
    use rsa::pkcs8::DecodePrivateKey;
    use rsa::signature::{SignatureEncoding, Signer};

    let mut text = pem_text.trim().to_owned();
    // Variables often carry the key on one line with literal `\n` escapes.
    if !text.contains('\n') && text.contains("\\n") {
        text = text.replace("\\n", "\n");
    }
    let key = if text.contains("-----BEGIN RSA PRIVATE KEY-----") {
        rsa::PrivateKey::from_pkcs1_pem(&text).map_err(|e| e.to_string())
    } else if text.contains("-----BEGIN PRIVATE KEY-----") {
        rsa::PrivateKey::from_pkcs8_pem(&text).map_err(|e| e.to_string())
    } else {
        Err("consumer_secret must be a PEM RSA private key".to_owned())
    }
    .map_err(|e| AuthError::Config(format!("OAuth 1.0 RSA: {e}")))?;
    let sig = rsa::pkcs1v15::SigningKey::<Sha1>::new(key)
        .try_sign(data)
        .map_err(|e| AuthError::Config(format!("signing failed: {e}")))?;
    Ok(STANDARD.encode(sig.to_bytes()))
}

fn method_name(m: OAuth1SignatureMethod) -> &'static str {
    match m {
        OAuth1SignatureMethod::HmacSha1 => "HMAC-SHA1",
        OAuth1SignatureMethod::HmacSha256 => "HMAC-SHA256",
        OAuth1SignatureMethod::HmacSha512 => "HMAC-SHA512",
        OAuth1SignatureMethod::RsaSha1 => "RSA-SHA1",
        OAuth1SignatureMethod::RsaSha256 => "RSA-SHA256",
        OAuth1SignatureMethod::RsaSha512 => "RSA-SHA512",
        OAuth1SignatureMethod::Plaintext => "PLAINTEXT",
    }
}

fn is_form(req: &PreparedRequest) -> bool {
    req.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .is_some_and(|h| {
            h.value
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
        })
}

/// Sign the final request and add the OAuth parameters.
pub fn apply(cfg: &OAuth1Auth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    if cfg.consumer_key.is_empty() {
        return Err(AuthError::Config("OAuth 1.0: consumer_key is empty".into()));
    }
    let mut url = Url::parse(&req.url)
        .map_err(|e| AuthError::Config(format!("OAuth 1.0: invalid URL: {e}")))?;
    let form = is_form(req);
    if cfg.placement == OAuth1Placement::Body {
        let ok = match &req.body {
            PreparedBody::None => true,
            PreparedBody::Bytes(b) => form || b.is_empty(),
            PreparedBody::Multipart(_) | PreparedBody::File { .. } => false,
        };
        if !ok {
            return Err(AuthError::Config(
                "OAuth 1.0: parameters can only be placed in a form-urlencoded body".into(),
            ));
        }
    }

    let timestamp = match &cfg.timestamp {
        Some(t) if !t.is_empty() => t.clone(),
        _ => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| AuthError::Config("OAuth 1.0: time is before 1970".into()))?
            .as_secs()
            .to_string(),
    };
    let nonce = match &cfg.nonce {
        Some(n) if !n.is_empty() => n.clone(),
        _ => uuid::Uuid::new_v4().simple().to_string(),
    };

    let mut oauth: Vec<(String, String)> = vec![
        ("oauth_consumer_key".into(), cfg.consumer_key.clone()),
        (
            "oauth_signature_method".into(),
            method_name(cfg.signature_method).into(),
        ),
        ("oauth_timestamp".into(), timestamp),
        ("oauth_nonce".into(), nonce),
        ("oauth_version".into(), "1.0".into()),
    ];
    if !cfg.token.is_empty() {
        oauth.push(("oauth_token".into(), cfg.token.clone()));
    }
    for (k, v) in [
        ("oauth_callback", &cfg.callback),
        ("oauth_verifier", &cfg.verifier),
    ] {
        if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
            oauth.push((k.into(), v.to_owned()));
        }
    }
    if cfg.include_body_hash && !form {
        let body: &[u8] = match &req.body {
            PreparedBody::Bytes(b) => b,
            _ => b"",
        };
        let digest = match cfg.signature_method {
            OAuth1SignatureMethod::HmacSha256 => STANDARD.encode(Sha256::digest(body)),
            OAuth1SignatureMethod::HmacSha512 => STANDARD.encode(Sha512::digest(body)),
            _ => STANDARD.encode(Sha1::digest(body)),
        };
        oauth.push(("oauth_body_hash".into(), digest));
    }

    // Parameters to sign: query + form body + oauth.
    let mut params: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if form && let PreparedBody::Bytes(b) = &req.body {
        params
            .extend(url::form_urlencoded::parse(b).map(|(k, v)| (k.into_owned(), v.into_owned())));
    }
    params.extend(oauth.iter().cloned());

    let base = base_string(&req.method, &url, &params);
    oauth.push(("oauth_signature".into(), signature(cfg, &base)?));

    match cfg.placement {
        OAuth1Placement::Header => {
            let mut value = String::from("OAuth ");
            if let Some(r) = cfg.realm.as_deref().filter(|r| !r.is_empty()) {
                let _ = write!(value, "realm=\"{}\", ", r.replace('"', "\\\""));
            }
            let list = oauth
                .iter()
                .map(|(k, v)| format!("{}=\"{}\"", encode(k), encode(v)))
                .collect::<Vec<_>>()
                .join(", ");
            value.push_str(&list);
            req.headers
                .retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
            req.headers.push(Header {
                key: "Authorization".into(),
                value,
            });
        }
        OAuth1Placement::Query => {
            {
                let mut q = url.query_pairs_mut();
                for (k, v) in &oauth {
                    q.append_pair(k, v);
                }
            }
            req.url = url.into();
        }
        OAuth1Placement::Body => {
            let extra = oauth
                .iter()
                .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            let existing: &[u8] = match &req.body {
                PreparedBody::Bytes(b) => b,
                _ => b"",
            };
            let mut out = Vec::with_capacity(existing.len() + extra.len() + 1);
            out.extend_from_slice(existing);
            if !existing.is_empty() {
                out.push(b'&');
            }
            out.extend_from_slice(extra.as_bytes());
            req.body = PreparedBody::Bytes(Bytes::from(out));
            if !form {
                req.headers
                    .retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
                req.headers.push(Header {
                    key: "Content-Type".into(),
                    value: "application/x-www-form-urlencoded".into(),
                });
            }
        }
    }
    Ok(())
}
