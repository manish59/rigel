//! Record mode: run a collection once against the real API and keep each
//! response as a saved example, so the mock can serve it offline.
//!
//! The run is an ordinary [`Runner`] run (environment, auth, scripts all
//! apply); a tap on [`RunOptions::contract`] copies each exchange as it goes
//! over the wire. Recorded examples never hold credentials:
//!
//! - `Authorization`, `Proxy-Authorization`, `Cookie` and `Set-Cookie` are dropped,
//!   and so are volatile headers (`Date`, request ids) that would replay stale values;
//!   other credential-looking headers (`*token*`, `*secret*`, `*api-key*`,
//!   `*session*`, `*auth*`) keep their name with the value `[REDACTED]`;
//! - values of secret variables and of credential headers seen on the wire are
//!   masked wherever they appear in bodies and header values;
//! - whatever the secret scanner flags is replaced with `[REDACTED]`.
//!
//! Re-recording replaces the previous `Recorded …` examples of a request.

use std::sync::{Arc, Mutex};

use rigel_engine::contract::{ContractChecker, ContractReport, Exchange};
use rigel_engine::single::RunRuntime;
use rigel_engine::{RunOptions, RunSummary, Runner};
use rigel_model::{Collection, Example, Item, KeyValue, Request, RequestSnapshot};
use rigel_script::Header;

/// Name prefix of recorded examples.
pub const RECORDED_PREFIX: &str = "Recorded";
/// What masked values are replaced with.
pub const REDACTED: &str = "[REDACTED]";

/// One recorded response, ready to be stored on its request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// Path of the request file (`RequestItem::path`).
    pub path: String,
    /// Request name, for display.
    pub request: String,
    /// The example to save (already redacted).
    pub example: Example,
}

/// The result of [`record`].
#[derive(Debug)]
pub struct RecordOutcome {
    /// The run, as the runner reported it.
    pub summary: RunSummary,
    /// One entry per request that got a response (the last one when it ran twice).
    pub recorded: Vec<Recorded>,
    /// Requests that were not recorded, and why.
    pub warnings: Vec<String>,
}

#[derive(Debug)]
struct Captured {
    status: u16,
    headers: Vec<Header>,
    body: Vec<u8>,
}

/// Copies each exchange; forwards to the caller's own checker, if any.
#[derive(Debug, Default)]
struct Tap {
    seen: Mutex<Vec<Captured>>,
    inner: Option<Arc<dyn ContractChecker>>,
}

impl ContractChecker for Tap {
    fn check(&self, ex: &Exchange<'_>) -> Option<ContractReport> {
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(Captured {
                status: ex.status,
                headers: ex.response_headers.to_vec(),
                body: ex.response_body.to_vec(),
            });
        }
        self.inner.as_ref().and_then(|c| c.check(ex))
    }
}

/// Run `collection` with `opts` and capture every response as an example.
///
/// Requests run one at a time (`parallel` is forced off) so each response maps
/// to its request. `collection` should come from `fs::load_collection` so the
/// request paths are set; [`apply`] matches on them.
pub async fn record(runner: &Runner, collection: &Collection, opts: RunOptions) -> RecordOutcome {
    let tap = Arc::new(Tap {
        seen: Mutex::default(),
        inner: opts.contract.clone(),
    });
    let opts = RunOptions {
        contract: Some(tap.clone()),
        parallel: 0,
        parallel_all: false,
        ..opts
    };
    let mut pending: Vec<(String, String, Captured)> = Vec::new();
    let mut warnings = Vec::new();
    let (summary, runtime) = runner
        .run_full(collection, &opts, |r| {
            let last = tap.seen.lock().ok().and_then(|mut s| {
                let last = s.pop();
                s.clear();
                last
            });
            match last {
                Some(c) => {
                    pending.retain(|(p, _, _)| *p != r.path);
                    pending.push((r.path.clone(), r.name.clone(), c));
                }
                None if r.skipped => {}
                None => warnings.push(format!(
                    "{}: no response recorded{}",
                    r.name,
                    r.error
                        .as_deref()
                        .map(|e| format!(" ({e})"))
                        .unwrap_or_default()
                )),
            }
        })
        .await;
    let masks = masks(&runtime);
    let templates = requests_by_path(collection);
    let recorded = pending
        .into_iter()
        .map(|(path, request, c)| {
            let template = templates.iter().find(|(p, _)| *p == path).map(|x| x.1);
            let (example, warn) = to_example(c, template, &masks);
            if let Some(w) = warn {
                warnings.push(format!("{request}: {w}"));
            }
            Recorded {
                path,
                request,
                example,
            }
        })
        .collect();
    RecordOutcome {
        summary,
        recorded,
        warnings,
    }
}

/// Store `recorded` on the requests of `collection` (matched by path), first in
/// their example list, replacing earlier recordings. Returns the changed paths.
pub fn apply(collection: &mut Collection, recorded: &[Recorded]) -> Vec<String> {
    fn walk(items: &mut [Item], recorded: &[Recorded], changed: &mut Vec<String>) {
        for item in items {
            match item {
                Item::Folder(f) => walk(&mut f.items, recorded, changed),
                Item::Request(r) => {
                    let mine: Vec<&Recorded> =
                        recorded.iter().filter(|x| x.path == r.path).collect();
                    if mine.is_empty() {
                        continue;
                    }
                    r.request
                        .examples
                        .retain(|e| !e.name.starts_with(RECORDED_PREFIX));
                    for (i, x) in mine.into_iter().enumerate() {
                        r.request.examples.insert(i, x.example.clone());
                    }
                    changed.push(r.path.clone());
                }
            }
        }
    }
    let mut changed = Vec::new();
    walk(&mut collection.root.items, recorded, &mut changed);
    changed
}

