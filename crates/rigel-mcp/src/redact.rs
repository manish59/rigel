//! Secret masking. Everything the model sees passes through a [`Redactor`].
//!
//! Two layers: (1) exact secret values (resolved secret variables, auth
//! credentials, tokens added to the outgoing request) in raw, JSON-escaped
//! (`\"`, `\/`, `\uXXXX`) and percent-encoded (`%2f`, `+`) forms, matched
//! ASCII case-insensitively; (2) pattern defence-in-depth for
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
    /// Every textual form of every secret, ASCII-lowercased, longest first.
    /// Matching is ASCII case-insensitive, so one lowercase form covers
    /// upper/lower hex digits and servers that change the case of an echo.
    needles: Vec<String>,
}

fn pct_encode(s: &str, space_as_plus: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' && space_as_plus {
            out.push('+');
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

/// `\uXXXX` escapes. `only_non_ascii` keeps ASCII as is (Python's
/// `ensure_ascii`); otherwise every non-alphanumeric char is escaped.
fn u_escape(s: &str, only_non_ascii: bool) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for c in s.chars() {
        let keep = if only_non_ascii {
            c.is_ascii()
        } else {
            c.is_ascii_alphanumeric()
        };
        if keep {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// Cheap pre-check for the pattern layer: text that names a scheme or a
/// credential key (most output does not, and skips the regexes).
fn auth_hint() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Static pattern, exercised by the unit tests below.
        Regex::new(
            r"(?i)bearer|basic|digest|negotiate|token|authorization|secret|passw|api_?key|private_key",
        )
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
        let json = json_escape(secret);
        // JSON with non-ASCII as \uXXXX (Python `ensure_ascii`, Java, ...).
        let json_ascii = u_escape(&json, true);
        let forms = [
            json_ascii.replace('/', "\\/"),
            json_ascii,
            secret.to_owned(),
            json.replace('/', "\\/"),
            json,
            pct_encode(secret, false),
            pct_encode(secret, true),
            u_escape(secret, false),
            u_escape(secret, true),
        ];
        for form in forms {
            let form = form.to_ascii_lowercase();
            if form.len() >= MIN_SECRET_LEN && !self.needles.contains(&form) {
                self.needles.push(form);
            }
        }
        self.sort();
    }

    fn sort(&mut self) {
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
        self.sort();
    }

    /// Number of registered needles (for tests).
    pub fn len(&self) -> usize {
        self.needles.len()
    }

    /// True when no secret values are registered.
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Merged byte ranges of `data` that hold any secret form.
    fn spans(&self, data: &[u8]) -> Vec<(usize, usize)> {
        if self.needles.is_empty() {
            return vec![];
        }
        let lower = data.to_ascii_lowercase();
        let mut spans: Vec<(usize, usize)> = vec![];
        for n in &self.needles {
            let nb = n.as_bytes();
            let mut i = 0;
            while i + nb.len() <= lower.len() {
                match find(&lower[i..], nb) {
                    Some(p) => {
                        spans.push((i + p, i + p + nb.len()));
                        i += p + 1;
                    }
                    None => break,
                }
            }
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = vec![];
        for (a, b) in spans {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        merged
    }

    /// Mask secrets in text.
    pub fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let spans = self.spans(text.as_bytes());
        let mut out: Cow<'a, str> = if spans.is_empty() {
            Cow::Borrowed(text)
        } else {
            let mut s = String::with_capacity(text.len());
            let mut at = 0;
            for (a, b) in spans {
                s.push_str(&text[at..a]);
                s.push_str(MASK);
                at = b;
            }
            s.push_str(&text[at..]);
            Cow::Owned(s)
        };
        // Structural rules (Authorization values, credential-shaped words
        // after `Bearer`/`Basic`/`token`, credential keys), not "any word
        // after a scheme name": "Basic challenge" and "token endpoint" stay.
        if auth_hint().is_match(&out) {
            let masked = rigel_secretscan::mask_credentials(&out, MASK);
            if masked != *out {
                out = Cow::Owned(masked);
            }
        }
        out
    }

    /// Mask secrets in bytes, keeping the length (so byte ranges stay
    /// valid). Borrows when nothing matched.
    pub fn mask_bytes<'a>(&self, data: &'a [u8]) -> Cow<'a, [u8]> {
        let spans = self.spans(data);
        if spans.is_empty() {
            return Cow::Borrowed(data);
        }
        let mut out = data.to_vec();
        for (a, b) in spans {
            out[a..b].fill(b'*');
        }
        Cow::Owned(out)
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
    fn masks_every_encoding_a_server_might_echo() {
        let mut r = Redactor::new();
        r.add("ab/c d+e\"f\u{e9}");
        for form in [
            "ab/c d+e\"f\u{e9}",
            "ab\\/c d+e\\\"f\u{e9}",
            "ab%2fc%20d%2be%22f%c3%a9",
            "ab%2Fc+d%2Be%22f%C3%A9",
            "ab\\u002fc\\u0020d\\u002be\\u0022f\\u00e9",
            "AB\\u002FC\\u0020D\\u002BE\\u0022F\\u00E9",
            "ab/c d+e\\\"f\\u00e9",
        ] {
            let text = format!("x {form} y");
            assert_eq!(r.mask(&text), format!("x {MASK} y"), "form {form:?}");
        }
    }

    #[test]
    fn matching_is_case_insensitive_and_overlap_safe() {
        let mut r = Redactor::new();
        r.add("Secret-Value-1");
        r.add("secret-value-1-plus");
        assert_eq!(r.mask("a SECRET-VALUE-1-PLUS b"), format!("a {MASK} b"));
        assert_eq!(&*r.mask_bytes(b"xx sEcReT-vAlUe-1"), b"xx **************");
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

    #[test]
    fn pattern_layer_keeps_ordinary_words() {
        let r = Redactor::new();
        for t in [
            "Basic challenge",
            "token accepted",
            "auth token: token endpoint returned HTTP 401",
            "Digest challenge answered",
            "Bearer authentication required",
        ] {
            assert_eq!(r.mask(t), t);
        }
    }

    #[test]
    fn pattern_layer_masks_real_credentials() {
        let r = Redactor::new();
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{}.c2ln", "eyJzdWIiOiIxIn0");
        let gh = format!("ghp_{}", "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5");
        for (t, secret) in [
            (format!("Bearer {jwt}"), "eyJzdWIi"),
            (format!("token {gh}"), "aB3dE5"),
            (
                "Authorization: Basic dXNlcjpwYXNz".to_owned(),
                "dXNlcjpwYXNz",
            ),
            ("Basic dXNlcjpwYXNz".to_owned(), "dXNlcjpwYXNz"),
            ("Bearer opaqueTokenValue".to_owned(), "opaqueTokenValue"),
            ("token=abc123".to_owned(), "abc123"),
            (r#"{"access_token":"at-1"}"#.to_owned(), "at-1"),
        ] {
            let out = r.mask(&t);
            assert!(!out.contains(secret), "{t} -> {out}");
        }
    }
}
