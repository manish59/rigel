//! Secret scanner: high-signal detectors with redacted findings.
//!
//! A finding never contains the secret: only a short prefix and the length. Placeholders
//! (`{{var}}`, `<token>`, `xxxx`, `example`) and low-entropy strings are ignored so the
//! scanner stays quiet enough to run as a CI gate and as an upload check.

use std::borrow::Cow;
use std::path::Path;
use std::sync::OnceLock;

use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};

mod forms;
pub use forms::secret_forms;

/// How serious a finding is.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Test or low-impact credential.
    Low,
    /// Likely a real credential of limited reach.
    Medium,
    /// Live, high-impact credential.
    High,
}

/// One redacted finding.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Finding {
    /// Detector id, e.g. `aws.access_key_id`.
    pub rule: String,
    /// Severity.
    pub severity: Severity,
    /// File (or logical source) the match is in.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column of the match start.
    pub column: usize,
    /// Redacted preview (never the full secret).
    pub redacted: String,
}

struct Rule {
    id: &'static str,
    severity: Severity,
    re: Regex,
    /// Capture group holding the secret.
    group: usize,
    min_entropy: f64,
}

fn rules() -> &'static [Rule] {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let mk = |id, severity, pat: &str, min_entropy| Rule {
            id,
            severity,
            re: Regex::new(pat).expect("static pattern"),
            group: 1,
            min_entropy,
        };
        vec![
            mk(
                "aws.access_key_id",
                Severity::High,
                r"\b((?:AKIA|ASIA|AGPA|AIDA|AROA|ANPA)[A-Z0-9]{16})\b",
                2.5,
            ),
            mk(
                "aws.secret_access_key",
                Severity::High,
                r#"(?i)aws_?secret_?access_?key["']?\s*[=:]\s*["']?([A-Za-z0-9/+=]{40})\b"#,
                3.5,
            ),
            mk(
                "github.token",
                Severity::High,
                r"\b((?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36,255})\b",
                3.0,
            ),
            mk(
                "github.fine_grained_pat",
                Severity::High,
                r"\b(github_pat_[A-Za-z0-9_]{40,255})\b",
                3.0,
            ),
            mk(
                "slack.token",
                Severity::High,
                r"\b(xox[abprs]-[A-Za-z0-9-]{10,200})",
                2.5,
            ),
            mk(
                "slack.webhook",
                Severity::High,
                r"(https://hooks\.slack\.com/services/T[A-Z0-9]{6,}/B[A-Z0-9]{6,}/[A-Za-z0-9]{20,})",
                3.0,
            ),
            mk(
                "stripe.live_key",
                Severity::High,
                r"\b((?:sk|rk)_live_[A-Za-z0-9]{16,})\b",
                3.0,
            ),
            mk(
                "stripe.test_key",
                Severity::Low,
                r"\b((?:sk|rk)_test_[A-Za-z0-9]{16,})\b",
                3.0,
            ),
            mk(
                "private_key",
                Severity::High,
                r"(-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY(?: BLOCK)?-----)",
                0.0,
            ),
            // A key without PEM armour: base64 DER of a PKCS#12 bundle (version 3), an
            // unencrypted PKCS#8 RSA key or a PKCS#8 P-256 key (ADR 0044).
            mk(
                "private_key.der_base64",
                Severity::High,
                r"\b((?:MII[A-Za-z0-9+/]{3}IBAzCC|MII[A-Za-z0-9+/]{3}IBADANBgkqhkiG9w0BAQEF|MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEH)[A-Za-z0-9+/]{32,}={0,2})",
                3.0,
            ),
            mk(
                "jwt",
                Severity::Medium,
                r"\b(eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})\b",
                3.0,
            ),
        ]
    })
}

fn auth_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:bearer|basic|token)\s+([A-Za-z0-9._~+/=-]{20,})")
            .expect("static pattern")
    })
}

/// Shannon entropy in bits per character.
pub fn entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let n = s.chars().count() as f64;
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

