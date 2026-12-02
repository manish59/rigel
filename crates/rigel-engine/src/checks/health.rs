//! HTTP health check built on the shared [`HttpClient`].

use std::time::Duration;

use rigel_model::RequestSettings;
use serde::Serialize;

use crate::http::{HttpClient, PreparedBody, PreparedRequest};

/// What a healthy response looks like.
#[derive(Debug, Clone, Default)]
pub struct HealthExpect {
    /// Accepted status codes; empty means any 2xx.
    pub status: Vec<u16>,
    /// Fail when the response took longer than this many milliseconds.
    pub max_ms: Option<u64>,
    /// Fail unless the body contains this text.
    pub body_contains: Option<String>,
    /// Request timeout (default 10 s).
    pub timeout: Option<Duration>,
}

/// Result of an HTTP health check.
#[derive(Debug, Clone, Serialize)]
pub struct HealthResult {
    /// URL checked.
    pub url: String,
    /// Status code, when a response arrived.
    pub status: Option<u16>,
    /// Total time in milliseconds.
    pub time_ms: u64,
    /// True when every expectation held.
    pub ok: bool,
    /// One line per failed expectation.
    pub failures: Vec<String>,
}

/// GET `url` and compare the response to `expect`.
pub async fn http_health(
    http: &HttpClient,
    url: &str,
    expect: &HealthExpect,
    guard: Option<&std::sync::Arc<dyn crate::single::SendGuard>>,
) -> HealthResult {
    let mut out = HealthResult {
        url: url.to_owned(),
        status: None,
        time_ms: 0,
        ok: false,
        failures: vec![],
    };
    let req = PreparedRequest {
        method: "GET".into(),
        url: url.to_owned(),
        headers: vec![],
        body: PreparedBody::None,
    };
    let settings = RequestSettings {
        timeout_ms: Some(
            expect
                .timeout
                .unwrap_or(Duration::from_secs(10))
                .as_millis() as u64,
        ),
        ..Default::default()
    };
    let res = http
        .send_hooked(&req, &settings, &|m, u, _| match guard {
            Some(g) => g.check(m, u),
            None => Ok(()),
        })
        .await;
    match res {
        Err(e) => out.failures.push(format!("request failed: {e}")),
        Ok(r) => {
            out.status = Some(r.status);
            out.time_ms = r.timing.total_ms;
            let status_ok = if expect.status.is_empty() {
                (200..300).contains(&r.status)
            } else {
                expect.status.contains(&r.status)
            };
            if !status_ok {
                out.failures.push(format!(
                    "status {} not in {}",
                    r.status,
                    if expect.status.is_empty() {
                        "2xx".to_owned()
                    } else {
                        format!("{:?}", expect.status)
                    }
                ));
            }
            if let Some(max) = expect.max_ms
                && r.timing.total_ms > max
            {
                out.failures.push(format!(
                    "response took {} ms (max {max} ms)",
                    r.timing.total_ms
                ));
            }
            if let Some(needle) = &expect.body_contains
                && !String::from_utf8_lossy(&r.body).contains(needle.as_str())
            {
                out.failures
                    .push(format!("body does not contain {needle:?}"));
            }
        }
    }
    out.ok = out.failures.is_empty();
    out
}
