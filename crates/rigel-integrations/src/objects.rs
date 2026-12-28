//! Bounded, read-only search over an object store: by key prefix, key text, size and content
//! type. Listing is paged and every step has a cap, so a search of a huge bucket stops early
//! (and says so) instead of walking it all.
//!
//! Content type is not part of a listing, so it costs one §HEAD§ per candidate; [§ObjectFilter::max_heads§]
//! bounds those requests.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use crate::config::Context;
use crate::storage::{BAD_BUCKET, S3};

/// Most keys one search may list.
pub const MAX_SCAN: usize = 10_000;
/// Most matches one search may return.
pub const MAX_RESULTS: usize = 1_000;
/// Most §HEAD§ requests one search may make.
pub const MAX_HEADS: usize = 500;
const PAGE: usize = 1_000;
/// Most empty-but-truncated pages accepted before giving up.
const MAX_EMPTY_PAGES: usize = 100;

/// What to look for. All conditions must hold; the caps are clamped to the limits above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectFilter {
    /// Only keys starting with this (listed server side).
    pub prefix: String,
    /// A content type (§application/json§), a family (§image/*§) or §*/*§; parameters are ignored.
    pub content_type: Option<String>,
    /// Only keys containing this text.
    pub contains: Option<String>,
    /// Only keys ending with this text.
    pub suffix: Option<String>,
    /// Only objects of at least this many bytes.
    pub min_size: Option<u64>,
    /// Only objects of at most this many bytes.
    pub max_size: Option<u64>,
    /// Most keys listed.
    pub max_scan: usize,
    /// Most matches returned.
    pub max_results: usize,
    /// Most content-type lookups.
    pub max_heads: usize,
}

impl Default for ObjectFilter {
    fn default() -> Self {
        Self {
            prefix: String::new(),
            content_type: None,
            contains: None,
            suffix: None,
            min_size: None,
            max_size: None,
            max_scan: 1_000,
            max_results: 100,
            max_heads: 100,
        }
    }
}

/// What a search found and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchOutcome {
    /// Matching objects: §{key, size, etag, lastModified, contentType?}§.
    pub matches: Vec<Value>,
    /// Keys listed.
    pub scanned: usize,
    /// Content-type lookups made.
    pub heads: usize,
    /// The search stopped at a cap, so more matches may exist.
    pub truncated: bool,
    /// Which cap stopped it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<&'static str>,
}

/// Whether the content type [§actual§] satisfies [§pattern§] (exact, §type/*§ or §*/*§), ignoring
/// case and parameters.
pub fn content_type_matches(pattern: &str, actual: &str) -> bool {
    let norm = |s: &str| {
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    };
    let (p, a) = (norm(pattern), norm(actual));
    if p.is_empty() || a.is_empty() {
        return false;
    }
    if p == "*" || p == "*/*" {
        return true;
    }
    match p.strip_suffix("/*") {
        Some(family) => a.split('/').next() == Some(family),
        None => p == a,
    }
}

