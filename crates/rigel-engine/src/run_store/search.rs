//! Bounded, read-only search over the stored responses of past runs.
//!
//! Looks through `.rigel/runs/*/responses.ndjson.zst` (git-ignored) for text,
//! status, header or JSONPath matches. Every criterion given must match
//! (AND). The stored data is already masked, but every field is masked again,
//! whole, with the caller's current secrets and the credential rules before it
//! is searched or clipped: results never carry secret values, and a hit or miss
//! says nothing about them. The search is bounded by runs scanned, hits
//! returned, bytes of body examined and bytes decompressed.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use super::diff::IgnorePath;
use super::responses::{StoredResponse, mask_header, mask_text, scan_responses};

/// Default number of newest runs scanned.
pub const DEFAULT_MAX_RUNS: usize = 20;
/// Default maximum number of hits returned.
pub const DEFAULT_MAX_HITS: usize = 50;
/// Default snippet width in characters.
pub const DEFAULT_SNIPPET_CHARS: usize = 160;
/// Default budget of body bytes examined across the whole search (64 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Decompressed bytes allowed beyond twice the body budget (headers, JSON framing).
const RAW_OVERHEAD: u64 = 1024 * 1024;
/// Most selected JSONPath values shown per response.
const MAX_PATH_SNIPPETS: usize = 8;

/// Which status codes match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    /// Exactly this code.
    Exact(u16),
    /// Inclusive range, `400-499` or `4xx`.
    Range(u16, u16),
}

impl StatusFilter {
    /// Parse `404`, `4xx` or `500-599`.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let bad = || format!("invalid status filter {s:?}: use 404, 4xx or 500-599");
        let b = s.as_bytes();
        if b.len() == 3 && b[1..].eq_ignore_ascii_case(b"xx") && (b'1'..=b'5').contains(&b[0]) {
            let hundred = u16::from(b[0] - b'0') * 100;
            return Ok(Self::Range(hundred, hundred + 99));
        }
        if let Some((lo, hi)) = s.split_once('-') {
            let lo: u16 = lo.trim().parse().map_err(|_| bad())?;
            let hi: u16 = hi.trim().parse().map_err(|_| bad())?;
            if lo > hi {
                return Err(bad());
            }
            return Ok(Self::Range(lo, hi));
        }
        s.parse().map(Self::Exact).map_err(|_| bad())
    }

    fn accepts(self, status: Option<u16>) -> bool {
        match (self, status) {
            (Self::Exact(a), Some(s)) => a == s,
            (Self::Range(lo, hi), Some(s)) => (lo..=hi).contains(&s),
            _ => false,
        }
    }
}

/// What to search for; all given criteria must match.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    /// Text to find in the body (or in the JSONPath selection when `jsonpath` is set).
    pub text: Option<String>,
    /// Status code filter.
    pub status: Option<StatusFilter>,
    /// Header name (case-insensitive) that must be present.
    pub header: Option<String>,
    /// Substring the `header` value must contain (needs `header`).
    pub header_contains: Option<String>,
    /// JSONPath (`$.a.b[0]`, `[*]`, `..k`) that must select something.
    pub jsonpath: Option<String>,
    /// Substring of the request path.
    pub request_contains: Option<String>,
    /// Match text case-insensitively (ASCII).
    pub ignore_case: bool,
    /// Search only these run ids (at most `max_runs`); otherwise the newest.
    pub run_ids: Vec<String>,
    /// Most runs to scan.
    pub max_runs: usize,
    /// Stop after this many hits.
    pub max_hits: usize,
    /// Snippet width in characters.
    pub snippet_chars: usize,
    /// Body bytes to examine in total; also bounds what is decompressed.
    pub max_bytes: u64,
    /// Current secret values, masked out of every snippet.
    pub secrets: Vec<String>,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            text: None,
            status: None,
            header: None,
            header_contains: None,
            jsonpath: None,
            request_contains: None,
            ignore_case: true,
            run_ids: Vec::new(),
            max_runs: DEFAULT_MAX_RUNS,
            max_hits: DEFAULT_MAX_HITS,
            snippet_chars: DEFAULT_SNIPPET_CHARS,
            max_bytes: DEFAULT_MAX_BYTES,
            secrets: Vec::new(),
        }
    }
}