fn is_placeholder(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    if l.contains("{{") || l.contains("${") || l.contains('<') || l.contains("$(") {
        return true;
    }
    for w in [
        "example",
        "xxxx",
        "your",
        "placeholder",
        "changeme",
        "redacted",
        "dummy",
        "sample",
        "0000000000",
    ] {
        if l.contains(w) {
            return true;
        }
    }
    // A single repeated character or an alphabet run is never a real credential.
    let mut it = s.chars();
    if it.next().is_some_and(|f| it.all(|c| c == f)) {
        return true;
    }
    let b = s.as_bytes();
    let mut run = 0;
    for w in b.windows(2) {
        run = if w[1] == w[0].wrapping_add(1) {
            run + 1
        } else {
            0
        };
        if run >= 10 {
            return true;
        }
    }
    false
}

/// `abcd**** (n chars)`: enough to find the credential, never enough to use it.
pub fn redact(s: &str, keep_prefix: bool) -> String {
    let n = s.chars().count();
    if keep_prefix && n > 12 {
        let head: String = s.chars().take(4).collect();
        format!("{head}**** ({n} chars)")
    } else {
        format!("**** ({n} chars)")
    }
}

/// True when a JWT-shaped token decodes to a header with a real signing algorithm.
fn jwt_is_signed(tok: &str) -> bool {
    let mut parts = tok.split('.');
    let (Some(h), Some(_), Some(sig)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(h) else {
        return false;
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return false;
    };
    let alg = v["alg"].as_str().unwrap_or("none");
    !alg.eq_ignore_ascii_case("none") && !sig.is_empty()
}

/// Key names (compared lowercase with `_`, `-`, `$` and spaces removed) that name a paging
/// cursor: a position in a list, not a credential, even though some contain "token".
const PAGING_NAMES: &[&str] = &[
    "continuationtoken",
    "nextpagetoken",
    "pagetoken",
    "nexttoken",
    "cursor",
    "nextcursor",
    "pagecursor",
    "skiptoken",
];

/// Longest value (in characters, after percent-decoding) that can pass as a paging cursor.
const MAX_CURSOR_CHARS: usize = 40;

/// True when `name` is a paging-cursor name (`continuationToken`, `nextPageToken`,
/// `pageToken`, `cursor`, `next_cursor`, `skipToken`, `$skiptoken`, ...).
pub fn is_paging_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' ' | '$'))
        .flat_map(char::to_lowercase)
        .collect();
    PAGING_NAMES.contains(&n.as_str())
}

/// `%XX` escapes decoded byte for byte (invalid escapes kept), for measuring a value.
fn percent_decoded(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(x) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(x);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// True when `value`, held by a key called `name`, is a paging cursor and not a credential:
/// the name is a paging name ([`is_paging_name`]) and the value is short (at most 40
/// characters) and low in information: mostly digits and separators (a date, a counter, an
/// offset), or low entropy. A value any detector flags, or one that looks like a random token
/// (long, letter-heavy, high entropy), is still a credential under any name.
pub fn is_paging_cursor(name: &str, value: &str) -> bool {
    if !is_paging_name(name) {
        return false;
    }
    let v = percent_decoded(value.trim());
    let n = v.chars().count();
    if n == 0 || n > MAX_CURSOR_CHARS || !scan_text("value", &v).is_empty() {
        return false;
    }
    let letters = v.chars().filter(char::is_ascii_alphabetic).count();
    letters * 3 <= n || entropy(&v) < 3.0
}

/// Scan one text blob; `file` is only used to label findings.
pub fn scan_text(file: &str, text: &str) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if line.len() > 20_000 {
            continue;
        }
        for r in rules() {
            for caps in r.re.captures_iter(line) {
                let Some(m) = caps.get(r.group) else { continue };
                let s = m.as_str();
                if is_placeholder(s) || entropy(s) < r.min_entropy {
                    continue;
                }
                if r.id == "jwt" && !jwt_is_signed(s) {
                    continue;
                }
                out.push(Finding {
                    rule: r.id.to_string(),
                    severity: r.severity,
                    file: file.to_string(),
                    line: i + 1,
                    column: line[..m.start()].chars().count() + 1,
                    redacted: redact(s, r.id != "private_key"),
                });
            }
        }
        // Authorization header values: the header name and value may sit on adjacent
        // lines (TOML `name = ..` / `value = ..`), so look at a short window.
        if line.to_ascii_lowercase().contains("authorization") {
            for (off, l) in lines[i..lines.len().min(i + 3)].iter().enumerate() {
                for caps in auth_re().captures_iter(l) {
                    let Some(m) = caps.get(1) else { continue };
                    let s = m.as_str();
                    let ln = i + off + 1;
                    let dup = out.iter().any(|f| f.line == ln && f.file == file);
                    if dup || is_placeholder(s) || entropy(s) < 3.5 {
                        continue;
                    }
                    out.push(Finding {
                        rule: "authorization.high_entropy".into(),
                        severity: Severity::Medium,
                        file: file.to_string(),
                        line: ln,
                        column: l[..m.start()].chars().count() + 1,
                        redacted: redact(s, true),
                    });
                }
            }
        }
    }
    out
}

