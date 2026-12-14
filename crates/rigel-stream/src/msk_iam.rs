//! AWS MSK IAM authentication: an OAUTHBEARER token that is a SigV4-presigned
//! `kafka-cluster:Connect` URL, base64url-encoded (the scheme used by
//! `aws-msk-iam-sasl-signer`). Credentials come from `AWS_ACCESS_KEY_ID`,
//! `AWS_SECRET_ACCESS_KEY` and optional `AWS_SESSION_TOKEN`.

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::config::{OAuthTokenData, TokenProvider, now_ms};

const EXPIRES_SECS: u64 = 900;

/// Generates MSK IAM tokens from static or environment credentials.
pub struct MskIamProvider {
    region: String,
    access_key: String,
    secret_key: String,
    session_token: Option<String>,
}

impl MskIamProvider {
    /// Reads credentials from the standard AWS environment variables.
    pub fn from_env(region: &str) -> Result<Self> {
        Ok(Self {
            region: region.to_string(),
            access_key: std::env::var("AWS_ACCESS_KEY_ID")
                .context("AWS_ACCESS_KEY_ID is not set")?,
            secret_key: std::env::var("AWS_SECRET_ACCESS_KEY")
                .context("AWS_SECRET_ACCESS_KEY is not set")?,
            session_token: std::env::var("AWS_SESSION_TOKEN").ok(),
        })
    }

    /// A provider with fixed credentials (tests).
    #[cfg(test)]
    pub(crate) fn for_test(region: &str, secret_key: &str) -> Self {
        Self {
            region: region.to_owned(),
            access_key: "AKIDEXAMPLE".into(),
            secret_key: secret_key.to_owned(),
            session_token: None,
        }
    }

    /// Builds the token for the given epoch-seconds instant.
    pub fn token_at(&self, now_secs: u64) -> String {
        let (date, stamp) = amz_times(now_secs);
        let host = format!("kafka.{}.amazonaws.com", self.region);
        let scope = format!("{date}/{}/kafka-cluster/aws4_request", self.region);
        let credential = format!("{}/{scope}", self.access_key);

        let mut q: Vec<(&str, String)> = vec![
            ("Action", "kafka-cluster:Connect".into()),
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".into()),
            ("X-Amz-Credential", credential),
            ("X-Amz-Date", stamp.clone()),
            ("X-Amz-Expires", EXPIRES_SECS.to_string()),
            ("X-Amz-SignedHeaders", "host".into()),
        ];
        if let Some(t) = &self.session_token {
            q.push(("X-Amz-Security-Token", t.clone()));
        }
        q.sort_by(|a, b| a.0.cmp(b.0));
        let canonical_query = q
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical = format!(
            "GET\n/\n{canonical_query}\nhost:{host}\n\nhost\n{}",
            hex::encode(Sha256::digest(b""))
        );
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let k = hmac(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date.as_bytes(),
        );
        let k = hmac(&k, self.region.as_bytes());
        let k = hmac(&k, b"kafka-cluster");
        let k = hmac(&k, b"aws4_request");
        let sig = hex::encode(hmac(&k, to_sign.as_bytes()));
        let url =
            format!("https://{host}/?{canonical_query}&X-Amz-Signature={sig}&User-Agent=rigel");
        URL_SAFE_NO_PAD.encode(url)
    }
}

impl TokenProvider for MskIamProvider {
    fn fingerprint(&self) -> u64 {
        let profile = std::env::var("AWS_PROFILE").unwrap_or_default();
        crate::config::hash_of(&[
            "msk",
            &self.region,
            &self.access_key,
            &self.secret_key,
            self.session_token.as_deref().unwrap_or(""),
            &profile,
        ])
    }

    fn token(&self) -> Result<OAuthTokenData> {
        let now = now_ms();
        Ok(OAuthTokenData {
            token: self.token_at((now / 1000) as u64),
            principal: "rigel-msk-iam".into(),
            expires_at_ms: now + (EXPIRES_SECS as i64) * 1000,
        })
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // HMAC accepts keys of any length, so construction cannot fail.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return Vec::new();
    };
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// RFC 3986 percent-encoding as SigV4 requires (unreserved characters kept).
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `(YYYYMMDD, YYYYMMDDTHHMMSSZ)` for epoch seconds (UTC).
fn amz_times(secs: u64) -> (String, String) {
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
    let date = format!("{y:04}{m:02}{d:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    (date, stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_amz_times() {
        assert_eq!(amz_times(0).1, "19700101T000000Z");
        // 2015-08-30T12:36:00Z (AWS SigV4 documentation date).
        assert_eq!(amz_times(1_440_938_160).1, "20150830T123600Z");
        assert_eq!(amz_times(1_440_938_160).0, "20150830");
    }

    #[test]
    fn token_is_a_signed_presigned_url() {
        let p = MskIamProvider {
            region: "us-east-1".into(),
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "secret".into(),
            session_token: Some("tok/en+1".into()),
        };
        let t = p.token_at(1_440_938_160);
        assert!(!t.contains('=') && !t.contains('+') && !t.contains('/'));
        let url = String::from_utf8(URL_SAFE_NO_PAD.decode(&t).unwrap()).unwrap();
        assert!(
            url.starts_with(
                "https://kafka.us-east-1.amazonaws.com/?Action=kafka-cluster%3AConnect"
            )
        );
        assert!(url.contains(
            "X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fkafka-cluster%2Faws4_request"
        ));
        assert!(url.contains("X-Amz-Security-Token=tok%2Fen%2B1"));
        assert!(url.contains("X-Amz-SignedHeaders=host"));
        assert!(url.contains("&X-Amz-Signature="));
        assert_eq!(p.token_at(1_440_938_160), t, "signing is deterministic");
        assert_ne!(p.token_at(1_440_938_161), t);
    }
}
