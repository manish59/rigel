//! Secret masking. Everything the model sees passes through a [`Redactor`].
//!
//! Two layers: (1) exact secret values (resolved secret variables, auth
//! credentials, tokens added to the outgoing request) in raw, JSON-escaped
//! and percent-encoded forms; (2) pattern defence-in-depth for
//! `Authorization`-style values.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

/// Replacement text used in string output.
pub const MASK: &str = "[REDACTED]";

/// Secrets shorter than this are not masked (they would shred normal text).
const MIN_SECRET_LEN: usize = 4;

/// Header names whose values never reach the model.
pub fn is_sensitive_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "api-key"
            | "x-auth-token"
            | "x-csrf-token"
            | "x-amz-security-token"
    ) || n.contains("secret")
        || n.contains("token")
}

/// Masks a set of secret values wherever they occur.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// Every textual form of every secret, longest first.
    needles: Vec<String>,
}

fn pct_encode(s: &str) -> String {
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

fn json_escape(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap_or_default();
    q.get(1..q.len().saturating_sub(1))
        .unwrap_or_default()
        .to_owned()
}

fn auth_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Static pattern, exercised by the unit tests below.
        Regex::new(r"(?i)\b(bearer|basic|digest|token)\s+[A-Za-z0-9._~+/=\-]{8,}")
            .expect("static regex")
    })
}

impl Redactor {
    /// An empty redactor (pattern layer only).
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a secret value (and its escaped forms).
    pub fn add(&mut self, secret: &str) {
        let secret = secret.trim();
        if secret.len() < MIN_SECRET_LEN {
            return;
        }
        for form in [secret.to_owned(), json_escape(secret), pct_encode(secret)] {
            if form.len() >= MIN_SECRET_LEN && !self.needles.contains(&form) {
                self.needles.push(form);
            }
        }
        self.needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
    }

    /// Register many secrets.
    pub fn extend<'a>(&mut self, secrets: impl IntoIterator<Item = &'a str>) {
        for s in secrets {
            self.add(s);
        }
    }

    /// Merge another redactor into this one.
    pub fn merge(&mut self, other: &Redactor) {
        for n in &other.needles {
            if !self.needles.contains(n) {
                self.needles.push(n.clone());
            }
        }
        self.needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
    }

    /// Number of registered needles (for tests).
    pub fn len(&self) -> usize {
        self.needles.len()
    }

    /// True when no secret values are registered.
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Mask secrets in text.
    pub fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut out: Cow<'a, str> = Cow::Borrowed(text);
        for n in &self.needles {
            if out.contains(n.as_str()) {
                out = Cow::Owned(out.replace(n.as_str(), MASK));
            }
        }
        let re = auth_pattern();
        if re.is_match(&out) {
            out = Cow::Owned(re.replace_all(&out, format!("$1 {MASK}")).into_owned());
        }
        out
    }

    /// Mask secrets in bytes, keeping the length (so byte ranges stay
    /// valid). Borrows when nothing matched.
    pub fn mask_bytes<'a>(&self, data: &'a [u8]) -> Cow<'a, [u8]> {
        let mut out: Cow<'a, [u8]> = Cow::Borrowed(data);
        for n in &self.needles {
            let nb = n.as_bytes();
            let mut i = 0;
            while i + nb.len() <= out.len() {
                match find(&out[i..], nb) {
                    Some(p) => {
                        let start = i + p;
                        out.to_mut()[start..start + nb.len()].fill(b'*');
                        i = start + nb.len();
                    }
                    None => break,
                }
            }
        }
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(p) = memchr_in(&hay[from..], first) {
        let at = from + p;
        if hay[at..].starts_with(needle) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

fn memchr_in(hay: &[u8], b: u8) -> Option<usize> {
    hay.iter().position(|&x| x == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_raw_escaped_and_encoded() {
        let mut r = Redactor::new();
        r.add("s3cr\"et/value");
        let text = r#"a s3cr"et/value b s3cr\"et/value c s3cr%22et%2Fvalue"#;
        let out = r.mask(text);
        assert!(!out.contains("s3cr"), "{out}");
    }

    #[test]
    fn bytes_masking_keeps_length() {
        let mut r = Redactor::new();
        r.add("hunter22");
        let out = r.mask_bytes(b"xx hunter22 yy hunter22");
        assert_eq!(&*out, b"xx ******** yy ********");
    }

    #[test]
    fn short_secrets_are_ignored() {
        let mut r = Redactor::new();
        r.add("ab");
        assert!(r.is_empty());
    }

    #[test]
    fn pattern_layer_masks_bearer() {
        let r = Redactor::new();
        assert!(
            !r.mask("Authorization: Bearer abcdef123456")
                .contains("abcdef")
        );
    }
}
