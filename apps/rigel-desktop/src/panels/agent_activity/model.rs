//! Pure, UI-independent view-model for the Agent Activity panel.
//!
//! Reads the bounded tail of `agent-history.jsonl` (incrementally by byte
//! offset when appended, or via full bounded tail on first load / rotation /
//! truncation), scrubs secret patterns once on ingest so screen and Copy stay
//! identically redacted, filters entries by client/decision/error/search text,
//! computes summary counts, validates workspace-contained request paths, and
//! formats secret-safe Markdown snippets for AI coding agents.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use rigel_mcp::audit::{AuditEntry, read_recent_sync, rotated_log_path};
use rigel_mcp::redact::Redactor;

/// Default maximum number of recent entries loaded into the panel.
pub const DEFAULT_LIMIT: usize = 250;

/// Maximum incremental byte delta read in one poll before falling back to a full bounded tail read.
const MAX_INCREMENTAL_BYTES: u64 = 1024 * 1024;

/// Chunk size when scanning backwards past a huge unterminated trailing line.
const BACKSCAN_CHUNK_BYTES: u64 = 4096;

/// Coarse classification of an audit entry's policy decision string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// Allowed without prompting.
    Allowed,
    /// Denied by policy, trust boundary, declined confirmation, or unavailable confirmation.
    Denied,
    /// Required explicit user confirmation and was approved.
    Confirmed,
}

/// Classify `AuditEntry::decision` into `Allowed`, `Denied`, or `Confirmed`.
///
/// Any `deny` step, as well as any declined or unavailable confirmation
/// (`confirm: declined`, `confirm: unavailable`, `confirm: agent write declined`),
/// classifies as [`DecisionKind::Denied`] because the call did not run.
pub fn classify_decision(decision: &str) -> DecisionKind {
    let mut saw_approved_confirm = false;
    for step in decision.split(';') {
        let s = step.trim().to_ascii_lowercase();
        if s.starts_with("deny") {
            return DecisionKind::Denied;
        }
        if s.starts_with("confirm") {
            if s.contains("declined") || s.contains("unavailable") || s.contains("denied") {
                return DecisionKind::Denied;
            }
            saw_approved_confirm = true;
        }
    }
    if saw_approved_confirm {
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

/// Scrub potential secret patterns from agent-visible fields once on ingest so
/// both the on-screen UI and clipboard Copy output stay consistently redacted.
pub fn sanitize_entry(entry: &mut AuditEntry) {
    let redactor = Redactor::new();
    if let Some(err) = entry.error.as_deref()
        && let Cow::Owned(s) = redactor.mask(err)
    {
        entry.error = Some(s);
    }
    if let Some(req) = entry.request.as_deref()
        && let Cow::Owned(s) = redactor.mask(req)
    {
        entry.request = Some(s);
    }
    if let Cow::Owned(s) = redactor.mask(&entry.decision) {
        entry.decision = s;
    }
}

/// Stable identity for an [`AuditEntry`] across refreshes so an expanded row
/// stays pinned to the same call when newer entries arrive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntryKey {
    /// Unix timestamp in ms.
    pub ts_ms: u64,
    /// MCP session id.
    pub session: String,
    /// Tool name.
    pub tool: String,
    /// Request path/name, if any.
    pub request: Option<String>,
    /// Policy decision string.
    pub decision: String,
    /// Call duration in ms.
    pub duration_ms: u64,
    /// Returned byte count.
    pub bytes_returned: usize,
}

impl EntryKey {
    /// Derive a stable key from an [`AuditEntry`].
    pub fn of(entry: &AuditEntry) -> Self {
        Self {
            ts_ms: entry.ts_ms,
            session: entry.session.clone(),
            tool: entry.tool.clone(),
            request: entry.request.clone(),
            decision: entry.decision.clone(),
            duration_ms: entry.duration_ms,
            bytes_returned: entry.bytes_returned,
        }
    }
}

/// Validate that `candidate` is a clean, workspace-relative Rigel item path
/// (no leading slash/backslash, no drive prefix, no `..`, no NUL bytes, and a
/// recognized Rigel item file name).
pub fn is_safe_relative_item_path(candidate: &str) -> Option<PathBuf> {
    let candidate = candidate.trim();
    if candidate.is_empty()
        || candidate.contains('\0')
        || candidate.starts_with('/')
        || candidate.starts_with('\\')
    {
        return None;
    }
    let mut rel = PathBuf::new();
    let mut has_normal = false;
    for comp in Path::new(candidate).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() || s.contains('\\') {
                    return None;
                }
                rel.push(seg);
                has_normal = true;
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return None,
        }
    }
    if !has_normal {
        return None;
    }
    let file_name = rel.file_name()?.to_str()?;
    if !rigel_model::fs::is_item_file(file_name) {
        return None;
    }
    Some(rel)
}

