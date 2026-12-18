//! Pure, UI-independent view-model for the Agent Activity panel.
//!
//! Reads the bounded tail of `agent-history.jsonl` synchronously, tracks file
//! mtime/size so polling is a zero-read metadata check when unchanged, filters
//! entries by client/decision/error/search text, computes summary counts, and
//! formats secret-safe Markdown snippets for AI coding agents.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rigel_mcp::audit::{AuditEntry, read_recent_sync, rotated_log_path};
use rigel_mcp::redact::Redactor;

/// Default maximum number of recent entries loaded into the panel.
pub const DEFAULT_LIMIT: usize = 250;

/// Coarse classification of an audit entry's policy decision string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// Allowed without prompting.
    Allowed,
    /// Denied by policy, trust boundary, or unavailable confirmation.
    Denied,
    /// Required explicit user confirmation (approved, declined, or unavailable).
    Confirmed,
}

/// Classify `AuditEntry::decision` into `Allowed`, `Denied`, or `Confirmed`.
pub fn classify_decision(decision: &str) -> DecisionKind {
    let d = decision.trim();
    if d.starts_with("deny") || d.contains("; deny") {
        DecisionKind::Denied
    } else if d.starts_with("confirm") || d.contains("; confirm") {
        DecisionKind::Confirmed
    } else {
        DecisionKind::Allowed
    }
}

/// Short pill label for a decision (`allow`, `deny`, or `confirm`).
pub fn decision_pill_label(decision: &str) -> &'static str {
    match classify_decision(decision) {
        DecisionKind::Allowed => "allow",
        DecisionKind::Denied => "deny",
        DecisionKind::Confirmed => "confirm",
    }
}

/// True when the audit entry recorded an error.
pub fn is_error(entry: &AuditEntry) -> bool {
    entry.error.as_deref().is_some_and(|e| !e.trim().is_empty())
}

/// Decision filter for the activity list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecisionFilter {
    /// Show every decision.
    #[default]
    All,
    /// Show only allowed calls.
    Allowed,
    /// Show only denied calls.
    Denied,
    /// Show only calls that went through confirmation.
    Confirmed,
}

/// Active filter criteria for the Agent Activity list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    /// Filter to one MCP client name (`None` means all clients).
    pub client: Option<String>,
    /// Filter by policy decision class.
    pub decision: DecisionFilter,
    /// When true, show only entries that recorded an error.
    pub errors_only: bool,
    /// Case-insensitive substring search across tool, request, error, client, label, env, and decision.
    pub query: String,
}

impl ActivityFilter {
    /// True when no filter is restricting the list.
    pub fn is_default(&self) -> bool {
        self.client.is_none()
            && self.decision == DecisionFilter::All
            && !self.errors_only
            && self.query.trim().is_empty()
    }

    /// True if `entry` passes all active filters.
    pub fn matches(&self, entry: &AuditEntry) -> bool {
        if let Some(client) = &self.client
            && !entry.client.eq_ignore_ascii_case(client)
        {
            return false;
        }
        let kind = classify_decision(&entry.decision);
        match self.decision {
            DecisionFilter::All => {}
            DecisionFilter::Allowed if kind != DecisionKind::Allowed => return false,
            DecisionFilter::Denied if kind != DecisionKind::Denied => return false,
            DecisionFilter::Confirmed if kind != DecisionKind::Confirmed => return false,
            _ => {}
        }
        if self.errors_only && !is_error(entry) {
            return false;
        }
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let contains = |s: &str| s.to_ascii_lowercase().contains(&q);
        contains(&entry.tool)
            || entry.request.as_deref().is_some_and(contains)
            || entry.error.as_deref().is_some_and(contains)
            || contains(&entry.client)
            || entry.label.as_deref().is_some_and(contains)
            || entry.env.as_deref().is_some_and(contains)
            || contains(&entry.decision)
            || contains(&entry.session)
    }
}

/// Aggregate counters computed across the loaded audit entries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActivitySummary {
    /// Total loaded calls.
    pub total: usize,
    /// Calls whose decision was denied.
    pub denied: usize,
    /// Calls that recorded an error.
    pub errors: usize,
    /// Distinct non-empty MCP session IDs represented.
    pub sessions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogStamp {
    primary: Option<FileStamp>,
    rotated: Option<FileStamp>,
}

fn single_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn log_stamp(path: &Path) -> LogStamp {
    LogStamp {
        primary: single_stamp(path),
        rotated: single_stamp(&rotated_log_path(path)),
    }
}

/// Stateful, UI-independent model for the Agent Activity panel.
pub struct AgentActivityModel {
    path: PathBuf,
    limit: usize,
    stamp: Option<LogStamp>,
    /// Loaded entries, stored newest-first.
    entries: Vec<AuditEntry>,
    /// Active filters.
    pub filter: ActivityFilter,
}

impl AgentActivityModel {
    /// Create a model pointing at `path` with the default entry limit.
    pub fn new(path: PathBuf) -> Self {
        Self::with_limit(path, DEFAULT_LIMIT)
    }

    /// Create a model pointing at `path` with an explicit entry limit.
    pub fn with_limit(path: PathBuf, limit: usize) -> Self {
        Self {
            path,
            limit,
            stamp: None,
            entries: Vec::new(),
            filter: ActivityFilter::default(),
        }
    }

