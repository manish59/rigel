//! Secret providers. Each fetches one secret as text; none ever puts a value in an error.

pub mod aws;
pub mod azure;
pub mod gcp;
pub mod local;
pub mod vault;

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::reference::RefError;

/// Shared per-call context: the HTTP client and the (injectable) clock.
pub(crate) struct Ctx<'a> {
    pub http: &'a reqwest::Client,
    pub now: fn() -> SystemTime,
}

impl Ctx<'_> {
    pub fn now_secs(&self) -> u64 {
        (self.now)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// An access token and the unix time it stops being usable.
#[derive(Default)]
pub(crate) struct TokenSlot(Mutex<Option<(String, u64)>>);

impl TokenSlot {
    /// The cached token if it is valid for at least another minute.
    pub fn get(&self, now: u64) -> Option<String> {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref()
            .filter(|(_, exp)| *exp > now + 60)
            .map(|(t, _)| t.clone())
    }

    pub fn put(&self, token: String, expires_at: u64) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((token, expires_at));
    }
}

/// Error for a failed HTTP call: status and an optional provider error code, never the body.
pub(crate) fn http_err(provider: &str, what: &str, status: u16, code: Option<&str>) -> RefError {
    let hint = match status {
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not found",
        429 => "rate limited",
        500..=599 => "provider error",
        _ => "request failed",
    };
    let safe = |c: &&str| {
        c.len() < 80
            && c.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
    };
    match code.filter(safe) {
        Some(c) => RefError::new(format!("{provider} {what}: HTTP {status} {hint} ({c})")),
        None => RefError::new(format!("{provider} {what}: HTTP {status} {hint}")),
    }
}

/// Transport failure without the URL's query or any credential.
pub(crate) fn net_err(provider: &str, what: &str, e: &reqwest::Error) -> RefError {
    let why = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else {
        "request error"
    };
    RefError::new(format!("{provider} {what}: {why}"))
}

/// POST `pairs` as `application/x-www-form-urlencoded` (reqwest's `form` feature is off).
pub(crate) fn post_form(
    http: &reqwest::Client,
    url: &str,
    pairs: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    http.post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
}

/// Parse a JSON response body, or fail without echoing it.
pub(crate) fn json_body(
    provider: &str,
    what: &str,
    bytes: &[u8],
) -> Result<serde_json::Value, RefError> {
    serde_json::from_slice(bytes)
        .map_err(|_| RefError::new(format!("{provider} {what}: response is not JSON")))
}