/// One matching snippet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snippet {
    /// Where it came from: `body`, `header:<name>` or `jsonpath`.
    pub field: String,
    /// Masked text around the match.
    pub text: String,
}

/// One matching stored response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    /// Run record id.
    pub run_id: String,
    /// Request label (path, iteration, occurrence).
    pub request: String,
    /// HTTP method.
    pub method: String,
    /// Status code, if a response arrived.
    pub status: Option<u16>,
    /// Masked snippets that matched.
    pub snippets: Vec<Snippet>,
}

/// Outcome of [`search_responses`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    /// Matches, newest run first.
    pub hits: Vec<SearchHit>,
    /// Runs whose responses were read.
    pub runs_scanned: usize,
    /// Runs skipped (no stored responses, or unreadable).
    pub runs_skipped: usize,
    /// A bound stopped the search before it covered everything.
    pub truncated: bool,
}

/// Search the stored responses under `root` (read-only).
pub fn search_responses(root: &Path, q: &SearchQuery) -> Result<SearchResult, String> {
    let path = q.jsonpath.as_deref().map(IgnorePath::parse).transpose()?;
    if q.header_contains.is_some() && q.header.is_none() {
        return Err("header_contains needs a header name".into());
    }
    let mut ids = if q.run_ids.is_empty() {
        super::list_ids(root)
    } else {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for id in &q.run_ids {
            super::check_id(id).map_err(|_| format!("invalid run id {id:?}"))?;
            if seen.insert(id) {
                ids.push(id.clone());
            }
        }
        ids
    };
    let mut out = SearchResult {
        truncated: ids.len() > q.max_runs,
        ..SearchResult::default()
    };
    ids.truncate(q.max_runs);
    let mut budget = q.max_bytes;
    let mut raw_budget = q.max_bytes.saturating_mul(2).saturating_add(RAW_OVERHEAD);
    for id in &ids {
        let mut examined = false;
        let mut stop = false;
        let read = scan_responses(root, id, &mut raw_budget, |r| {
            let len = r.body.as_ref().map_or(0, |b| b.len() as u64);
            if len > budget {
                stop = true;
                return false;
            }
            budget -= len;
            examined = true;
            if let Some(snippets) = match_response(&r, q, path.as_ref()) {
                if out.hits.len() >= q.max_hits {
                    stop = true;
                    return false;
                }
                out.hits.push(SearchHit {
                    run_id: id.clone(),
                    request: mask_all(&r.key().label(), &q.secrets),
                    method: mask_all(&r.method, &q.secrets),
                    status: r.status,
                    snippets,
                });
            }
            true
        });
        let complete = matches!(read, Ok(true)) && !stop;
        if examined || complete {
            out.runs_scanned += 1;
        } else if read.is_err() {
            out.runs_skipped += 1;
        }
        // Unreadable part way, or out of budget or hits.
        out.truncated |= stop || matches!(read, Ok(false)) || (examined && read.is_err());
        if stop || matches!(read, Ok(false)) {
            break;
        }
    }
    Ok(out)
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

/// Every secret and credential in `text` masked. Always applied to a whole
/// value, before it is searched or clipped.
fn mask_all(text: &str, secrets: &[String]) -> String {
    let text = strip_private_keys(text);
    rigel_secretscan::mask_credentials(&mask_text(&text, secrets), "***")
}

/// Mask a parsed body value by value, keeping its shape. A scalar is judged
/// together with its key, so `{"password": "x"}` masks `x`.
fn mask_value(v: &mut Value, secrets: &[String]) {
    match v {
        Value::Object(m) => {
            for (k, child) in m.iter_mut() {
                if child.is_string() || child.is_number() {
                    let pair = serde_json::json!({ k.as_str(): &*child }).to_string();
                    if mask_all(&pair, secrets) != pair {
                        *child = Value::String("***".to_owned());
                        continue;
                    }
                }
                mask_value(child, secrets);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| mask_value(c, secrets)),
        Value::String(s) => *s = mask_all(s, secrets),
        Value::Number(n) => {
            let n = n.to_string();
            if mask_all(&n, secrets) != n {
                *v = Value::String("***".to_owned());
            }
        }
        _ => {}
    }
}

/// The body as JSON with secrets masked.
fn masked_json(r: &StoredResponse, secrets: &[String]) -> Option<Value> {
    let mut json = r.json()?;
    let masked = mask_all(r.body.as_deref()?, secrets);
    // Masking an unquoted value can break the JSON: then mask the parsed tree.
    Some(
        serde_json::from_str(masked.trim_start()).unwrap_or_else(|_| {
            mask_value(&mut json, secrets);
            json
        }),
    )
}

fn match_response(
    r: &StoredResponse,
    q: &SearchQuery,
    path: Option<&IgnorePath>,
) -> Option<Vec<Snippet>> {
    if let Some(s) = q.status
        && !s.accepts(r.status)
    {
        return None;
    }
    if let Some(sub) = &q.request_contains
        && !contains(&mask_all(&r.path, &q.secrets), sub, q.ignore_case)
    {
        return None;
    }
    let mut snippets = Vec::new();
    if let Some(name) = &q.header {
        let mut found = false;
        for (k, v) in r
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            let masked = mask_header(k, &strip_private_keys(v), &q.secrets);
            let masked = rigel_secretscan::mask_credentials(&masked, "***");
            let at = match &q.header_contains {
                Some(sub) => match find(&masked, sub, q.ignore_case) {
                    Some(at) => at,
                    None => continue,
                },
                None => 0,
            };
            found = true;
            snippets.push(snippet(
                &format!("header:{}", mask_all(k, &q.secrets)),
                &masked,
                at,
                q,
            ));
        }
        if !found {
            return None;
        }
    }
    if let Some(p) = path {
        let json = masked_json(r, &q.secrets)?;
        // Text, when given, narrows to the selected values.
        let matched: Vec<Snippet> = p
            .select(&json)
            .into_iter()
            .filter_map(|v| {
                let rendered = match v {
                    Value::String(s) => mask_all(s, &q.secrets),
                    other => mask_all(&other.to_string(), &q.secrets),
                };
                let at = match &q.text {
                    Some(t) => find(&rendered, t, q.ignore_case)?,
                    None => 0,
                };
                Some(snippet("jsonpath", &rendered, at, q))
            })
            .take(MAX_PATH_SNIPPETS)
            .collect();
        if matched.is_empty() {
            return None;
        }
        snippets.extend(matched);
    } else if let Some(t) = &q.text {
        let body = mask_all(r.body.as_deref()?, &q.secrets);
        let at = find(&body, t, q.ignore_case)?;
        snippets.push(snippet("body", &body, at, q));
    }
    // An empty query matches nothing.
    if q.text.is_none()
        && q.header.is_none()
        && q.jsonpath.is_none()
        && q.status.is_none()
        && q.request_contains.is_none()
    {
        return None;
    }
    Some(snippets)
}

/// A snippet of `text`, which must already be masked.
fn snippet(field: &str, text: &str, at: usize, q: &SearchQuery) -> Snippet {
    Snippet {
        field: field.to_owned(),
        text: clip(text, at, q.snippet_chars),
    }
}

/// Byte offset of `needle` in `hay`; an empty needle is found at 0.
fn find(hay: &str, needle: &str, ignore_case: bool) -> Option<usize> {
    if ignore_case {
        // ASCII lowercase keeps byte offsets identical to the original.
        hay.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
    } else {
        hay.find(needle)
    }
}

fn contains(hay: &str, needle: &str, ignore_case: bool) -> bool {
    find(hay, needle, ignore_case).is_some()
}

/// About `width` characters of `s` around byte offset `at`, on char
/// boundaries, with `...` where cut.
fn clip(s: &str, at: usize, width: usize) -> String {
    let at = at.min(s.len());
    let before = width / 4;
    let start_chars = s[..at].chars().count().saturating_sub(before);
    let chars: Vec<char> = s.chars().skip(start_chars).take(width + 1).collect();
    let cut_end = chars.len() > width;
    let mut out: String = chars.into_iter().take(width).collect();
    if start_chars > 0 {
        out.insert_str(0, "...");
    }
    if cut_end {
        out.push_str("...");
    }
    out.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(path: &str, status: u16, headers: &[(&str, &str)], body: &str) -> StoredResponse {
        StoredResponse {
            path: path.into(),
            method: "GET".into(),
            status: Some(status),
            stored: true,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            body: Some(body.into()),
            ..Default::default()
        }
    }

    fn q() -> SearchQuery {
        SearchQuery::default()
    }

    fn hit(r: &StoredResponse, query: SearchQuery) -> Option<Vec<Snippet>> {
        let p = query
            .jsonpath
            .as_deref()
            .map(|p| IgnorePath::parse(p).unwrap());
        match_response(r, &query, p.as_ref())
    }

    fn text(t: &str) -> SearchQuery {
        SearchQuery {
            text: Some(t.into()),
            ..q()
        }
    }

    const PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEpQIBAAKCAQEA7\nZm9vYmFyYmF6cXV4\n-----END PRIVATE KEY-----";

    #[test]
    fn a_secret_cut_by_the_snippet_window_stays_masked() {
        let secret = "abcdefghij-zzzz-0123456789";
        let body = format!("{}{secret} needle", "a ".repeat(100));
        let r = resp("/x", 200, &[], &body);
        let s = hit(
            &r,
            SearchQuery {
                secrets: vec![secret.into()],
                snippet_chars: 60,
                ..text("needle")
            },
        )
        .unwrap();
        assert!(!s[0].text.contains("0123456789"), "{}", s[0].text);
    }

    #[test]
    fn multi_line_secrets_and_keys_stay_masked() {
        let secret = "line-one-abc\nline-two-def";
        let r = resp("/x", 200, &[], &format!("needle {secret}"));
        let s = hit(
            &r,
            SearchQuery {
                secrets: vec![secret.into()],
                ..text("needle")
            },
        )
        .unwrap();
        assert!(!s[0].text.contains("line-two"), "{}", s[0].text);
        // A key nobody declared: the whole PEM block goes, raw or JSON-escaped.
        let escaped = serde_json::json!({"note": "needle", "key": PEM}).to_string();
        for body in [format!("needle\n{PEM}"), escaped.clone()] {
            let r = resp("/x", 200, &[], &body);
            let s = hit(&r, text("needle")).unwrap();
            assert!(!s[0].text.contains("MIIEpQ"), "{}", s[0].text);
            assert!(hit(&r, text("Zm9vYmFy")).is_none());
        }
        let r = resp("/x", 200, &[], &escaped);
        let s = hit(
            &r,
            SearchQuery {
                jsonpath: Some("$.key".into()),
                ..q()
            },
        )
        .unwrap();
        assert!(!s[0].text.contains("MIIEpQ"), "{}", s[0].text);
    }

    #[test]
    fn masked_values_cannot_be_probed() {
        let body = r#"{"password":"hunter2abc","access_token":"zq9x8w7v","pin":"known-secret-1","n":{"client_secret":123456}}"#;
        let r = resp("/x", 200, &[("X-Trace", "access_token=zq9x8w7v")], body);
        let secrets = vec!["known-secret-1".to_owned()];
        let base = |t: &str| SearchQuery {
            secrets: secrets.clone(),
            ..text(t)
        };
        for probe in ["hunter2", "zq9x", "known-secret", "123456"] {
            assert!(hit(&r, base(probe)).is_none(), "body {probe}");
            for path in ["$.password", "$.access_token", "$.pin", "$.n", "$..*"] {
                let query = SearchQuery {
                    jsonpath: Some(path.into()),
                    ..base(probe)
                };
                assert!(hit(&r, query).is_none(), "{path} {probe}");
            }
            let query = SearchQuery {
                header: Some("x-trace".into()),
                header_contains: Some(probe.into()),
                secrets: secrets.clone(),
                ..q()
            };
            assert!(hit(&r, query).is_none(), "header {probe}");
        }
        // The selection itself still works, with a masked value.
        let query = SearchQuery {
            jsonpath: Some("$.n.client_secret".into()),
            secrets,
            ..q()
        };
        let s = hit(&r, query).unwrap();
        assert!(!s[0].text.contains("123456"), "{}", s[0].text);
    }

    #[test]
    fn request_path_is_masked_and_not_probeable() {
        let dir = tempfile::tempdir().unwrap();
        store(
            dir.path(),
            "r1",
            &[resp("/k/known-secret-1", 200, &[], "ok")],
        );
        let base = SearchQuery {
            secrets: vec!["known-secret-1".into()],
            ..text("ok")
        };
        let res = search_responses(dir.path(), &base).unwrap();
        assert!(!res.hits[0].request.contains("known-secret"), "{res:?}");
        let probe = SearchQuery {
            request_contains: Some("known-secret".into()),
            ..base
        };
        assert!(
            search_responses(dir.path(), &probe)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    #[test]
    fn a_header_match_does_not_excuse_a_failed_text_filter() {
        let r = resp("/x", 200, &[("X-A", "1")], r#"{"a":"b"}"#);
        let query = SearchQuery {
            header: Some("x-a".into()),
            jsonpath: Some("$.a".into()),
            ..text("nope")
        };
        assert!(hit(&r, query).is_none());
    }

    #[test]
    fn text_filter_sees_every_selected_value() {
        let body = serde_json::json!({"a": (0..30).map(|i| format!("v{i}.")).collect::<Vec<_>>()});
        let r = resp("/x", 200, &[], &body.to_string());
        let query = SearchQuery {
            jsonpath: Some("$.a[*]".into()),
            ..text("v25.")
        };
        assert_eq!(hit(&r, query).unwrap().len(), 1);
        let query = SearchQuery {
            jsonpath: Some("$.a[*]".into()),
            ..q()
        };
        assert_eq!(hit(&r, query).unwrap().len(), 8);
    }

    #[test]
    fn empty_needles_match_everywhere() {
        let r = resp("/x", 200, &[("X-A", "1")], "body");
        assert!(hit(&r, text("")).is_some());
        let query = SearchQuery {
            request_contains: Some(String::new()),
            ..q()
        };
        assert!(hit(&r, query).is_some());
    }

    #[test]
    fn header_snippet_shows_the_match() {
        let value = format!("{}needle", "a ".repeat(200));
        let r = resp("/x", 200, &[("X-Long", &value)], "");
        let query = SearchQuery {
            header: Some("x-long".into()),
            header_contains: Some("needle".into()),
            ..q()
        };
        assert!(hit(&r, query).unwrap()[0].text.contains("needle"));
    }

    fn store(root: &Path, id: &str, responses: &[StoredResponse]) {
        let dir = root.join(".rigel/runs").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meta.json"), "{}").unwrap();
        let mut lines = Vec::new();
        for r in responses {
            serde_json::to_writer(&mut lines, r).unwrap();
            lines.push(b'\n');
        }
        let data = zstd::stream::encode_all(lines.as_slice(), 3).unwrap();
        std::fs::write(dir.join("responses.ndjson.zst"), data).unwrap();
    }

    #[test]
    fn requested_runs_are_deduplicated_bounded_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        for id in ["r1", "r2", "r3"] {
            store(dir.path(), id, &[resp("/x", 200, &[], "ok")]);
        }
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect();
        let query = SearchQuery {
            run_ids: ids(&["r1", "r1", "r2", "r3"]),
            max_runs: 2,
            ..text("ok")
        };
        let res = search_responses(dir.path(), &query).unwrap();
        assert_eq!((res.runs_scanned, res.hits.len()), (2, 2));
        assert!(res.truncated);
        let query = SearchQuery {
            run_ids: ids(&["../r1"]),
            ..text("ok")
        };
        assert!(search_responses(dir.path(), &query).is_err());
    }

    #[test]
    fn budgets_bound_decompression_and_run_counts() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), "r1", &[resp("/x", 200, &[], "0123456789")]);
        let query = SearchQuery {
            max_bytes: 5,
            ..text("0")
        };
        let res = search_responses(dir.path(), &query).unwrap();
        assert_eq!((res.runs_scanned, res.truncated), (0, true));
        // Data outside the bodies is bounded too.
        let big = "h".repeat(3 * 1024 * 1024);
        store(dir.path(), "r2", &[resp("/x", 200, &[("X-Big", &big)], "")]);
        let query = SearchQuery {
            max_bytes: 1024,
            run_ids: vec!["r2".into()],
            status: Some(StatusFilter::Exact(200)),
            ..q()
        };
        let res = search_responses(dir.path(), &query).unwrap();
        assert!(res.hits.is_empty() && res.truncated, "{res:?}");
    }

    #[test]
    fn status_filter_parses() {
        assert_eq!(StatusFilter::parse("404"), Ok(StatusFilter::Exact(404)));
        assert_eq!(
            StatusFilter::parse("4xx"),
            Ok(StatusFilter::Range(400, 499))
        );
        assert_eq!(
            StatusFilter::parse("500-503"),
            Ok(StatusFilter::Range(500, 503))
        );
        assert!(StatusFilter::parse("9xx").is_err());
        assert!(StatusFilter::parse("5-1").is_err());
        assert!(StatusFilter::parse("abc").is_err());
    }

    #[test]
    fn text_match_is_case_insensitive_and_clipped() {
        let long = format!("{}needle{}", "a".repeat(300), "b".repeat(300));
        let r = resp("/x", 200, &[], &long);
        let s = match_response(
            &r,
            &SearchQuery {
                text: Some("NEEDLE".into()),
                ..q()
            },
            None,
        )
        .unwrap();
        assert!(s[0].text.contains("needle"));
        assert!(s[0].text.starts_with("..."));
        assert!(s[0].text.ends_with("..."));
        assert!(s[0].text.chars().count() <= DEFAULT_SNIPPET_CHARS + 6);
        let none = SearchQuery {
            text: Some("NEEDLE".into()),
            ignore_case: false,
            ..q()
        };
        assert!(match_response(&r, &none, None).is_none());
    }

    #[test]
    fn status_and_header_filters() {
        let r = resp("/a", 503, &[("Retry-After", "30")], "{}");
        let st = SearchQuery {
            status: Some(StatusFilter::Range(500, 599)),
            ..q()
        };
        assert!(match_response(&r, &st, None).is_some());
        let st = SearchQuery {
            status: Some(StatusFilter::Exact(200)),
            ..q()
        };
        assert!(match_response(&r, &st, None).is_none());
        let h = SearchQuery {
            header: Some("retry-after".into()),
            header_contains: Some("3".into()),
            ..q()
        };
        let s = match_response(&r, &h, None).unwrap();
        assert_eq!(s[0].field, "header:Retry-After");
        let h = SearchQuery {
            header: Some("x-missing".into()),
            ..q()
        };
        assert!(match_response(&r, &h, None).is_none());
    }

    #[test]
    fn jsonpath_selects_and_text_narrows() {
        let r = resp(
            "/u",
            200,
            &[],
            r#"{"items":[{"name":"ann"},{"name":"bob"}]}"#,
        );
        let p = IgnorePath::parse("$.items[*].name").unwrap();
        let hit = SearchQuery {
            jsonpath: Some("$.items[*].name".into()),
            ..q()
        };
        let s = match_response(&r, &hit, Some(&p)).unwrap();
        assert_eq!(s.len(), 2);
        let narrowed = SearchQuery {
            jsonpath: Some("$.items[*].name".into()),
            text: Some("bo".into()),
            ..q()
        };
        let s = match_response(&r, &narrowed, Some(&p)).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].text, "bob");
        let p2 = IgnorePath::parse("$.nope").unwrap();
        assert!(match_response(&r, &hit, Some(&p2)).is_none());
    }

    #[test]
    fn snippets_are_masked_with_current_secrets() {
        let r = resp(
            "/t",
            200,
            &[("Authorization", "Bearer abcdefgh12345")],
            r#"{"token":"hunter2-very-secret"}"#,
        );
        let s = match_response(
            &r,
            &SearchQuery {
                text: Some("token".into()),
                secrets: vec!["hunter2-very-secret".into()],
                ..q()
            },
            None,
        )
        .unwrap();
        assert!(!s[0].text.contains("hunter2"), "{}", s[0].text);
        let h = SearchQuery {
            header: Some("authorization".into()),
            ..q()
        };
        let s = match_response(&r, &h, None).unwrap();
        assert_eq!(s[0].text, "***");
    }

    #[test]
    fn empty_query_and_bad_input() {
        let r = resp("/a", 200, &[], "x");
        assert!(match_response(&r, &q(), None).is_none());
        let dir = tempfile::tempdir().unwrap();
        let bad = SearchQuery {
            jsonpath: Some("items".into()),
            ..q()
        };
        assert!(search_responses(dir.path(), &bad).is_err());
        let bad = SearchQuery {
            header_contains: Some("x".into()),
            ..q()
        };
        assert!(search_responses(dir.path(), &bad).is_err());
    }

    #[test]
    fn empty_store_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let res = search_responses(
            dir.path(),
            &SearchQuery {
                text: Some("x".into()),
                ..q()
            },
        )
        .unwrap();
        assert_eq!(res, SearchResult::default());
    }
}
