//! Hawk request signing (hawk.1 header MAC, optional payload hash).

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use rigel_model::{HawkAlgorithm, HawkAuth};
use rigel_script::Header;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use url::Url;

use super::AuthError;
use crate::http::{PreparedBody, PreparedRequest};

fn mac_b64<M: Mac + KeyInit>(key: &[u8], data: &[u8]) -> Result<String, AuthError> {
    let mut m = <M as KeyInit>::new_from_slice(key)
        .map_err(|_| AuthError::Config("Hawk: invalid key".into()))?;
    m.update(data);
    Ok(STANDARD.encode(m.finalize().into_bytes()))
}

/// Payload hash: `hawk.1.payload\n<mime>\n<payload>\n`.
pub fn payload_hash(alg: HawkAlgorithm, content_type: &str, payload: &[u8]) -> String {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut data = Vec::with_capacity(payload.len() + mime.len() + 32);
    data.extend_from_slice(b"hawk.1.payload\n");
    data.extend_from_slice(mime.as_bytes());
    data.push(b'\n');
    data.extend_from_slice(payload);
    data.push(b'\n');
    match alg {
        HawkAlgorithm::Sha256 => STANDARD.encode(Sha256::digest(&data)),
        HawkAlgorithm::Sha1 => STANDARD.encode(Sha1::digest(&data)),
    }
}

/// Add the `Authorization: Hawk …` header.
pub fn apply(cfg: &HawkAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    if cfg.id.is_empty() || cfg.key.is_empty() {
        return Err(AuthError::Config("Hawk: id and key are required".into()));
    }
    let url =
        Url::parse(&req.url).map_err(|e| AuthError::Config(format!("Hawk: invalid URL: {e}")))?;
    let host = url
        .host_str()
        .ok_or_else(|| AuthError::Config("Hawk: URL has no host".into()))?
        .to_ascii_lowercase();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| AuthError::Config("Hawk: URL has no port".into()))?;
    let mut resource = url.path().to_owned();
    if let Some(q) = url.query() {
        resource.push('?');
        resource.push_str(q);
    }

    let ts = match &cfg.timestamp {
        Some(t) if !t.is_empty() => t.clone(),
        _ => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| AuthError::Config("Hawk: time is before 1970".into()))?
            .as_secs()
            .to_string(),
    };
    let nonce = match &cfg.nonce {
        Some(n) if !n.is_empty() => n.clone(),
        _ => uuid::Uuid::new_v4().simple().to_string()[..6].to_owned(),
    };

    let hash = if cfg.include_payload_hash {
        let body: &[u8] = match &req.body {
            PreparedBody::None => b"",
            PreparedBody::Bytes(b) => b,
            PreparedBody::Multipart(_) | PreparedBody::File { .. } => {
                return Err(AuthError::Config(
                    "Hawk: payload hash is not supported for multipart bodies".into(),
                ));
            }
        };
        let ct = req
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("content-type"))
            .map_or("", |h| h.value.as_str());
        Some(payload_hash(cfg.algorithm, ct, body))
    } else {
        None
    };

    let ext = cfg.ext.as_deref().filter(|s| !s.is_empty());
    let app = cfg.app.as_deref().filter(|s| !s.is_empty());
    let dlg = cfg.dlg.as_deref().filter(|s| !s.is_empty());

    let mut norm = format!(
        "hawk.1.header\n{ts}\n{nonce}\n{}\n{resource}\n{host}\n{port}\n{}\n{}\n",
        req.method.to_ascii_uppercase(),
        hash.as_deref().unwrap_or(""),
        ext.map(|e| e.replace('\\', "\\\\").replace('\n', "\\n"))
            .unwrap_or_default(),
    );
    if let Some(app) = app {
        norm.push_str(&format!("{app}\n{}\n", dlg.unwrap_or("")));
    }
    let mac = match cfg.algorithm {
        HawkAlgorithm::Sha256 => mac_b64::<Hmac<Sha256>>(cfg.key.as_bytes(), norm.as_bytes())?,
        HawkAlgorithm::Sha1 => mac_b64::<Hmac<Sha1>>(cfg.key.as_bytes(), norm.as_bytes())?,
    };

    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut value = format!(
        "Hawk id=\"{}\", ts=\"{ts}\", nonce=\"{nonce}\"",
        esc(&cfg.id)
    );
    if let Some(h) = &hash {
        value.push_str(&format!(", hash=\"{h}\""));
    }
    if let Some(e) = ext {
        value.push_str(&format!(", ext=\"{}\"", esc(e)));
    }
    value.push_str(&format!(", mac=\"{mac}\""));
    if let Some(a) = app {
        value.push_str(&format!(", app=\"{}\"", esc(a)));
        if let Some(d) = dlg {
            value.push_str(&format!(", dlg=\"{}\"", esc(d)));
        }
    }
    req.headers
        .retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
    req.headers.push(Header {
        key: "Authorization".into(),
        value,
    });
    Ok(())
}
