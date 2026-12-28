//! Stored responses of a run: `responses.ndjson.zst` in the record directory.
//!
//! One JSON line per executed request (status, headers, body), zstd-compressed
//! as it streams. Bodies are capped per request ([`DEFAULT_REQUEST_CAP`]) and
//! per run ([`DEFAULT_RUN_CAP`]); binary bodies keep only a hash and size.
//! Secret values are masked before anything reaches disk: the run's known
//! secrets (raw, JSON-escaped and percent-encoded), credential-bearing headers
//! and whatever `rigel-secretscan` detects.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::http::HttpResponse;
use crate::runner::RequestResult;

/// File name of the stored responses inside a record.
pub const RESPONSES_FILE: &str = "responses.ndjson.zst";
/// Per-collection settings file inside `.rigel/runs/`.
pub const SETTINGS_FILE: &str = "responses.json";
/// Default cap on one stored body (1 MiB).
pub const DEFAULT_REQUEST_CAP: usize = 1024 * 1024;
/// Default cap on all bodies of one run (50 MiB).
pub const DEFAULT_RUN_CAP: u64 = 50 * 1024 * 1024;
/// Secrets shorter than this are not masked (they would shred every body).
pub(crate) const MIN_SECRET_LEN: usize = 4;
/// zstd level: fast, still a good ratio for JSON.
const ZSTD_LEVEL: i32 = 3;

/// Which responses a run keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseMode {
    /// Keep none (no `responses.ndjson.zst`).
    Off,
    /// Keep headers and bodies of failing requests only (status of all).
    Failures,
    /// Keep every response.
    #[default]
    All,
}

impl ResponseMode {
    /// Parse `off`, `failures` or `all`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "failures" | "failed" => Some(Self::Failures),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    /// `off`, `failures` or `all`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Failures => "failures",
            Self::All => "all",
        }
    }
}

/// How responses are stored (per collection, `.rigel/runs/responses.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponseSettings {
    /// Which responses to keep.
    pub mode: ResponseMode,
    /// Largest body kept per request, in bytes; longer bodies are truncated.
    pub request_cap: usize,
    /// Body bytes kept per run; later bodies keep only a hash and size.
    pub run_cap: u64,
}

impl Default for ResponseSettings {
    fn default() -> Self {
        Self {
            mode: ResponseMode::All,
            request_cap: DEFAULT_REQUEST_CAP,
            run_cap: DEFAULT_RUN_CAP,
        }
    }
}