fn redact_match(whole: &str, secret: &str, min_entropy: f64) -> String {
    if is_placeholder(secret) || entropy(secret) < min_entropy {
        whole.to_string()
    } else {
        whole.replacen(secret, "[REDACTED]", 1)
    }
}

/// `text` with PEM private key blocks removed whole (the shared rules only
/// catch their first line); a block cut off before its end goes to the end.
fn strip_private_keys(text: &str) -> Cow<'_, str> {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    let mut out = String::new();
    let mut rest = text;
    let mut from = 0;
    while let Some(at) = rest[from..].find(BEGIN).map(|i| from + i) {
        let label = &rest[at + BEGIN.len()..];
        let is_key = label
            .find("-----")
            .is_some_and(|n| label[..n].contains("PRIVATE KEY"));
        if !is_key {
            from = at + BEGIN.len();
            continue;
        }
        out.push_str(&rest[..at]);
        out.push_str("[REDACTED]");
        let after = rest[at..].find(END).and_then(|e| {
            let tail = at + e + END.len();
            rest[tail..].find("-----").map(|d| tail + d + 5)
        });
        rest = after.map_or("", |i| &rest[i..]);
        from = 0;
    }
    if out.is_empty() {
        return Cow::Borrowed(text);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Replace every detected secret in `text` with `[REDACTED]` (for logs, audit and exports).
pub fn redact_text(text: &str) -> String {
    // First, while the BEGIN line that marks a key block is still there.
    let mut s = strip_private_keys(text).into_owned();
    for r in rules() {
        s =
            r.re.replace_all(&s, |c: &regex::Captures| {
                let whole = c.get(0).map_or("", |m| m.as_str());
                c.get(r.group).map_or_else(
                    || whole.to_string(),
                    |g| redact_match(whole, g.as_str(), r.min_entropy),
                )
            })
            .into_owned();
    }
    let s = auth_re()
        .replace_all(&s, |c: &regex::Captures| {
            let whole = c.get(0).map_or("", |m| m.as_str());
            c.get(1).map_or_else(
                || whole.to_string(),
                |g| redact_match(whole, g.as_str(), 3.5),
            )
        })
        .into_owned();
    // `Basic <base64 of user:password>` whatever its length: a short pair is
    // under the length and entropy bars above but decodes to the password.
    scheme_word_re()
        .replace_all(&s, |c: &regex::Captures| {
            if c[1].eq_ignore_ascii_case("basic") && is_basic_pair(&c[3]) {
                format!("{}{}[REDACTED]", &c[1], &c[2])
            } else {
                c[0].to_owned()
            }
        })
        .into_owned()
}

/// Whether `word` is base64 of `user:password` (what `Basic` carries).
fn is_basic_pair(word: &str) -> bool {
    let b64 = base64::engine::general_purpose::STANDARD;
    let nopad = base64::engine::general_purpose::STANDARD_NO_PAD;
    b64.decode(word)
        .or_else(|_| nopad.decode(word))
        .is_ok_and(|d| d.contains(&b':'))
}

/// `Bearer <x>`, `Basic <x>`, `token <x>` … in free text.
fn scheme_word_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(bearer|basic|digest|negotiate|token)(\s+)([A-Za-z0-9._~+/=\-]{6,})")
            .expect("static pattern")
    })
}

