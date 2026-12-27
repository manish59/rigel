//! Bounded, read-only search over the stored responses of past runs.
//!
//! Looks through `.rigel/runs/*/responses.ndjson.zst` (git-ignored) for text,
//! status, header or JSONPath matches. Every criterion given must match
//! (AND). The stored data is already masked; snippets are masked again with
//! the caller's current secrets, so results never carry secret values. The
//! search is bounded by runs scanned, hits returned and bytes of body read.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use super::diff::IgnorePath;
use super::responses::{StoredResponse, load_responses, mask_header, mask_text};

/// Default number of newest runs scanned.
pub const DEFAULT_MAX_RUNS: usize = 20;
/// Default maximum number of hits returned.
pub const DEFAULT_MAX_HITS: usize = 50;
/// Default snippet width in characters.
pub const DEFAULT_SNIPPET_CHARS: usize = 160;
/// Default budget of body bytes examined across the whole search (64 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;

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
    /// Search only these run ids; otherwise the newest `max_runs`.
    pub run_ids: Vec<String>,
    /// Newest runs to scan when `run_ids` is empty.
    pub max_runs: usize,
    /// Stop after this many hits.
    pub max_hits: usize,
    /// Snippet width in characters.
    pub snippet_chars: usize,
    /// Body bytes to examine in total.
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
    let ids: Vec<String> = if q.run_ids.is_empty() {
        let all = super::list_ids(root);
        let mut ids = all;
        ids.truncate(q.max_runs);
        ids
    } else {
        q.run_ids.clone()
    };
    let mut out = SearchResult::default();
    let mut budget = q.max_bytes;
    'runs: for id in &ids {
        let Ok(responses) = load_responses(root, id) else {
            out.runs_skipped += 1;
            continue;
        };
        out.runs_scanned += 1;
        for r in &responses {
            let len = r.body.as_ref().map_or(0, |b| b.len() as u64);
            if len > budget {
                out.truncated = true;
                break 'runs;
            }
            budget -= len;
            if let Some(snippets) = match_response(r, q, path.as_ref()) {
                if out.hits.len() >= q.max_hits {
                    out.truncated = true;
                    break 'runs;
                }
                out.hits.push(SearchHit {
                    run_id: id.clone(),
                    request: r.key().label(),
                    method: r.method.clone(),
                    status: r.status,
                    snippets,
                });
            }
        }
    }
    if q.run_ids.is_empty() && super::list_ids(root).len() > ids.len() {
        out.truncated = true;
    }
    Ok(out)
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
        && !contains(&r.path, sub, q.ignore_case)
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
            let masked = mask_header(k, v, &q.secrets);
            match &q.header_contains {
                Some(sub) if !contains(&masked, sub, q.ignore_case) => continue,
                _ => {}
            }
            found = true;
            snippets.push(Snippet {
                field: format!("header:{k}"),
                text: clip(&masked, 0, q.snippet_chars),
            });
        }
        if !found {
            return None;
        }
    }
    if let Some(p) = path {
        let json = r.json()?;
        let picked = p.select(&json);
        if picked.is_empty() {
            return None;
        }
        // Text, when given, narrows to the selected values.
        for v in picked.into_iter().take(8) {
            let rendered = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            match &q.text {
                Some(t) => {
                    if let Some(at) = find(&rendered, t, q.ignore_case) {
                        snippets.push(snippet("jsonpath", &rendered, at, q));
                    }
                }
                None => snippets.push(snippet("jsonpath", &rendered, 0, q)),
            }
        }
        if snippets.is_empty() {
            return None;
        }
    } else if let Some(t) = &q.text {
        let body = r.body.as_deref()?;
        let at = find(body, t, q.ignore_case)?;
        snippets.push(snippet("body", body, at, q));
    }
    if q.text.is_none() && q.header.is_none() && q.jsonpath.is_none() && snippets.is_empty() {
        // Status / request filters only.
        if q.status.is_none() && q.request_contains.is_none() {
            return None;
        }
    }
    Some(snippets)
}

fn snippet(field: &str, text: &str, at: usize, q: &SearchQuery) -> Snippet {
    Snippet {
        field: field.to_owned(),
        text: mask_text(&clip(text, at, q.snippet_chars), &q.secrets),
    }
}

fn find(hay: &str, needle: &str, ignore_case: bool) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    if ignore_case {
        // ASCII lowercase keeps byte offsets identical to the original.
        hay.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
    } else {
        hay.find(needle)
    }
}

fn contains(hay: &str, needle: &str, ignore_case: bool) -> bool {
    needle.is_empty() || find(hay, needle, ignore_case).is_some()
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