/// Response settings of the collection at `root` (defaults when unset).
pub fn load_settings(root: &Path) -> ResponseSettings {
    std::fs::read_to_string(super::runs_dir(root).join(SETTINGS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Persist the response settings of the collection at `root`.
pub fn save_settings(root: &Path, s: ResponseSettings) -> std::io::Result<()> {
    super::ensure_ignored(root)?;
    std::fs::create_dir_all(super::runs_dir(root))?;
    std::fs::write(
        super::runs_dir(root).join(SETTINGS_FILE),
        serde_json::to_vec_pretty(&s).map_err(std::io::Error::other)?,
    )
}

/// One request's response as stored in a record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredResponse {
    /// Request path in the collection.
    pub path: String,
    /// Iteration (0-based).
    #[serde(default)]
    pub iteration: u32,
    /// How many times this request already ran in this iteration
    /// (`setNextRequest` loops); 0 for the first.
    #[serde(default)]
    pub occurrence: u32,
    /// HTTP method.
    #[serde(default)]
    pub method: String,
    /// Status code; `None` when no response arrived.
    #[serde(default)]
    pub status: Option<u16>,
    /// Status text.
    #[serde(default)]
    pub status_text: String,
    /// Response time in milliseconds.
    #[serde(default)]
    pub time_ms: u64,
    /// The request failed (error or failed assertion).
    #[serde(default)]
    pub failed: bool,
    /// Headers and body were kept (false in `failures` mode for passing requests).
    #[serde(default)]
    pub stored: bool,
    /// Response headers, credentials masked.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Body size on the wire, in bytes.
    #[serde(default)]
    pub size: u64,
    /// SHA-256 (hex) of the body as received.
    #[serde(default)]
    pub hash: Option<String>,
    /// Body text, secrets masked; `None` for binary or omitted bodies.
    #[serde(default)]
    pub body: Option<String>,
    /// The body is not text.
    #[serde(default)]
    pub binary: bool,
    /// The body was cut at the per-request cap.
    #[serde(default)]
    pub truncated: bool,
    /// The run cap was reached: only hash and size were kept.
    #[serde(default)]
    pub omitted: bool,
}

/// Identity of one execution of a request within a run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct RequestKey {
    /// Request path.
    pub path: String,
    /// Iteration (0-based).
    pub iteration: u32,
    /// Occurrence within the iteration (0-based).
    pub occurrence: u32,
}

impl RequestKey {
    /// `path`, plus `[iteration n]` and `#n` when not the first.
    pub fn label(&self) -> String {
        let mut s = self.path.clone();
        if self.iteration > 0 {
            s.push_str(&format!(" [iteration {}]", self.iteration + 1));
        }
        if self.occurrence > 0 {
            s.push_str(&format!(" #{}", self.occurrence + 1));
        }
        s
    }
}

impl StoredResponse {
    /// Key matching this execution across runs.
    pub fn key(&self) -> RequestKey {
        RequestKey {
            path: self.path.clone(),
            iteration: self.iteration,
            occurrence: self.occurrence,
        }
    }

    /// Value of the first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body parsed as JSON, when it is complete JSON.
    pub fn json(&self) -> Option<serde_json::Value> {
        if self.truncated {
            return None;
        }
        let b = self.body.as_deref()?.trim_start();
        if !(b.starts_with('{') || b.starts_with('[')) {
            return None;
        }
        serde_json::from_str(b).ok()
    }
}

/// Receives each executed request's final response during a run.
pub trait ResponseSink: Send + Sync + fmt::Debug {
    /// Record `response` (`None` when the request got no response) of the
    /// finished `result`; `secrets` are the secret values known so far.
    fn record(&self, result: &RequestResult, response: Option<&HttpResponse>, secrets: &[String]);
}

/// Mask `secrets` (in every encoded form, see [`secret_forms`]) and detected
/// credentials in `text`.
pub fn mask_text(text: &str, secrets: &[String]) -> String {
    let mut out: Option<String> = None;
    for s in secrets.iter().filter(|s| s.len() >= MIN_SECRET_LEN) {
        for form in secret_forms(s) {
            let cur = out.as_deref().unwrap_or(text);
            if let Some(m) = super::replace_secret(cur, &form) {
                out = Some(m);
            }
        }
    }
    rigel_secretscan::redact_text(out.as_deref().unwrap_or(text))
}

/// Forms a secret can take in a body or header: raw, JSON-escaped,
/// percent-encoded (strict, form, query, path), HTML-escaped... The one
/// list every masker shares ([`rigel_secretscan::secret_forms`]).
pub fn secret_forms(s: &str) -> Vec<String> {
    rigel_secretscan::secret_forms(s)
}

/// Headers whose whole value is a credential.
pub(crate) const CREDENTIAL_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-amz-security-token",
    "x-csrf-token",
    "x-xsrf-token",
];

/// Mask one response header for storage.
pub fn mask_header(name: &str, value: &str, secrets: &[String]) -> String {
    let lower = name.to_ascii_lowercase();
    if CREDENTIAL_HEADERS.contains(&lower.as_str()) {
        return "***".to_owned();
    }
    if lower == "set-cookie" {
        // Keep the cookie name and attributes, never the value.
        let (pair, attrs) = value.split_once(';').unwrap_or((value, ""));
        let name = pair.split_once('=').map_or(pair, |(n, _)| n).trim();
        let attrs = if attrs.is_empty() {
            String::new()
        } else {
            format!(";{}", mask_text(attrs, secrets))
        };
        return format!("{name}=***{attrs}");
    }
    mask_text(value, secrets)
}

fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Body text up to `cap` bytes, or `None` when the body is not text.
fn text_prefix(body: &[u8], cap: usize) -> Option<(&str, bool)> {
    let truncated = body.len() > cap;
    let head = &body[..body.len().min(cap)];
    let text = match std::str::from_utf8(head) {
        Ok(t) => t,
        // Cut in the middle of a character at the cap: drop the partial one.
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    if text.contains('\0') {
        return None;
    }
    Some((text, truncated))
}

struct State {
    enc: Option<zstd::stream::write::Encoder<'static, BufWriter<std::fs::File>>>,
    total: u64,
    occurrences: HashMap<(u32, String), u32>,
    /// Every secret value used for masking so far.
    used: BTreeSet<String>,
    written: usize,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("open", &self.enc.is_some())
            .field("total", &self.total)
            .field("written", &self.written)
            .finish_non_exhaustive()
    }
}