/// Safely resolve an agent-supplied `candidate` request path within `root`.
///
/// Rejects absolute paths, `..` traversal, non-item files, and any symlink or
/// canonical target that escapes `root` or points to a non-item file. Returns
/// the canonical `/`-separated path relative to `root`.
pub fn resolve_safe_workspace_request(root: &Path, candidate: &str) -> Option<String> {
    let rel = is_safe_relative_item_path(candidate)?;
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_target = std::fs::canonicalize(root.join(&rel)).ok()?;
    if !canon_target.starts_with(&canon_root)
        || canon_target == canon_root
        || !canon_target.is_file()
    {
        return None;
    }
    let target_name = canon_target.file_name()?.to_str()?;
    if !rigel_model::fs::is_item_file(target_name) {
        return None;
    }
    let stripped = canon_target.strip_prefix(&canon_root).ok()?;
    let mut parts = Vec::new();
    for comp in stripped.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_str()?.to_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Decision filter for the activity list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecisionFilter {
    /// Show every decision.
    #[default]
    All,
    /// Show only allowed calls.
    Allowed,
    /// Show only denied calls (including declined/unavailable confirmations).
    Denied,
    /// Show only approved confirmation calls.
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
    /// Calls whose decision was denied (including declined/unavailable confirmations).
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

/// Snapshot of the audit log's file metadata and last parsed byte offset so
/// background polling only reads newly appended bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogCursor {
    primary: Option<FileStamp>,
    rotated: Option<FileStamp>,
    /// Byte offset in the primary file aligned to the end of the last complete `\n` parsed.
    parsed_offset: u64,
}

/// Result produced by a background poll of `agent-history.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub enum PollUpdate {
    /// Full replacement snapshot (newest-first, sanitized).
    Snapshot {
        /// Loaded entries, newest first.
        entries: Vec<AuditEntry>,
        /// Updated cursor for subsequent incremental polls.
        cursor: LogCursor,
    },
    /// Newly appended entries since `base` (newest-first, sanitized).
    Append {
        /// Cursor this delta was computed against; stale appends are ignored if the
        /// model's cursor moved meanwhile (e.g. a concurrent manual Refresh).
        base: LogCursor,
        /// Newly appended entries, newest first.
        new_entries: Vec<AuditEntry>,
        /// Updated cursor for subsequent incremental polls.
        cursor: LogCursor,
    },
}

fn single_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Scan backwards in chunks from `end` until a `\n` byte is found or offset `0` is reached.
/// Returns the byte offset immediately after that `\n` (or `0` if none exists).
fn scan_back_to_newline(f: &mut std::fs::File, mut end: u64) -> u64 {
    let mut buf = vec![0u8; BACKSCAN_CHUNK_BYTES as usize];
    while end > 0 {
        let chunk = end.min(BACKSCAN_CHUNK_BYTES);
        let start = end - chunk;
        if f.seek(SeekFrom::Start(start)).is_err() {
            return 0;
        }
        let slice = &mut buf[..chunk as usize];
        if f.read_exact(slice).is_err() {
            return 0;
        }
        if let Some(pos) = slice.iter().rposition(|&b| b == b'\n') {
            return start + pos as u64 + 1;
        }
        end = start;
    }
    0
}

