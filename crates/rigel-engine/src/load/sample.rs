//! Failure samples for load-test debugging: for the first few failures of every
//! distinct error, the response (status, headers, body cut to a size cap) and the
//! script output, so "500 × 9,812" comes with something to read.
//!
//! Sampling is decided per error key by a shared [`FailureSampling`] gate: a passing
//! request never takes the lock and never copies its body, and every error kind is
//! sampled at most [`FailureSampling::per_key`] times over the whole run.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::http::HttpResponse;
use crate::netlog::mask::Masker;
use crate::runner::RequestResult;
use rigel_script::TestStatus;

/// Full examples kept per distinct error.
pub const EXAMPLES_PER_ERROR: usize = 5;
/// Response body bytes kept per example.
pub const BODY_CAP: usize = 16 * 1024;
/// Script console lines kept per example.
pub const CONSOLE_CAP: usize = 50;
/// Distinct error keys the gate tracks; later kinds are not sampled.
const MAX_KEYS: usize = 64;
/// Mask used for secrets in samples.
const MASK: &str = "••••";

/// The response of one failed request, secrets masked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailureSample {
    /// Response headers (`name`, `value`).
    pub headers: Vec<(String, String)>,
    /// Response body as text (lossy UTF-8), cut to the cap.
    pub body: String,
    /// The body's full size in bytes.
    pub body_size: u64,
    /// The body was cut.
    pub truncated: bool,
    /// Script console lines (`level: message`), errors and tracebacks included.
    pub console: Vec<String>,
}

impl FailureSample {
    /// Build a sample from the response (if any) and the result's console, masking
    /// known `secrets` and credential headers.
    pub fn of(
        result: &RequestResult,
        response: Option<&HttpResponse>,
        cap: usize,
        secrets: &[String],
    ) -> Self {
        let m = Masker::new(secrets, MASK);
        let mut s = FailureSample {
            console: result
                .console
                .iter()
                .take(CONSOLE_CAP)
                .map(|c| m.text(&format!("{}: {}", c.level, c.message)))
                .collect(),
            ..Default::default()
        };
        if let Some(r) = response {
            s.headers = r
                .headers
                .iter()
                .map(|h| (h.key.clone(), m.header(&h.key, &h.value)))
                .collect();
            s.body_size = r.body.len() as u64;
            let mut end = r.body.len().min(cap);
            // Cut on a character boundary.
            while end > 0 && end < r.body.len() && (r.body[end] & 0xC0) == 0x80 {
                end -= 1;
            }
            s.truncated = end < r.body.len();
            s.body = m.text(&String::from_utf8_lossy(&r.body[..end]));
        }
        s
    }
}

/// What failed in `r`, as a short grouping key (`None` when it passed): the first line
/// of the error, `401 Unauthorized`, or `Test failed: name`.
pub fn failure_key(r: &RequestResult) -> Option<String> {
    if let Some(e) = &r.error {
        let line = e.lines().next().unwrap_or_default();
        return Some(match line.char_indices().nth(160) {
            Some((i, _)) => format!("{}…", &line[..i]),
            None => line.to_owned(),
        });
    }
    if let Some(s) = r.status.filter(|s| *s >= 400) {
        return Some(format!("{s} {}", r.status_text).trim_end().to_owned());
    }
    r.tests
        .iter()
        .find(|t| t.status == TestStatus::Failed)
        .map(|t| format!("Test failed: {}", t.name))
}

/// The shared gate: which failures get a full sample.
#[derive(Debug)]
pub struct FailureSampling {
    /// Samples per error key.
    pub per_key: usize,
    /// Body bytes per sample.
    pub body_cap: usize,
    taken: Mutex<HashMap<String, usize>>,
}

impl Default for FailureSampling {
    fn default() -> Self {
        Self::new(EXAMPLES_PER_ERROR, BODY_CAP)
    }
}

impl FailureSampling {
    /// A gate keeping `per_key` samples of every error, bodies cut at `body_cap` bytes.
    pub fn new(per_key: usize, body_cap: usize) -> Self {
        Self {
            per_key,
            body_cap,
            taken: Mutex::new(HashMap::new()),
        }
    }