/// Streams a run's responses to `responses.ndjson.zst`.
pub struct ResponseStore {
    path: PathBuf,
    settings: ResponseSettings,
    base_secrets: Vec<String>,
    state: Mutex<State>,
}

impl fmt::Debug for ResponseStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the secrets.
        f.debug_struct("ResponseStore")
            .field("path", &self.path)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl ResponseStore {
    /// Create the file in the record directory `dir`.
    pub fn create(
        dir: &Path,
        settings: ResponseSettings,
        secrets: Vec<String>,
    ) -> std::io::Result<Self> {
        let path = dir.join(RESPONSES_FILE);
        let file = BufWriter::new(std::fs::File::create(&path)?);
        let enc = zstd::stream::write::Encoder::new(file, ZSTD_LEVEL)?;
        Ok(Self {
            path,
            settings,
            base_secrets: secrets,
            state: Mutex::new(State {
                enc: Some(enc),
                total: 0,
                occurrences: HashMap::new(),
                used: BTreeSet::new(),
                written: 0,
            }),
        })
    }

    /// Build the stored form of one response (masking happens here).
    fn entry(
        &self,
        result: &RequestResult,
        response: Option<&HttpResponse>,
        secrets: &[String],
        budget: u64,
    ) -> StoredResponse {
        let failed = result.failed();
        let keep = match self.settings.mode {
            ResponseMode::Off => false,
            ResponseMode::Failures => failed,
            ResponseMode::All => true,
        };
        let mut e = StoredResponse {
            path: result.path.clone(),
            iteration: result.iteration,
            occurrence: 0,
            method: result.method.clone(),
            status: response.map(|r| r.status).or(result.status),
            status_text: mask_text(&result.status_text, secrets),
            time_ms: result.time_ms,
            failed,
            stored: keep && response.is_some(),
            ..StoredResponse::default()
        };
        let Some(resp) = response.filter(|_| keep) else {
            return e;
        };
        e.headers = resp
            .headers
            .iter()
            .map(|h| (h.key.clone(), mask_header(&h.key, &h.value, secrets)))
            .collect();
        e.size = resp.body.len() as u64;
        e.hash = Some(sha256_hex(&resp.body));
        match text_prefix(&resp.body, self.settings.request_cap) {
            None => e.binary = true,
            Some((text, truncated)) => {
                if text.len() as u64 > budget {
                    e.omitted = true;
                } else {
                    e.truncated = truncated;
                    e.body = Some(mask_text(text, secrets));
                }
            }
        }
        e
    }

    /// Close the file. Returns the secret values used for masking so far.
    pub fn finish(&self) -> std::io::Result<BTreeSet<String>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = st.enc.take() {
            let mut w = enc.finish()?;
            w.flush()?;
        }
        Ok(std::mem::take(&mut st.used))
    }

    /// Requests recorded so far.
    pub fn len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).written
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Path of the file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ResponseSink for ResponseStore {
    fn record(&self, result: &RequestResult, response: Option<&HttpResponse>, secrets: &[String]) {
        if result.skipped {
            return;
        }
        let mut all: Vec<String> = Vec::with_capacity(self.base_secrets.len() + secrets.len());
        all.extend(self.base_secrets.iter().cloned());
        all.extend(secrets.iter().cloned());
        all.sort_unstable();
        all.dedup();
        let budget = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.enc.is_none() {
                return;
            }
            self.settings.run_cap.saturating_sub(st.total)
        };
        // Mask and serialize outside the lock: parallel folders record concurrently.
        let mut e = self.entry(result, response, &all, budget);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = st
            .occurrences
            .entry((e.iteration, e.path.clone()))
            .or_insert(0);
        e.occurrence = *n;
        *n += 1;
        st.total += e.body.as_ref().map_or(0, |b| b.len() as u64);
        st.used.extend(all);
        let ok = match st.enc.as_mut() {
            Some(enc) => {
                serde_json::to_writer(&mut *enc, &e).is_ok() && enc.write_all(b"\n").is_ok()
            }
            None => return,
        };
        if ok {
            st.written += 1;
        } else {
            // Disk trouble: stop recording, keep the run going.
            st.enc = None;
        }
    }
}

/// Path of a record's stored responses.
pub fn responses_path(root: &Path, id: &str) -> PathBuf {
    super::runs_dir(root).join(id).join(RESPONSES_FILE)
}

/// Whether a record kept responses.
pub fn has_responses(root: &Path, id: &str) -> bool {
    responses_path(root, id).is_file()
}

