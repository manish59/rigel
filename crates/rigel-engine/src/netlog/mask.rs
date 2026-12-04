//! Hiding secrets in logged exchanges: known secret values (raw,
//! JSON-escaped, percent-encoded), credential headers, `Set-Cookie` values,
//! URL user info and secret-shaped text (`rigel-secretscan`).
//!
//! The same rules as stored run responses (`run_store::responses`), with a
//! configurable mask so the desktop can show `••••••`.

use bytes::Bytes;
use rigel_script::Header;

use super::{BodyData, Exchange};
use crate::run_store::responses::{CREDENTIAL_HEADERS, MIN_SECRET_LEN, secret_forms};

/// Mask shown in the desktop app.
pub const DOTS: &str = "••••••";
/// Mask written to exports (HAR) and reports.
pub const STARS: &str = "***";

/// Masks values in exchanges.
#[derive(Debug, Clone)]
pub struct Masker {
    forms: Vec<String>,
    mask: &'static str,
}

impl Masker {
    /// A masker for these secret values, replacing them with `mask`.
    pub fn new(secrets: &[String], mask: &'static str) -> Self {
        let mut forms: Vec<String> = secrets
            .iter()
            .filter(|s| s.len() >= MIN_SECRET_LEN)
            .flat_map(|s| secret_forms(s))
            .collect();
        // Longest first, so a secret containing another is replaced whole.
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        forms.dedup();
        Self { forms, mask }
    }

    /// The mask text.
    pub fn mask(&self) -> &'static str {
        self.mask
    }

    /// `text` with known secrets and detected credentials masked.
    pub fn text(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for f in &self.forms {
            if out.contains(f.as_str()) {
                out = out.replace(f.as_str(), self.mask);
            }
        }
        let red = rigel_secretscan::redact_text(&out);
        if self.mask == "[REDACTED]" {
            red
        } else {
            red.replace("[REDACTED]", self.mask)
        }
    }

    /// True when `text` holds something [`Masker::text`] would hide.
    pub fn has_secret(&self, text: &str) -> bool {
        self.text(text) != text
    }

    /// One header value, masked: credential headers entirely, `Set-Cookie`
    /// keeping the cookie name and attributes.
    pub fn header(&self, name: &str, value: &str) -> String {
        if is_credential_header(name) {
            return match value.split_once(' ') {
                // Keep the scheme (`Bearer`, `Basic`) so the header still reads.
                Some((scheme, _))
                    if name.eq_ignore_ascii_case("authorization")
                        || name.eq_ignore_ascii_case("proxy-authorization") =>
                {
                    format!("{scheme} {}", self.mask)
                }
                _ => self.mask.to_owned(),
            };
        }
        if name.eq_ignore_ascii_case("set-cookie") {
            let (pair, attrs) = value.split_once(';').unwrap_or((value, ""));
            let cookie = pair.split_once('=').map_or(pair, |(n, _)| n).trim();
            return if attrs.is_empty() {
                format!("{cookie}={}", self.mask)
            } else {
                format!("{cookie}={};{}", self.mask, self.text(attrs))
            };
        }
        self.text(value)
    }

    /// True when the header's value would be masked.
    pub fn header_is_secret(&self, name: &str, value: &str) -> bool {
        self.header(name, value) != value
    }

    /// A URL with user info and secrets masked.
    pub fn url(&self, url: &str) -> String {
        let mut s = url.to_owned();
        if let Ok(mut u) = url::Url::parse(url)
            && (!u.username().is_empty() || u.password().is_some())
        {
            let _ = u.set_username(self.mask);
            let _ = u.set_password(None);
            s = u.to_string();
        }
        self.text(&s)
    }

    /// Headers with values masked.
    pub fn headers(&self, headers: &[Header]) -> Vec<Header> {
        headers
            .iter()
            .map(|h| Header {
                key: h.key.clone(),
                value: self.header(&h.key, &h.value),
            })
            .collect()
    }

    /// A body with text masked (binary bodies are kept as they are).
    pub fn body(&self, body: &BodyData) -> BodyData {
        match std::str::from_utf8(&body.bytes) {
            Ok(t) if !t.is_empty() => {
                let m = self.text(t);
                if m == t {
                    body.clone()
                } else {
                    BodyData {
                        bytes: Bytes::from(m.into_bytes()),
                        size: body.size,
                        note: body.note.clone(),
                    }
                }
            }
            _ => body.clone(),
        }
    }

    /// A copy of `ex` with every value masked (for storage and export).
    pub fn exchange(&self, ex: &Exchange) -> Exchange {
        let mut out = ex.clone();
        out.url = self.url(&ex.url);
        out.final_url = self.url(&ex.final_url);
        out.redirects = ex.redirects.iter().map(|u| self.url(u)).collect();
        out.request_headers = self.headers(&ex.request_headers);
        out.request_body = self.body(&ex.request_body);
        out.error = ex.error.as_deref().map(|e| self.text(e));
        if let Some(r) = out.response.as_mut() {
            r.headers = self.headers(&r.headers);
            r.body = self.body(&r.body);
        }
        out.masked = true;
        out.secrets.clear();
        out
    }
}