fn requests_by_path(c: &Collection) -> Vec<(String, &Request)> {
    c.flatten()
        .into_iter()
        .map(|(_, r)| (r.path.clone(), &r.request))
        .collect()
}

/// Headers never written to a recording.
fn dropped(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    // Volatile headers (`date`, request ids, ...) would replay stale values;
    // they are the ones run diffs already skip.
    if rigel_engine::run_store::diff::VOLATILE_HEADERS.contains(&lower.as_str()) {
        return true;
    }
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "set-cookie2"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "content-encoding"
    )
}

/// Headers kept by name with a redacted value.
fn sensitive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "token", "secret", "api-key", "apikey", "session", "auth", "csrf", "xsrf", "password",
    ]
    .iter()
    .any(|k| n.contains(k))
}

/// Strings to mask: secret variable values and credential header values on the wire.
fn masks(runtime: &RunRuntime) -> Vec<String> {
    let mut out: Vec<String> = runtime.secrets.clone();
    for h in &runtime.wire_headers {
        let n = h.key.to_ascii_lowercase();
        if n == "authorization" || n == "proxy-authorization" {
            // Mask the credential, not the scheme word.
            let v = h.value.trim();
            out.push(v.to_owned());
            if let Some((_, cred)) = v.split_once(' ') {
                out.push(cred.trim().to_owned());
            }
        } else if n == "cookie" {
            for kv in h.value.split(';') {
                if let Some((_, v)) = kv.split_once('=') {
                    out.push(v.trim().to_owned());
                }
            }
        } else if sensitive(&n) {
            out.push(h.value.clone());
        }
    }
    // Short values would mask ordinary text; longest first so overlaps mask fully.
    out.retain(|s| s.chars().count() >= 6);
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out.dedup();
    out
}

/// Mask known secrets, then whatever the scanner flags.
pub fn scrub(text: &str, masks: &[String]) -> String {
    let mut s = text.to_owned();
    for m in masks {
        if s.contains(m.as_str()) {
            s = s.replace(m.as_str(), REDACTED);
        }
    }
    rigel_secretscan::redact_text(&s)
}

/// Redacted copies of `headers`: credentials dropped, sensitive values masked.
fn clean_headers<'a>(
    headers: impl Iterator<Item = (&'a str, &'a str)>,
    masks: &[String],
) -> Vec<KeyValue> {
    headers
        .filter(|(k, _)| !dropped(k))
        .map(|(k, v)| {
            let value = if sensitive(k) {
                REDACTED.to_owned()
            } else {
                scrub(v, masks)
            };
            KeyValue::new(k, value)
        })
        .collect()
}

fn to_example(
    c: Captured,
    template: Option<&Request>,
    masks: &[String],
) -> (Example, Option<String>) {
    let content_type = c
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone());
    let (body, warn) = match String::from_utf8(c.body) {
        Ok(text) => (scrub(&text, masks), None),
        Err(e) => (
            String::new(),
            Some(format!(
                "binary response body ({} bytes) not recorded",
                e.as_bytes().len()
            )),
        ),
    };
    let headers = clean_headers(
        c.headers.iter().map(|h| (h.key.as_str(), h.value.as_str())),
        masks,
    );
    let request_snapshot = template.map(|r| RequestSnapshot {
        method: r.method.clone(),
        url: scrub(&r.url, masks),
        headers: clean_headers(
            r.headers
                .iter()
                .filter(|h| h.enabled)
                .map(|h| (h.key.as_str(), h.value.as_str())),
            masks,
        ),
        body: None,
    });
    let example = Example {
        name: format!("{RECORDED_PREFIX} {}", c.status),
        status: c.status,
        headers,
        body,
        content_type,
        request_snapshot,
        ..Default::default()
    };
    (example, warn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_policy() {
        let masks = vec!["s3cr3t-value".to_owned()];
        let h = clean_headers(
            [
                ("Set-Cookie", "sid=abc"),
                ("Authorization", "Bearer x"),
                ("X-Api-Key", "k"),
                ("Content-Type", "application/json"),
                ("X-Echo", "got s3cr3t-value"),
                ("Content-Length", "9"),
                ("Date", "Thu, 03 Dec 2026 10:00:00 GMT"),
                ("X-Request-Id", "r-1"),
            ]
            .into_iter(),
            &masks,
        );
        let got: Vec<(&str, &str)> = h
            .iter()
            .map(|k| (k.key.as_str(), k.value.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("X-Api-Key", REDACTED),
                ("Content-Type", "application/json"),
                ("X-Echo", "got [REDACTED]"),
            ]
        );
    }

    #[test]
    fn scrub_masks_and_scans() {
        let aws = "AKIAZ7Q3XG5HWN4PLJ2C";
        let text = format!("{{\"token\":\"tok-123456\",\"aws\":\"{aws}\"}}");
        let out = scrub(&text, &["tok-123456".to_owned()]);
        assert!(!out.contains("tok-123456"), "{out}");
        assert!(!out.contains(aws), "{out}");
    }
}