/// Read the bounded tail of the primary audit file in a single open+read, returning
/// `(chronological_sanitized_entries, reached_start, primary_stamp, parsed_offset)`.
///
/// Computing `parsed_offset` directly from the bytes actually read guarantees that any
/// entry appended between `metadata()` and `read_to_end()` is counted in `parsed_offset`
/// and never duplicated on the next incremental poll, and any unterminated trailing line
/// of arbitrary length is left unconsumed for the next poll.
fn read_primary_snapshot(
    path: &Path,
    max_bytes: u64,
) -> (Vec<AuditEntry>, bool, Option<FileStamp>, u64) {
    let Ok(mut f) = std::fs::File::open(path) else {
        return (Vec::new(), true, None, 0);
    };
    let meta = f.metadata().ok();
    let meta_len = meta.as_ref().map_or(0, |m| m.len());
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let from = meta_len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return (
            Vec::new(),
            false,
            Some(FileStamp {
                modified,
                len: meta_len,
            }),
            0,
        );
    }
    let mut raw = Vec::new();
    if f.by_ref().take(max_bytes).read_to_end(&mut raw).is_err() {
        return (
            Vec::new(),
            false,
            Some(FileStamp {
                modified,
                len: meta_len,
            }),
            0,
        );
    }
    let read_end = from + raw.len() as u64;
    let stamp = Some(FileStamp {
        modified,
        len: meta_len.max(read_end),
    });

    let Some(last_nl) = raw.iter().rposition(|&b| b == b'\n') else {
        // No newline in the read window: keep `parsed_offset` at the previous newline
        // (or 0) so an arbitrarily long partial trailing line is parsed once completed.
        let parsed_offset = if from == 0 {
            0
        } else {
            scan_back_to_newline(&mut f, from)
        };
        return (Vec::new(), from == 0, stamp, parsed_offset);
    };

    let consumed = last_nl + 1;
    let parsed_offset = from + consumed as u64;
    let mut text = String::from_utf8_lossy(&raw[..consumed]).into_owned();
    if from > 0 {
        // Drop the partial first line when we sought into the middle of the file.
        text = text
            .split_once('\n')
            .map_or_else(String::new, |(_, r)| r.to_owned());
    }
    let entries = text
        .lines()
        .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
        .map(|mut e| {
            sanitize_entry(&mut e);
            e
        })
        .collect();
    (entries, from == 0, stamp, parsed_offset)
}

/// Read newly appended complete lines starting at `offset`, returning
/// `(sanitized_entries_newest_first, new_parsed_offset, bytes_read)`.
fn read_appended_lines(
    path: &Path,
    offset: u64,
    max_bytes: u64,
) -> Option<(Vec<AuditEntry>, u64, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut raw = Vec::new();
    f.take(max_bytes).read_to_end(&mut raw).ok()?;
    let bytes_read = raw.len() as u64;
    let Some(last_nl) = raw.iter().rposition(|&b| b == b'\n') else {
        // Only a partial line has been written so far; wait for the newline.
        return Some((Vec::new(), offset, bytes_read));
    };
    let consumed = last_nl + 1;
    let text = String::from_utf8_lossy(&raw[..consumed]);
    let mut entries: Vec<AuditEntry> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
        .map(|mut e| {
            sanitize_entry(&mut e);
            e
        })
        .collect();
    entries.reverse();
    Some((entries, offset + consumed as u64, bytes_read))
}