/// True for headers whose whole value is a credential.
pub fn is_credential_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    CREDENTIAL_HEADERS.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(k: &str, v: &str) -> Header {
        Header {
            key: k.into(),
            value: v.into(),
        }
    }

    #[test]
    fn masks_secret_values_in_every_form() {
        let m = Masker::new(&["s3cr\"et+val".into()], DOTS);
        assert_eq!(m.text("a s3cr\"et+val b"), "a •••••• b");
        assert_eq!(m.text(r#"{"k":"s3cr\"et+val"}"#), r#"{"k":"••••••"}"#);
        assert_eq!(m.text("q=s3cr%22et%2Bval"), "q=••••••");
        // Short values are never masked (they would match everywhere).
        let short = Masker::new(&["ab".into()], DOTS);
        assert_eq!(short.text("abc"), "abc");
    }

    #[test]
    fn credential_headers_keep_only_the_scheme() {
        let m = Masker::new(&[], STARS);
        assert_eq!(m.header("Authorization", "Bearer abc.def"), "Bearer ***");
        assert_eq!(m.header("X-Api-Key", "k-123"), "***");
        assert_eq!(m.header("Cookie", "a=1; b=2"), "***");
        assert_eq!(
            m.header("Set-Cookie", "sid=xyz; Path=/; HttpOnly"),
            "sid=***; Path=/; HttpOnly"
        );
        assert_eq!(m.header("Accept", "*/*"), "*/*");
        assert!(m.header_is_secret("authorization", "Basic Zm9v"));
        assert!(!m.header_is_secret("accept", "*/*"));
    }

    #[test]
    fn exchange_is_masked_everywhere() {
        let secret = "tok-1234567".to_owned();
        let ex = Exchange {
            method: "POST".into(),
            url: format!("https://u:p@api.test/x?key={secret}"),
            final_url: format!("https://api.test/x?key={secret}"),
            request_headers: vec![h("X-Trace", &secret), h("Authorization", "Bearer zzz")],
            request_body: BodyData::full(Bytes::from(format!("{{\"t\":\"{secret}\"}}"))),
            response: Some(super::super::ResponseData {
                status: 200,
                headers: vec![h("Set-Cookie", "sid=abc; Path=/")],
                body: BodyData::full(Bytes::from(format!("echo {secret}"))),
                ..Default::default()
            }),
            secrets: vec![secret.clone()],
            ..Default::default()
        };
        let m = Masker::new(&ex.secrets, STARS).exchange(&ex);
        let all = serde_json::to_string(&m).unwrap();
        assert!(!all.contains(&secret), "{all}");
        assert!(!all.contains("zzz"), "{all}");
        assert!(!all.contains("u:p@"), "{all}");
        assert!(!all.contains("sid=abc"), "{all}");
        assert!(m.masked);
        assert!(m.secrets.is_empty());
    }
}