/// `Authorization: <scheme> <credentials>` (also `=` and quoted forms).
fn authz_header_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?im)\b((?:proxy-)?authorization)(["']?[ \t]*[:=][ \t]*["']?)(?:([A-Za-z][A-Za-z0-9-]*)([ \t]+))?([^\s"']+[^\r\n"']*)"#,
        )
        .expect("static pattern")
    })
}

/// `access_token=…`, `"client_secret": "…"`, `password: …`.
fn credential_kv_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(access_token|refresh_token|id_token|client_secret|password|passwd|api_key|apikey|private_key|token)(["']?[ \t]*[:=][ \t]*["']?)([^\s"',;&\]\)}]+)"#,
        )
        .expect("static pattern")
    })
}

/// Auth schemes an `Authorization` value starts with.
const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "digest",
    "negotiate",
    "ntlm",
    "token",
    "hawk",
    "oauth",
    "aws4-hmac-sha256",
    "dpop",
    "mac",
];

/// Whether `word` (following an auth scheme name such as `Bearer`, `Basic`
/// or `token` in free text) looks like a credential rather than an ordinary
/// word: base64 `user:password` after `Basic`; otherwise a digit, mixed case,
/// token punctuation (`. _ ~ + / =`) or 24+ characters. So `Bearer
/// abc123def`, a JWT, `ghp_…` and `Basic dXNlcjpwYXNz` are credentials while
/// "Basic challenge", "token accepted" and "token endpoint" are not.
pub fn looks_like_credential(scheme: &str, word: &str) -> bool {
    let w = word.trim_end_matches('.');
    if w.len() < 6 || w.eq_ignore_ascii_case("redacted") {
        return false;
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let b64 = base64::engine::general_purpose::STANDARD;
        let nopad = base64::engine::general_purpose::STANDARD_NO_PAD;
        let decoded = b64.decode(w).or_else(|_| nopad.decode(w));
        if decoded.is_ok_and(|d| d.contains(&b':')) {
            return true;
        }
    }
    w.chars().any(|c| c.is_ascii_digit())
        || w.chars().skip(1).any(|c| c.is_ascii_uppercase())
        || w.contains(['.', '_', '~', '+', '/', '='])
        || w.chars().count() >= 24
}

/// Mask credentials in free text with structural rules: the value of an
/// `Authorization:` header (the scheme stays), a credential-looking word after
/// `Bearer`/`Basic`/`Digest`/`Negotiate`/`token` (see
/// [`looks_like_credential`]) and the value of credential keys
/// (`access_token=…`, `"client_secret": "…"`). Ordinary words after those
/// names ("Basic challenge", "token endpoint returned …") stay.
pub fn mask_credentials(text: &str, mask: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut s = text.to_owned();
    if lower.contains("authorization") {
        s = authz_header_re()
            .replace_all(&s, |c: &regex::Captures| {
                let whole = &c[0];
                let (name, sep) = (&c[1], &c[2]);
                let value = &c[5];
                match (c.get(3), c.get(4)) {
                    // `Authorization: Bearer <anything>`: the credentials go.
                    (Some(scheme), Some(gap))
                        if AUTH_SCHEMES
                            .iter()
                            .any(|k| k.eq_ignore_ascii_case(scheme.as_str())) =>
                    {
                        format!("{name}{sep}{}{}{mask}", scheme.as_str(), gap.as_str())
                    }
                    // A bare value: masked when it looks like a credential.
                    (None, None) if looks_like_credential("", value.trim_end()) => {
                        format!("{name}{sep}{mask}")
                    }
                    // An unknown scheme: masked when its first word looks like one.
                    (Some(scheme), Some(gap))
                        if value
                            .split_whitespace()
                            .next()
                            .is_some_and(|w| looks_like_credential("", w)) =>
                    {
                        format!("{name}{sep}{}{}{mask}", scheme.as_str(), gap.as_str())
                    }
                    _ => whole.to_owned(),
                }
            })
            .into_owned();
    }
    s = scheme_word_re()
        .replace_all(&s, |c: &regex::Captures| {
            let word = &c[3];
            if word.contains(mask) || !looks_like_credential(&c[1], word) {
                return c[0].to_owned();
            }
            let dots = &word[word.trim_end_matches('.').len()..];
            format!("{}{}{mask}{dots}", &c[1], &c[2])
        })
        .into_owned();
    let lower = s.to_ascii_lowercase();
    if [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "private_key",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        s = credential_kv_re()
            .replace_all(&s, |c: &regex::Captures| {
                // A bare `token:` is prose ("auth token: token endpoint returned
                // HTTP 401"); `token=…` and a quoted `"token": …` are values.
                let sep = &c[2];
                let prose = c[1].eq_ignore_ascii_case("token")
                    && !sep.contains('=')
                    && !sep.starts_with(['"', '\'']);
                // `{{api_token}}` / `${TOKEN}` / `<token>` name a value, they are not one.
                let reference =
                    c[3].starts_with("{{") || c[3].starts_with("${") || c[3].starts_with('<');
                if prose || reference || c[3].contains(mask) {
                    c[0].to_owned()
                } else {
                    format!("{}{}{mask}", &c[1], &c[2])
                }
            })
            .into_owned();
    }
    s
}

