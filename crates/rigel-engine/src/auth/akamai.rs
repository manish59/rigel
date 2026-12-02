//! Akamai EdgeGrid signing (`EG1-HMAC-SHA256`).

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use rigel_model::AkamaiAuth;
use rigel_script::Header;
use sha2::{Digest, Sha256};
use url::Url;

use super::AuthError;
use crate::http::{PreparedBody, PreparedRequest};

const DEFAULT_MAX_BODY: u64 = 131_072;

fn hmac_b64(key: &[u8], data: &[u8]) -> Result<String, AuthError> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key)
        .map_err(|_| AuthError::Config("Akamai EdgeGrid: invalid key".into()))?;
    m.update(data);
    Ok(STANDARD.encode(m.finalize().into_bytes()))
}

/// Format seconds since the epoch as `yyyyMMddTHH:mm:ss+0000`.
fn format_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}:{:02}:{:02}+0000",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Add the `EG1-HMAC-SHA256` Authorization header.
pub fn apply(cfg: &AkamaiAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    for (n, v) in [
        ("client_token", &cfg.client_token),
        ("access_token", &cfg.access_token),
        ("client_secret", &cfg.client_secret),
    ] {
        if v.is_empty() {
            return Err(AuthError::Config(format!("Akamai EdgeGrid: {n} is empty")));
        }
    }
    let url = Url::parse(&req.url)
        .map_err(|e| AuthError::Config(format!("Akamai EdgeGrid: invalid URL: {e}")))?;
    let host = url
        .host_str()
        .ok_or_else(|| AuthError::Config("Akamai EdgeGrid: URL has no host".into()))?;
    let host = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let mut path = url.path().to_owned();
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }

    let timestamp = match &cfg.timestamp {
        Some(t) if !t.is_empty() => t.clone(),
        _ => {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| AuthError::Config("Akamai EdgeGrid: time is before 1970".into()))?
                .as_secs();
            format_timestamp(secs)
        }
    };
    let nonce = match &cfg.nonce {
        Some(n) if !n.is_empty() => n.clone(),
        _ => uuid::Uuid::new_v4().to_string(),
    };

    // Only POST bodies are hashed (truncated to max_body).
    let content_hash = match &req.body {
        PreparedBody::Bytes(b) if req.method.eq_ignore_ascii_case("POST") && !b.is_empty() => {
            let max = cfg.max_body.unwrap_or(DEFAULT_MAX_BODY);
            let n = usize::try_from(max).unwrap_or(usize::MAX).min(b.len());
            STANDARD.encode(Sha256::digest(&b[..n]))
        }
        _ => String::new(),
    };

    let canonical_headers = cfg
        .headers_to_sign
        .iter()
        .filter_map(|name| {
            let h = req
                .headers
                .iter()
                .find(|h| h.key.eq_ignore_ascii_case(name))?;
            let v = h.value.split_whitespace().collect::<Vec<_>>().join(" ");
            Some(format!("{}:{v}", name.to_ascii_lowercase()))
        })
        .collect::<Vec<_>>()
        .join("\t");

    let auth_prefix = format!(
        "EG1-HMAC-SHA256 client_token={};access_token={};timestamp={timestamp};nonce={nonce};",
        cfg.client_token, cfg.access_token
    );
    let data = [
        &req.method.to_ascii_uppercase(),
        url.scheme(),
        &host,
        &path,
        &canonical_headers,
        &content_hash,
        &auth_prefix,
    ]
    .join("\t");
    let signing_key = hmac_b64(cfg.client_secret.as_bytes(), timestamp.as_bytes())?;
    let signature = hmac_b64(signing_key.as_bytes(), data.as_bytes())?;

    req.headers
        .retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
    req.headers.push(Header {
        key: "Authorization".into(),
        value: format!("{auth_prefix}signature={signature}"),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::format_timestamp;

    #[test]
    fn timestamp_format() {
        assert_eq!(format_timestamp(1_395_430_461), "20140321T19:34:21+0000");
        assert_eq!(format_timestamp(0), "19700101T00:00:00+0000");
        assert_eq!(format_timestamp(951_782_400), "20000229T00:00:00+0000");
    }
}