    /// Path to `agent-history.jsonl`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All loaded entries, newest first.
    pub fn entries(&self) -> &[AuditEntry] {
        &self.entries
    }

    /// Unconditionally reload entries from disk and update the cached file stamp.
    pub fn reload(&mut self) -> bool {
        let current_stamp = log_stamp(&self.path);
        let mut loaded = read_recent_sync(&self.path, self.limit);
        loaded.reverse();
        let changed = self.stamp.is_none() || self.entries != loaded;
        self.entries = loaded;
        self.stamp = Some(current_stamp);
        changed
    }

    /// Check file mtime/size first; only read and parse when the log changed
    /// (or on the very first load). Returns `true` if entries were refreshed.
    pub fn refresh_if_changed(&mut self) -> bool {
        let current_stamp = log_stamp(&self.path);
        if self.stamp == Some(current_stamp) {
            return false;
        }
        let mut loaded = read_recent_sync(&self.path, self.limit);
        loaded.reverse();
        self.entries = loaded;
        self.stamp = Some(current_stamp);
        true
    }

    /// Indices into [`Self::entries`] that match the current [`ActivityFilter`].
    pub fn filtered_indices(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| self.filter.matches(entry).then_some(ix))
            .collect()
    }

    /// Summary counts across all loaded entries.
    pub fn summary(&self) -> ActivitySummary {
        let mut denied = 0usize;
        let mut errors = 0usize;
        let mut sessions = HashSet::new();
        for e in &self.entries {
            if classify_decision(&e.decision) == DecisionKind::Denied {
                denied += 1;
            }
            if is_error(e) {
                errors += 1;
            }
            if !e.session.trim().is_empty() {
                sessions.insert(e.session.as_str());
            }
        }
        ActivitySummary {
            total: self.entries.len(),
            denied,
            errors,
            sessions: sessions.len(),
        }
    }

    /// Sorted distinct non-empty MCP client names present in loaded entries.
    pub fn clients(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for e in &self.entries {
            let c = e.client.trim();
            if !c.is_empty() {
                set.insert(c.to_owned());
            }
        }
        set.into_iter().collect()
    }

    /// Reset all filters back to their defaults.
    pub fn clear_filters(&mut self) {
        self.filter = ActivityFilter::default();
    }
}

/// Format a human-readable relative timestamp (`just now`, `12s ago`, `4m ago`,
/// `2h ago`, or `Today HH:MM` / `Yesterday HH:MM` / `YYYY-MM-DD HH:MM`).
pub fn relative_time(ts_ms: u64, now_ms: u64, tz_offset_min: i32) -> String {
    if ts_ms == 0 {
        return "—".to_owned();
    }
    if now_ms >= ts_ms {
        let diff = now_ms - ts_ms;
        if diff < 5_000 {
            return "just now".to_owned();
        }
        if diff < 60_000 {
            return format!("{}s ago", diff / 1_000);
        }
        if diff < 3_600_000 {
            return format!("{}m ago", diff / 60_000);
        }
        if diff < 86_400_000 {
            return format!("{}h ago", diff / 3_600_000);
        }
    }
    crate::panels::runs::model::fmt_when(ts_ms, now_ms, tz_offset_min)
}

/// Compact byte-count formatting (`0 B`, `512 B`, `1.4 KB`, `2.1 MB`).
pub fn format_bytes(bytes: usize) -> String {
    crate::model::human_size(bytes as u64)
}

/// Compact duration formatting (`12 ms`, `1.2 s`, `2 m 05 s`).
pub fn format_duration(ms: u64) -> String {
    crate::panels::runs::model::fmt_duration(ms)
}

/// Format one [`AuditEntry`] as a compact, secret-safe Markdown packet ready to
/// paste into an AI coding agent (Claude Code, Cursor, Codex, Antigravity).
pub fn format_entry_for_agent(entry: &AuditEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("### Rigel MCP Call: `{}`\n", entry.tool));

    let client = if entry.client.trim().is_empty() {
        "unknown"
    } else {
        entry.client.trim()
    };
    if entry.client_version.trim().is_empty() {
        out.push_str(&format!("- **Client:** `{client}`"));
    } else {
        out.push_str(&format!(
            "- **Client:** `{client}` `{}`",
            entry.client_version.trim()
        ));
    }
    if !entry.session.trim().is_empty() {
        out.push_str(&format!(" (session `{}`)", entry.session.trim()));
    }
    out.push('\n');

    if let Some(req) = entry.request.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("- **Request:** `{req}`\n"));
    }
    if let Some(env) = entry.env.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("- **Environment:** `{env}`\n"));
    }
    out.push_str(&format!("- **Decision:** `{}`\n", entry.decision));
    if let Some(status) = entry.status {
        out.push_str(&format!("- **HTTP Status:** `{status}`\n"));
    }
    out.push_str(&format!(
        "- **Timing / Output:** `{}` · `{}`\n",
        format_duration(entry.duration_ms),
        format_bytes(entry.bytes_returned)
    ));
    out.push_str(&format!("- **Timestamp (ms):** `{}`\n", entry.ts_ms));

    if let Some(err) = entry.error.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("- **Error:**\n```text\n");
        out.push_str(err.trim());
        out.push_str("\n```\n");
    }

    // Defence-in-depth pattern scrubbing in case any log entry contains an unmasked token.
    Redactor::new().mask(&out).into_owned()
}