fn read_file(path: &Path) -> std::io::Result<Vec<StoredResponse>> {
    let file = std::fs::File::open(path)?;
    let dec = zstd::stream::read::Decoder::new(file)?;
    let mut out = Vec::new();
    for line in BufReader::new(dec).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line).map_err(std::io::Error::other)?);
    }
    Ok(out)
}

/// Load every stored response of record `id`, in execution order.
pub fn load_responses(root: &Path, id: &str) -> std::io::Result<Vec<StoredResponse>> {
    super::check_id(id)?;
    read_file(&responses_path(root, id))
}

/// Stream the stored responses of record `id` to `each` (until it returns
/// `false`), decompressing at most `budget` bytes; what was read is taken off
/// `budget`. `Ok(false)` when the budget cut the file short.
pub(crate) fn scan_responses(
    root: &Path,
    id: &str,
    budget: &mut u64,
    mut each: impl FnMut(StoredResponse) -> bool,
) -> std::io::Result<bool> {
    super::check_id(id)?;
    let file = std::fs::File::open(responses_path(root, id))?;
    let dec = zstd::stream::read::Decoder::new(file)?;
    // One byte over the budget tells "ends here" from "cut here".
    let mut reader = BufReader::new(dec.take(budget.saturating_add(1)));
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)? as u64;
        if n == 0 {
            return Ok(true);
        }
        if n > *budget {
            *budget = 0;
            return Ok(false);
        }
        *budget -= n;
        if line.trim_ascii().is_empty() {
            continue;
        }
        let response = serde_json::from_slice(&line).map_err(std::io::Error::other)?;
        if !each(response) {
            return Ok(true);
        }
    }
}

/// Load the stored response of one request execution of record `id`.
pub fn load_response(
    root: &Path,
    id: &str,
    key: &RequestKey,
) -> std::io::Result<Option<StoredResponse>> {
    Ok(load_responses(root, id)?.into_iter().find(|r| {
        r.path == key.path && r.iteration == key.iteration && r.occurrence == key.occurrence
    }))
}

/// Re-mask a finished file with `secrets` (values learned after the
/// responses were written). Writes a new file and renames it over the old.
pub(crate) fn remask(path: &Path, secrets: &[String]) -> std::io::Result<()> {
    let entries = read_file(path)?;
    let tmp = path.with_extension("zst.tmp");
    let result = (|| {
        let file = BufWriter::new(std::fs::File::create(&tmp)?);
        let mut enc = zstd::stream::write::Encoder::new(file, ZSTD_LEVEL)?;
        for mut e in entries {
            e.status_text = mask_text(&e.status_text, secrets);
            for (k, v) in &mut e.headers {
                *v = mask_header(k, v, secrets);
            }
            if let Some(b) = e.body.as_mut() {
                *b = mask_text(b, secrets);
            }
            serde_json::to_writer(&mut enc, &e).map_err(std::io::Error::other)?;
            enc.write_all(b"\n")?;
        }
        enc.finish()?.flush()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secret_forms_and_detected_credentials() {
        let secrets = vec!["s3cr\"et/val".to_owned(), "ab".to_owned()];
        let body = r#"{"a":"s3cr\"et/val","b":"s3cr%22et%2Fval","c":"ab","d":"s3cr\"et/val"}"#;
        let out = mask_text(body, &secrets);
        assert!(!out.contains("s3cr"), "{out}");
        // Short secrets are left alone.
        assert!(out.contains("\"ab\""));
        let gh = "token ghp_0123456789abcdefghijABCDEFGHIJ012345";
        assert!(!mask_text(gh, &[]).contains("ghp_0123456789"));
        assert_eq!(mask_header("Authorization", "Bearer x", &[]), "***");
        assert_eq!(
            mask_header("Set-Cookie", "sid=abc123; Path=/; HttpOnly", &[]),
            "sid=***; Path=/; HttpOnly"
        );
    }

    #[test]
    fn text_detection_and_caps() {
        assert_eq!(text_prefix(b"hello", 10), Some(("hello", false)));
        assert_eq!(text_prefix(b"hello", 3), Some(("hel", true)));
        // A cut inside a multibyte character drops the partial character.
        assert_eq!(text_prefix("aé".as_bytes(), 2), Some(("a", true)));
        assert_eq!(text_prefix(&[0xff, 0xfe, 0x00], 10), None);
        assert_eq!(text_prefix(b"a\0b", 10), None);
        assert_eq!(
            ResponseMode::parse("Failures"),
            Some(ResponseMode::Failures)
        );
        assert_eq!(ResponseMode::parse("x"), None);
    }
}