fn no_control(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

impl ObjectFilter {
    /// Check the text conditions.
    pub fn validate(&self) -> Result<(), String> {
        if self.prefix.len() > 1024 || !no_control(&self.prefix) {
            return Err("the key prefix is too long or has control characters".into());
        }
        for (name, v) in [("contains", &self.contains), ("suffix", &self.suffix)] {
            if let Some(v) = v
                && (v.len() > 256 || !no_control(v))
            {
                return Err(format!(
                    "the {name} text is too long or has control characters"
                ));
            }
        }
        if let Some(c) = &self.content_type
            && (c.len() > 128 || !no_control(c) || c.trim().is_empty())
        {
            return Err(
                "the content type filter is empty, too long or has control characters".into(),
            );
        }
        if let (Some(lo), Some(hi)) = (self.min_size, self.max_size)
            && lo > hi
        {
            return Err("min_size is larger than max_size".into());
        }
        Ok(())
    }

    /// Whether a listing entry (§{key, size, ...}§) passes the key and size conditions.
    pub fn matches_listing(&self, entry: &Value) -> bool {
        let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
        let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
        self.contains.as_deref().is_none_or(|c| key.contains(c))
            && self.suffix.as_deref().is_none_or(|s| key.ends_with(s))
            && self.min_size.is_none_or(|m| size >= m)
            && self.max_size.is_none_or(|m| size <= m)
    }
}

/// Search [`bucket`] of [`s3`] for objects matching [`filter`].
///
/// Read-only: it only lists and heads. Errors from the store are passed on as the store's
/// error mapping words them; object content is never fetched.
pub async fn search_objects(
    s3: &S3,
    ctx: &Context,
    bucket: &str,
    filter: &ObjectFilter,
    timeout: Duration,
) -> Result<SearchOutcome, String> {
    filter.validate()?;
    if !s3.valid_bucket(bucket) {
        return Err(format!("object search: {BAD_BUCKET}"));
    }
    let max_scan = filter.max_scan.clamp(1, MAX_SCAN);
    let max_results = filter.max_results.clamp(1, MAX_RESULTS);
    let max_heads = filter.max_heads.min(MAX_HEADS);
    let mut out = SearchOutcome {
        matches: Vec::new(),
        scanned: 0,
        heads: 0,
        truncated: false,
        stopped: None,
    };
    let mut after = String::new();
    let mut token: Option<String> = None;
    let mut empty_pages = 0;
    'pages: loop {
        let page = max_scan.saturating_sub(out.scanned).min(PAGE);
        if page == 0 {
            out.truncated = true;
            out.stopped = Some("scan limit");
            break;
        }
        let listed = s3
            .list_page(
                ctx,
                bucket,
                &filter.prefix,
                page as u64,
                &after,
                token.as_deref(),
                timeout,
            )
            .await?;
        let before = after.clone();
        // A store may ignore max-keys: never look at more than was asked for.
        for e in listed.entries.iter().take(page) {
            out.scanned += 1;
            let key = e.get("key").and_then(Value::as_str).unwrap_or("");
            after = key.to_owned();
            if !filter.matches_listing(e) {
                continue;
            }
            let mut hit = e.clone();
            if let Some(pattern) = &filter.content_type {
                if out.heads >= max_heads {
                    out.truncated = true;
                    out.stopped = Some("content-type lookup limit");
                    break 'pages;
                }
                if key.split('/').any(|s| s == "." || s == "..") {
                    out.truncated = true;
                    out.stopped = Some("a key could not be looked up");
                    continue;
                }
                out.heads += 1;
                // `None`: deleted since it was listed.
                let Some(head) = s3.head(ctx, bucket, key, timeout).await? else {
                    continue;
                };
                let ct = head
                    .get("contentType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !content_type_matches(pattern, ct) {
                    continue;
                }
                hit["contentType"] = json!(ct);
            }
            out.matches.push(hit);
            if out.matches.len() >= max_results {
                out.truncated = true;
                out.stopped = Some("result limit");
                break 'pages;
            }
        }
        if listed.entries.len() > page {
            out.truncated = true;
            out.stopped = Some("scan limit");
            break;
        }
        // Without `IsTruncated`, a full page means there may be more.
        if !listed.truncated.unwrap_or(listed.entries.len() >= page) {
            break;
        }
        if listed.entries.is_empty() {
            empty_pages += 1;
        }
        let advanced = match &listed.next_token {
            Some(next) => token.as_ref() != Some(next),
            None => after != before,
        };
        if !advanced || empty_pages > MAX_EMPTY_PAGES {
            out.truncated = true;
            out.stopped = Some("listing stalled");
            break;
        }
        token = listed.next_token;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_patterns() {
        assert!(content_type_matches(
            "application/json",
            "Application/JSON; charset=utf-8"
        ));
        assert!(content_type_matches("image/*", "image/png"));
        assert!(!content_type_matches("image/*", "text/image"));
        assert!(content_type_matches("*/*", "x/y"));
        assert!(!content_type_matches("text/csv", "text/plain"));
        assert!(!content_type_matches("*/*", ""));
        assert!(!content_type_matches("", "text/plain"));
    }

    #[test]
    fn listing_conditions() {
        let f = ObjectFilter {
            contains: Some("2024".into()),
            suffix: Some(".json".into()),
            min_size: Some(10),
            max_size: Some(100),
            ..Default::default()
        };
        let e = |k: &str, s: u64| json!({"key": k, "size": s});
        assert!(f.matches_listing(&e("a/2024-01.json", 50)));
        assert!(!f.matches_listing(&e("a/2023-01.json", 50)));
        assert!(!f.matches_listing(&e("a/2024-01.csv", 50)));
        assert!(!f.matches_listing(&e("a/2024-01.json", 5)));
        assert!(!f.matches_listing(&e("a/2024-01.json", 500)));
    }

    #[test]
    fn validation() {
        let ok = ObjectFilter::default();
        assert!(ok.validate().is_ok());
        let long = ObjectFilter {
            prefix: "x".repeat(1025),
            ..Default::default()
        };
        assert!(long.validate().is_err());
        let ctl = ObjectFilter {
            contains: Some(
                "a
b"
                .into(),
            ),
            ..Default::default()
        };
        assert!(ctl.validate().is_err());
        let range = ObjectFilter {
            min_size: Some(5),
            max_size: Some(1),
            ..Default::default()
        };
        assert!(range.validate().is_err());
        let ct = ObjectFilter {
            content_type: Some(" ".into()),
            ..Default::default()
        };
        assert!(ct.validate().is_err());
    }
}