    /// True (and counted) when the next failure with `key` should be sampled.
    pub fn take(&self, key: &str) -> bool {
        let Ok(mut t) = self.taken.lock() else {
            return false;
        };
        if let Some(n) = t.get_mut(key) {
            if *n >= self.per_key {
                return false;
            }
            *n += 1;
            return true;
        }
        if t.len() >= MAX_KEYS || self.per_key == 0 {
            return false;
        }
        t.insert(key.to_owned(), 1);
        true
    }

    /// Attach a sample to `result` when it failed and its error still wants one.
    /// Passing requests return before any lock or copy.
    pub fn sample(
        &self,
        result: &mut RequestResult,
        response: Option<&HttpResponse>,
        secrets: impl FnOnce() -> Vec<String>,
    ) {
        let Some(key) = failure_key(result) else {
            return;
        };
        if self.take(&key) {
            let s = FailureSample::of(result, response, self.body_cap, &secrets());
            result.failure = Some(Arc::new(s));
        }
    }
}

/// Serde for `Option<Arc<FailureSample>>` (the workspace's serde has no `rc` feature).
pub(crate) mod arc_opt {
    use super::*;

    /// Serialize the sample, if any.
    pub fn serialize<S: Serializer>(
        v: &Option<Arc<FailureSample>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        v.as_deref().serialize(s)
    }

    /// Deserialize the sample, if any.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Arc<FailureSample>>, D::Error> {
        Ok(Option::<FailureSample>::deserialize(d)?.map(Arc::new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Timing;
    use rigel_script::Header;

    fn header(k: &str, v: &str) -> Header {
        Header {
            key: k.into(),
            value: v.into(),
        }
    }

    fn response(status: u16, body: &[u8]) -> HttpResponse {
        HttpResponse {
            status,
            status_text: "Internal Server Error".into(),
            http_version: "HTTP/1.1".into(),
            final_url: "http://x/".into(),
            headers: vec![
                header("Content-Type", "application/json"),
                header("Set-Cookie", "sid=abc123; Path=/"),
            ],
            body: bytes::Bytes::copy_from_slice(body),
            spool: None,
            request: None,
            timing: Timing::default(),
        }
    }

    fn result(status: u16) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: "/orders".into(),
            name: "Create order".into(),
            folders: vec![],
            method: "POST".into(),
            url: "http://x/orders".into(),
            status: Some(status),
            status_text: "Internal Server Error".into(),
            time_ms: 1,
            time_us: 1000,
            size: 10,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            published: Default::default(),
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    #[test]
    fn gate_samples_n_per_key_and_skips_passes() {
        let g = FailureSampling::new(2, 8);
        let resp = response(500, b"{\"error\":\"db down\",\"token\":\"x\"}");
        let mut taken = 0;
        for _ in 0..5 {
            let mut r = result(500);
            g.sample(&mut r, Some(&resp), Vec::new);
            taken += usize::from(r.failure.is_some());
        }
        assert_eq!(taken, 2);
        let mut ok = result(200);
        g.sample(&mut ok, Some(&resp), || {
            panic!("a pass never asks for secrets")
        });
        assert!(ok.failure.is_none());
    }

    #[test]
    fn sample_cuts_the_body_and_masks_secrets() {
        let resp = response(500, "{\"msg\":\"héllo s3cr3t-value\"}".as_bytes());
        let mut r = result(500);
        r.console.push(rigel_script::ConsoleLine {
            level: "error".into(),
            message: "Traceback (most recent call last):\n  KeyError: 'id'".into(),
            source: None,
        });
        let s = FailureSample::of(&r, Some(&resp), 12, &["s3cr3t-value".into()]);
        assert!(s.truncated);
        assert_eq!(s.body_size, resp.body.len() as u64);
        assert!(s.body.len() <= 12 && s.body.starts_with("{\"msg\":\"h"));
        assert!(
            s.headers
                .iter()
                .any(|(k, v)| k == "Set-Cookie" && !v.contains("abc123"))
        );
        assert!(s.console[0].contains("KeyError"));
        let full = FailureSample::of(&r, Some(&resp), BODY_CAP, &["s3cr3t-value".into()]);
        assert!(!full.truncated);
        assert!(!full.body.contains("s3cr3t-value"), "{}", full.body);
    }
}
