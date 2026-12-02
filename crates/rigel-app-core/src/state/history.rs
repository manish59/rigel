//! Append-only, bounded, in-memory request history.

use std::collections::VecDeque;

use rigel_model::Request;
use serde::{Deserialize, Serialize};

/// Who sent the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// The user pressed Send.
    User,
    /// The collection runner.
    Runner,
    /// An AI agent, by name.
    Agent(String),
}

/// What came back, in brief.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseMeta {
    /// HTTP status code.
    pub status: u16,
    /// Status text, e.g. `OK`.
    pub status_text: String,
    /// Body size in bytes.
    pub size_bytes: u64,
    /// Total time in milliseconds.
    pub time_ms: u64,
}

/// One sent request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Monotonic id, assigned on append.
    pub id: u64,
    /// Unix time in milliseconds (supplied by the caller).
    pub at_ms: u64,
    /// Who sent it.
    pub source: Source,
    /// The request as sent (before interpolation).
    pub request: Request,
    /// The resolved URL that was requested.
    pub url: String,
    /// Response summary; `None` if the request failed.
    pub response: Option<ResponseMeta>,
    /// Transport error text when there was no response.
    pub error: Option<String>,
}

/// Status filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    /// Exactly this code.
    Exact(u16),
    /// A class: `2` for 2xx.
    Class(u16),
    /// Requests that got no response.
    Failed,
}

/// A parsed history search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryQuery {
    /// Words that must all appear in the URL, name, method, status, source or error.
    pub terms: Vec<String>,
    /// Required method (uppercase).
    pub method: Option<String>,
    /// Required status.
    pub status: Option<StatusFilter>,
    /// Required source kind: `user`, `runner` or `agent` (or an agent name).
    pub source: Option<String>,
}

impl HistoryQuery {
    /// Parse `"login method:post status:4xx source:agent"`. Unrecognized
    /// `key:value` tokens (and bare words) are plain terms, so URLs work.
    pub fn parse(s: &str) -> Self {
        let mut q = HistoryQuery::default();
        for tok in s.split_whitespace() {
            let lower = tok.to_ascii_lowercase();
            if let Some(m) = lower.strip_prefix("method:") {
                q.method = Some(m.to_ascii_uppercase());
            } else if let Some(st) = lower.strip_prefix("status:") {
                q.status = parse_status(st).or(q.status);
            } else if let Some(src) = lower.strip_prefix("source:") {
                q.source = Some(src.to_owned());
            } else {
                q.terms.push(lower);
            }
        }
        q
    }
}

fn parse_status(s: &str) -> Option<StatusFilter> {
    if s == "failed" || s == "error" {
        return Some(StatusFilter::Failed);
    }
    if let Some(c) = s.strip_suffix("xx") {
        return c.parse().ok().map(StatusFilter::Class);
    }
    s.parse().ok().map(StatusFilter::Exact)
}

/// The history store. Oldest entries are dropped once `capacity` is reached.
#[derive(Debug, Clone)]
pub struct History {
    capacity: usize,
    next_id: u64,
    entries: VecDeque<HistoryEntry>,
}

impl History {
    /// An empty history holding at most `capacity` entries (minimum 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_id: 1,
            entries: VecDeque::new(),
        }
    }

    /// Number of entries kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Append an entry and return its id.
    pub fn push(
        &mut self,
        at_ms: u64,
        source: Source,
        request: Request,
        url: String,
        response: Option<ResponseMeta>,
        error: Option<String>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(HistoryEntry {
            id,
            at_ms,
            source,
            request,
            url,
            response,
            error,
        });
        id
    }

    /// Look up an entry by id.
    pub fn get(&self, id: u64) -> Option<&HistoryEntry> {
        // Ids are increasing, so binary search the deque.
        let idx = self.entries.partition_point(|e| e.id < id);
        self.entries.get(idx).filter(|e| e.id == id)
    }

    /// Newest-first iterator.
    pub fn iter_newest(&self) -> impl Iterator<Item = &HistoryEntry> {
        self.entries.iter().rev()
    }

    /// Search, newest first.
    pub fn search(&self, q: &HistoryQuery) -> Vec<&HistoryEntry> {
        self.iter_newest().filter(|e| matches(e, q)).collect()
    }

    /// Search with the text syntax of [`HistoryQuery::parse`].
    pub fn search_str(&self, s: &str) -> Vec<&HistoryEntry> {
        self.search(&HistoryQuery::parse(s))
    }
}

fn source_matches(src: &Source, want: &str) -> bool {
    match src {
        Source::User => want == "user",
        Source::Runner => want == "runner",
        Source::Agent(name) => want == "agent" || name.to_ascii_lowercase() == want,
    }
}

fn matches(e: &HistoryEntry, q: &HistoryQuery) -> bool {
    if let Some(m) = &q.method
        && !e.request.method.eq_ignore_ascii_case(m)
    {
        return false;
    }
    if let Some(st) = q.status {
        let ok = match (st, &e.response) {
            (StatusFilter::Failed, r) => r.is_none(),
            (StatusFilter::Exact(c), Some(r)) => r.status == c,
            (StatusFilter::Class(c), Some(r)) => r.status / 100 == c,
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    if let Some(src) = &q.source
        && !source_matches(&e.source, src)
    {
        return false;
    }
    if q.terms.is_empty() {
        return true;
    }
    let mut hay = String::new();
    hay.push_str(&e.url);
    hay.push(' ');
    hay.push_str(&e.request.name);
    hay.push(' ');
    hay.push_str(&e.request.method);
    if let Some(r) = &e.response {
        hay.push_str(&format!(" {} {}", r.status, r.status_text));
    }
    if let Some(err) = &e.error {
        hay.push(' ');
        hay.push_str(err);
    }
    if let Source::Agent(n) = &e.source {
        hay.push(' ');
        hay.push_str(n);
    }
    let hay = hay.to_ascii_lowercase();
    q.terms.iter().all(|t| hay.contains(t.as_str()))
}