/// Poll `path` off-thread without touching any UI state.
///
/// Returns `None` when both the primary and rotated file metadata are unchanged.
/// When the primary file only grew by `<= 1 MiB` and did not rotate, reads and
/// parses strictly the newly appended bytes; otherwise performs a single-open
/// bounded tail snapshot read.
pub fn poll_log_incremental(
    path: &Path,
    limit: usize,
    prev: Option<LogCursor>,
) -> Option<PollUpdate> {
    let cur_primary = single_stamp(path);
    let cur_rotated = single_stamp(&rotated_log_path(path));

    if let Some(prev) = prev {
        if prev.primary == cur_primary && prev.rotated == cur_rotated {
            return None;
        }
        if prev.rotated == cur_rotated
            && let (Some(p_prev), Some(p_cur)) = (prev.primary, cur_primary)
            && p_cur.len >= p_prev.len
            && p_cur.len > prev.parsed_offset
            && (p_cur.len - prev.parsed_offset) <= MAX_INCREMENTAL_BYTES
            && let Some((new_entries, next_offset, bytes_read)) =
                read_appended_lines(path, prev.parsed_offset, MAX_INCREMENTAL_BYTES)
        {
            let actual_len = p_cur.len.max(prev.parsed_offset + bytes_read);
            return Some(PollUpdate::Append {
                base: prev,
                new_entries,
                cursor: LogCursor {
                    primary: Some(FileStamp {
                        modified: p_cur.modified,
                        len: actual_len,
                    }),
                    rotated: cur_rotated,
                    parsed_offset: next_offset,
                },
            });
        }
    }

    let (mut loaded, reached_start, primary_stamp, parsed_offset) = if limit == 0 {
        (Vec::new(), true, cur_primary, 0)
    } else {
        read_primary_snapshot(path, MAX_INCREMENTAL_BYTES)
    };
    if loaded.len() >= limit {
        let skip = loaded.len() - limit;
        loaded.drain(..skip);
    } else if reached_start && limit > 0 {
        let need = limit - loaded.len();
        let rotated = rotated_log_path(path);
        let mut older = read_recent_sync(&rotated, need);
        for e in &mut older {
            sanitize_entry(e);
        }
        if !older.is_empty() {
            older.extend(loaded);
            loaded = older;
        }
    }
    loaded.reverse();
    Some(PollUpdate::Snapshot {
        entries: loaded,
        cursor: LogCursor {
            primary: primary_stamp,
            rotated: cur_rotated,
            parsed_offset,
        },
    })
}

/// Stateful, UI-independent model for the Agent Activity panel.
pub struct AgentActivityModel {
    path: PathBuf,
    limit: usize,
    cursor: Option<LogCursor>,
    /// Loaded entries, stored newest-first and already sanitized.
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
            cursor: None,
            entries: Vec::new(),
            filter: ActivityFilter::default(),
        }
    }

    /// Path to `agent-history.jsonl`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Maximum number of recent entries kept in memory.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Current file cursor for passing to background [`poll_log_incremental`].
    pub fn cursor(&self) -> Option<LogCursor> {
        self.cursor
    }

    /// All loaded entries, newest first.
    pub fn entries(&self) -> &[AuditEntry] {
        &self.entries
    }

    /// Apply a [`PollUpdate`] produced by [`poll_log_incremental`]. Returns `true`
    /// if the visible entry list changed (or on the initial snapshot load).
    pub fn apply_update(&mut self, update: PollUpdate) -> bool {
        match update {
            PollUpdate::Snapshot { entries, cursor } => {
                let changed = self.cursor.is_none() || self.entries != entries;
                self.entries = entries;
                self.cursor = Some(cursor);
                changed
            }
            PollUpdate::Append {
                base,
                mut new_entries,
                cursor,
            } => {
                if self.cursor != Some(base) {
                    return false;
                }
                self.cursor = Some(cursor);
                if new_entries.is_empty() {
                    return false;
                }
                new_entries.append(&mut self.entries);
                new_entries.truncate(self.limit);
                self.entries = new_entries;
                true
            }
        }
    }

    /// Unconditionally reload entries from disk and reset the cached file cursor.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reload(&mut self) -> bool {
        match poll_log_incremental(&self.path, self.limit, None) {
            Some(upd) => self.apply_update(upd),
            None => false,
        }
    }

    /// Check file mtime/size first; only read newly appended bytes (or full tail
    /// on first load/rotation/shrink). Returns `true` if entries changed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn refresh_if_changed(&mut self) -> bool {
        match poll_log_incremental(&self.path, self.limit, self.cursor) {
            Some(upd) => self.apply_update(upd),
            None => false,
        }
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

    // Defence-in-depth pattern scrubbing in case an unsanitized entry is passed directly.
    Redactor::new().mask(&out).into_owned()
}