const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".rigel-cache"];
const MAX_FILE: u64 = 2 * 1024 * 1024;

impl Finding {
    /// Stable id of a finding that survives line shifts: file, rule and the redacted preview.
    pub fn fingerprint(&self) -> String {
        format!("{}|{}|{}", self.file, self.rule, self.redacted)
    }
}

/// Where ignored findings are listed, relative to a collection root.
pub const IGNORE_FILE: &str = ".rigel/scan-ignore";

/// Fingerprints listed in `<root>/.rigel/scan-ignore` (one per line, `#` comments).
pub fn load_ignore(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join(IGNORE_FILE))
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Add `finding` to the collection's ignore list (idempotent).
pub fn add_ignore(root: &Path, finding: &Finding) -> std::io::Result<()> {
    let fp = finding.fingerprint();
    if load_ignore(root).contains(&fp) {
        return Ok(());
    }
    let path = root.join(IGNORE_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&fp);
    text.push('\n');
    std::fs::write(path, text)
}

/// Replace the secret behind `finding` in `text` with `replacement`.
///
/// Returns the new text and the secret that was removed (hand it straight to a
/// secret store; never print it). `None` when the match cannot be located or the
/// rule is multi-line (`private_key`).
pub fn replace_secret(
    text: &str,
    finding: &Finding,
    replacement: &str,
) -> Option<(String, String)> {
    if finding.rule == "private_key" {
        return None;
    }
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let line = lines.get(finding.line.checked_sub(1)?)?.clone();
    let (re, group) = if finding.rule == "authorization.high_entropy" {
        (auth_re(), 1)
    } else {
        let r = rules().iter().find(|r| r.id == finding.rule)?;
        (&r.re, r.group)
    };
    for caps in re.captures_iter(&line) {
        let Some(m) = caps.get(group) else { continue };
        if line[..m.start()].chars().count() + 1 != finding.column {
            continue;
        }
        let secret = m.as_str().to_owned();
        lines[finding.line - 1] =
            format!("{}{}{}", &line[..m.start()], replacement, &line[m.end()..]);
        return Some((lines.join("\n"), secret));
    }
    None
}

/// Scan a directory tree (text files up to 2 MiB; `.git`, `target`, `node_modules` skipped).
///
/// Findings listed in `<root>/.rigel/scan-ignore` are dropped ([`add_ignore`]).
pub fn scan_dir(root: &Path) -> std::io::Result<Vec<Finding>> {
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    let ignored = load_ignore(root);
    if !ignored.is_empty() {
        out.retain(|f| !ignored.contains(&f.fingerprint()));
    }
    out.sort_by(|a, b| (&a.file, a.line, a.column).cmp(&(&b.file, b.line, b.column)));
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<Finding>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| SKIP_DIRS.contains(&n))
            {
                continue;
            }
            walk(root, &p, out)?;
        } else if ft.is_file() && e.metadata()?.len() <= MAX_FILE {
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue; // binary or not UTF-8
            };
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
            out.extend(scan_text(&rel, &text));
        }
    }
    Ok(())
}

#[cfg(test)]
mod mask_tests {
    use super::*;

    #[test]
    fn redact_text_masks_short_basic_pairs() {
        // base64("user:k3y!"): short and low-entropy, still a password.
        let t = r#"{"authorization":"Basic dXNlcjprM3kh"}"#;
        assert_eq!(redact_text(t), r#"{"authorization":"Basic [REDACTED]"}"#);
        // Not a user:password pair: an ordinary word stays.
        assert_eq!(redact_text("Basic challenge"), "Basic challenge");
        assert_eq!(redact_text("Basic YWJjZGVm"), "Basic YWJjZGVm");
    }

    const M: &str = "[REDACTED]";

    #[test]
    fn ordinary_words_after_scheme_names_stay() {
        for t in [
            "Basic challenge",
            "Digest challenge then Basic fallback",
            "token accepted",
            "auth token: token endpoint returned HTTP 401: invalid_client",
            "Bearer authentication required",
            "the token endpoint.",
            "authorization: denied for this user",
            "max_tokens: 5 and tokens=3",
            r#"{"token":"{{api_token}}", "password": "${PW}"}"#,
        ] {
            assert_eq!(mask_credentials(t, M), t, "{t}");
        }
    }

    #[test]
    fn real_credentials_are_masked() {
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{}.sig_9aZ", "eyJzdWIiOiIxIn0");
        let gh = format!("ghp_{}", "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5");
        for (t, secret) in [
            (
                "Authorization: Bearer abcdef123456".to_owned(),
                "abcdef123456",
            ),
            ("authorization=Bearer opaque".to_owned(), "opaque"),
            (
                "Authorization: Basic dXNlcjpwYXNz".to_owned(),
                "dXNlcjpwYXNz",
            ),
            ("sent Basic dXNlcjpwYXNz to it".to_owned(), "dXNlcjpwYXNz"),
            ("Authorization: sk9f8e7d6c5b".to_owned(), "sk9f8e7d6c5b"),
            (format!("sent Bearer {jwt}."), "eyJzdWIi"),
            (format!("token {gh}"), "aB3dE5fG"),
            ("Bearer tok12345".to_owned(), "tok12345"),
            ("Bearer AbCdEfGhIj".to_owned(), "AbCdEfGhIj"),
            ("?token=abc&x=1".to_owned(), "abc"),
            (
                r#"{"access_token": "opaque-value", "n": 1}"#.to_owned(),
                "opaque-value",
            ),
            (r#"{"token":"zz9"}"#.to_owned(), "zz9"),
            ("client_secret=hunter2 password: pw-1".to_owned(), "hunter2"),
        ] {
            let out = mask_credentials(&t, M);
            assert!(!out.contains(secret), "{t} -> {out}");
            assert!(out.contains(M), "{t} -> {out}");
        }
        // The scheme and trailing punctuation stay readable.
        assert_eq!(
            mask_credentials("Authorization: Bearer abc.def", M),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            mask_credentials(&format!("sent Bearer {jwt}."), M),
            "sent Bearer [REDACTED]."
        );
    }

    #[test]
    fn credential_shape() {
        assert!(looks_like_credential("basic", "dXNlcjpwYXNz"));
        assert!(!looks_like_credential("basic", "challenge"));
        assert!(!looks_like_credential("token", "endpoint"));
        assert!(!looks_like_credential("token", "accepted"));
        assert!(looks_like_credential(
            "bearer",
            "abcdefghijklmnopqrstuvwxyz"
        ));
        assert!(!looks_like_credential("bearer", "REDACTED"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_removes_whole_private_key_blocks() {
        let label = ["PRIVATE", "KEY"].join(" ");
        let pem = format!("-----BEGIN {label}-----\nMIIEpQIBAAKCAQEA7\n-----END {label}-----");
        let escaped = serde_json::json!({ "a": pem, "b": "kept" }).to_string();
        for text in [format!("before\n{pem}\nkept"), escaped] {
            let out = redact_text(&text);
            assert!(!out.contains("MIIE"), "{out}");
            assert!(out.contains("kept"), "{out}");
        }
        // Cut off before its end: everything after the BEGIN line goes.
        assert!(!redact_text(&pem[..45]).contains("MIIE"));
    }

    // Built at runtime so this source file does not itself trip secret scanners.
    fn aws() -> String {
        format!("AKIA{}", "QYLPMN5HHHFPZAM2")
    }
    fn ghp() -> String {
        format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6")
    }

    fn rules_of(text: &str) -> Vec<String> {
        scan_text("f", text).into_iter().map(|f| f.rule).collect()
    }

    #[test]
    fn detects_true_positives() {
        assert_eq!(
            rules_of(&format!("key = \"{}\"", aws())),
            ["aws.access_key_id"]
        );
        assert!(rules_of(&format!("token: {}", ghp())).contains(&"github.token".to_string()));
        assert!(
            rules_of(&format!(
                "x = xoxb-{}-{}",
                "123456789012", "abcdefABCDEF1234"
            ))
            .contains(&"slack.token".to_string())
        );
        let stripe = format!("k={}{}", "sk_live_", "4eC39HqLyjWDarjtT1zdp7dc");
        assert!(rules_of(&stripe).contains(&"stripe.live_key".to_string()));
        assert_eq!(
            rules_of("-----BEGIN RSA PRIVATE KEY-----\nMIIE\n"),
            ["private_key"]
        );
        let secret = format!(
            "aws_secret_access_key = {}",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYzR8vN3sT2q"
        );
        assert!(rules_of(&secret).contains(&"aws.secret_access_key".to_string()));
    }

    #[test]
    fn stripe_test_keys_are_low() {
        let f = scan_text(
            "f",
            &format!("{}{}", "sk_test_", "4eC39HqLyjWDarjtT1zdp7dc"),
        );
        assert_eq!(f[0].severity, Severity::Low);
    }

    #[test]
    fn signed_jwt_flagged_unsigned_not() {
        let h = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let hdr = h.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let pl = h.encode(r#"{"sub":"1234567890","name":"John Doe"}"#);
        let sig = "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(rules_of(&format!("x = {hdr}.{pl}.{sig}")), ["jwt"]);
        let none = h.encode(r#"{"alg":"none"}"#);
        assert!(rules_of(&format!("{none}.{pl}.{sig}")).is_empty());
    }

    #[test]
    fn authorization_header_high_entropy() {
        let v = "Bearer 7Hq2Zk9PxL4mT8vR3wYc6NbJ1sD5gFa0";
        let toml = format!("name = \"Authorization\"\nvalue = \"{v}\"\n");
        let f = scan_text("r.toml", &toml);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, "authorization.high_entropy");
        assert_eq!(f[0].line, 2);
        assert!(!f[0].redacted.contains("Zk9PxL4m"));
    }

    #[test]
    fn paging_cursors_are_not_credentials() {
        // The value that was refused in the field (a date and a counter, percent-encoded).
        for (k, v) in [
            ("continuationToken", "'2026-12-03%7C1'"),
            ("continuationToken", "2026-12-03%7C1"),
            ("nextPageToken", "20"),
            ("pageToken", "page2"),
            ("cursor", "1700000000"),
            ("next_cursor", "abc"),
            ("skipToken", "100"),
            ("$skiptoken", "500"),
        ] {
            assert!(is_paging_cursor(k, v), "{k}={v}");
        }
    }

    #[test]
    fn real_tokens_under_paging_names_still_flag() {
        for (k, v) in [
            ("continuationToken", "AbCdEfGh1234IjKlMnOp5678"),
            ("nextPageToken", "c2VjcmV0LXRva2VuLXZhbHVlLTEyMzQ1"),
            ("cursor", "ghp_aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
            ("pageToken", "x9Qm2LpZ7vRt4KwB8nYc"),
            ("skipToken", &"7".repeat(41)),
            ("pageToken", ""),
        ] {
            assert!(!is_paging_cursor(k, v), "{k}={v}");
        }
        // Not a paging name: never a cursor, whatever the value.
        for k in ["token", "access_token", "api_key", "session"] {
            assert!(!is_paging_cursor(k, "20"), "{k}");
        }
    }

    #[test]
    fn false_positives_are_ignored() {
        for t in [
            "Authorization: Bearer {{token}}",
            "Authorization: Bearer <your-token-here>",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
            "aws = AKIAXXXXXXXXXXXXXXXX",
            "key = AKIAIOSFODNN7EXAMPLE",
            "sk_live_xxxxxxxxxxxxxxxxxxxxxxxx",
            "see ghp_ prefix docs, ghp_short",
            "-----BEGIN PUBLIC KEY-----",
            "Bearer tokens are described in RFC 6750",
            "name = \"Content-Type\"\nvalue = \"application/json\"",
        ] {
            assert!(scan_text("f", t).is_empty(), "false positive on {t:?}");
        }
    }

    #[test]
    fn findings_never_contain_the_secret() {
        let t = format!("a = {}\nb = {}", aws(), ghp());
        for f in scan_text("f", &t) {
            let j = serde_json::to_string(&f).unwrap();
            assert!(!j.contains(&aws()) && !j.contains(&ghp()), "{j}");
        }
        let r = redact_text(&t);
        assert!(!r.contains(&aws()) && !r.contains(&ghp()));
        assert!(r.contains("[REDACTED]"));
    }

    #[test]
    fn directory_scan_reports_file_and_line() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::create_dir(d.path().join(".git")).unwrap();
        std::fs::write(
            d.path().join("sub/env.toml"),
            format!("\n\nk = \"{}\"\n", aws()),
        )
        .unwrap();
        std::fs::write(d.path().join(".git/x"), aws()).unwrap();
        let f = scan_dir(d.path()).unwrap();
        assert_eq!(f.len(), 1);
        assert!(f[0].file.ends_with("env.toml") && f[0].line == 3 && f[0].column == 6);
    }

    #[test]
    fn replace_secret_swaps_only_the_secret_and_ignore_hides_it() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("name = \"x\"\ntoken = \"{}\"\nnext = 1\n", ghp());
        std::fs::write(dir.path().join("a.toml"), &text).unwrap();
        let f = scan_dir(dir.path()).unwrap();
        assert_eq!(f.len(), 1);
        let (new, secret) = replace_secret(&text, &f[0], "{{TOKEN}}").unwrap();
        assert_eq!(secret, ghp());
        assert!(new.contains("token = \"{{TOKEN}}\"") && new.contains("next = 1"));
        assert!(scan_text("a.toml", &new).is_empty());
        add_ignore(dir.path(), &f[0]).unwrap();
        add_ignore(dir.path(), &f[0]).unwrap();
        assert!(scan_dir(dir.path()).unwrap().is_empty());
        assert_eq!(load_ignore(dir.path()).len(), 1);
    }

    #[test]
    fn base64_der_keys_and_bundles_are_found() {
        // Prefixes of real encodings (PKCS#12 from `openssl pkcs12 -export`, PKCS#8 RSA and
        // P-256 keys) padded with test bytes; never a usable key.
        let tail = "Q2xhdWRlVGVzdE9ubHlOb3RBUmVhbEtleUJ5dGVzMTIzNDU2Nzg5MGFiY2RlZg==";
        for prefix in [
            "MIIJ5wIBAzCCCZUGCSqGSIb3DQEHAaCCCYYEggmC",
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQ",
            "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg",
        ] {
            let line = format!("client_key = \"{prefix}{tail}\"");
            let f = scan_text("a.req.toml", &line);
            assert_eq!(f.len(), 1, "{prefix}");
            assert_eq!(f[0].rule, "private_key.der_base64");
            assert!(!f[0].redacted.contains(prefix), "{}", f[0].redacted);
        }
        // A certificate or public key is not a secret.
        assert!(
            rules_of("MIIDazCCAlOgAwIBAgIUQ2xhdWRlVGVzdE9ubHlOb3RBUmVhbEtleUJ5dGVz").is_empty()
        );
        assert!(
            rules_of("MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEQ2xhdWRlVGVzdE9ubHlOb3RB").is_empty()
        );
    }

    #[test]
    fn private_key_headers_are_not_auto_replaced() {
        let t = "-----BEGIN RSA PRIVATE KEY-----\nabc\n";
        let f = scan_text("k", t);
        assert!(replace_secret(t, &f[0], "x").is_none());
    }
}
