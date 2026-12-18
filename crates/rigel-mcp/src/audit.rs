//! Append-only JSONL history of every agent tool call.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Filename of the append-only agent audit log inside the app data directory.
pub const AUDIT_LOG_FILENAME: &str = "agent-history.jsonl";
/// The log is rotated to `agent-history.jsonl.1` beyond this size.
const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
/// `history` reads at most this many bytes from the end of the log.
const TAIL_READ_BYTES: u64 = 1024 * 1024;
/// Longest agent-controlled string kept in one entry.
const MAX_FIELD_CHARS: usize = 200;

fn clip_field(s: &str) -> String {
    if s.chars().count() <= MAX_FIELD_CHARS {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(MAX_FIELD_CHARS).collect();
        t.push('…');
        t
    }
}

/// One line of `agent-history.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditEntry {
    /// Unix time in milliseconds.
    pub ts_ms: u64,
    /// MCP client name from the `initialize` handshake (`clientInfo.name`).
    #[serde(default)]
    pub client: String,
    /// MCP client version from the handshake (`clientInfo.version`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_version: String,
    /// Random id of the MCP session that made the call (new per connection).
    #[serde(default)]
    pub session: String,
    /// Display name the client reported about itself (`clientInfo.title`).
    /// Self-reported and unauthenticated; never used to filter or trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Tool name.
    pub tool: String,
    /// Request path or name, when the tool concerns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// Environment name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// HTTP status, when a request was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Wall time of the call.
    pub duration_ms: u64,
    /// Bytes of tool output handed to the model.
    pub bytes_returned: usize,
    /// `allow`, `deny: <reason>`, `confirm: approved|declined|unavailable`.
    pub decision: String,
    /// Error text (already masked), if the call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Current time as unix milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Default path of the agent audit log inside `app_data_dir`.
pub fn default_log_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(AUDIT_LOG_FILENAME)
}

/// Path of the rotated backup file (`<path>.1`) for an audit log.
pub fn rotated_log_path(path: &Path) -> PathBuf {
    let mut old = path.as_os_str().to_os_string();
    old.push(".1");
    PathBuf::from(old)
}

/// Read up to `max_bytes` from the end of `path` and parse valid [`AuditEntry`] lines.
///
/// Returns `(entries, reached_start)` where `reached_start` is `true` when the file was read
/// from byte offset 0 (including when the file does not exist).
fn read_tail_entries_bounded(path: &Path, max_bytes: u64) -> (Vec<AuditEntry>, bool) {
    let Ok(mut f) = std::fs::File::open(path) else {
        return (Vec::new(), true);
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return (Vec::new(), false);
    }
    let mut raw = Vec::new();
    if f.take(max_bytes).read_to_end(&mut raw).is_err() {
        return (Vec::new(), false);
    }
    let mut text = String::from_utf8_lossy(&raw).into_owned();
    if from > 0 {
        // Drop the partial first line when we sought into the middle of the file.
        text = text
            .split_once('\n')
            .map_or_else(String::new, |(_, r)| r.to_owned());
    }
    let entries = text
        .lines()
        .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
        .collect();
    (entries, from == 0)
}

fn read_recent_sync_bounded(path: &Path, limit: usize, max_bytes: u64) -> Vec<AuditEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let (mut current, reached_start) = read_tail_entries_bounded(path, max_bytes);
    if current.len() >= limit {
        let skip = current.len() - limit;
        current.drain(..skip);
        return current;
    }
    if !reached_start {
        // Active file exceeded `max_bytes`; do not splice `.1` across an unread gap.
        return current;
    }
    let rotated = rotated_log_path(path);
    let (mut older, _) = read_tail_entries_bounded(&rotated, max_bytes);
    if older.is_empty() {
        return current;
    }
    let need = limit - current.len();
    let skip = older.len().saturating_sub(need);
    older.drain(..skip);
    older.extend(current);
    older
}

/// Synchronously read up to the last `limit` audit entries from `path` (chronological order,
/// oldest to newest, matching [`Audit::tail`]).
///
/// Reads are bounded to the tail of the file (`TAIL_READ_BYTES`), missing files return an empty
/// list, malformed JSON lines are skipped gracefully, and if the entire active file was read from
/// offset 0 and has fewer than `limit` entries, the rotated `.1` backup (when present) is
/// consulted for older entries.
pub fn read_recent_sync(path: &Path, limit: usize) -> Vec<AuditEntry> {
    read_recent_sync_bounded(path, limit, TAIL_READ_BYTES)
}

/// Writer/reader for the history file.
#[derive(Debug, Clone)]
pub struct Audit {
    path: PathBuf,
}

impl Audit {
    /// History at `<dir>/agent-history.jsonl`.
    pub fn new(dir: &Path) -> Self {
        Self {
            path: default_log_path(dir),
        }
    }

    /// Where the file lives.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one entry. Best effort: auditing never fails a tool call, but
    /// a failure is reported on stderr.
    pub async fn append(&self, entry: &AuditEntry) {
        let mut entry = entry.clone();
        entry.client = clip_field(&entry.client);
        entry.client_version = clip_field(&entry.client_version);
        entry.session = clip_field(&entry.session);
        entry.label = entry.label.as_deref().map(clip_field);
        entry.request = entry.request.as_deref().map(clip_field);
        entry.env = entry.env.as_deref().map(clip_field);
        entry.decision = clip_field(&entry.decision);
        let Ok(mut line) = serde_json::to_string(&entry) else {
            return;
        };
        line.push('\n');
        if let Some(dir) = self.path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        let res = async {
            if tokio::fs::metadata(&self.path)
                .await
                .is_ok_and(|m| m.len() > MAX_LOG_BYTES)
            {
                let mut old = self.path.clone().into_os_string();
                old.push(".1");
                let _ = tokio::fs::rename(&self.path, old).await;
            }
            let mut opts = tokio::fs::OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            opts.mode(0o600);
            let mut f = opts.open(&self.path).await?;
            // One write call per line keeps lines intact under O_APPEND.
            f.write_all(line.as_bytes()).await?;
            f.flush().await
        }
        .await;
        if let Err(e) = res {
            eprintln!(
                "rigel-mcp: cannot write audit log {}: {e}",
                self.path.display()
            );
        }
    }

    /// The last `n` entries, optionally only those of one session.
    pub async fn tail(&self, n: usize, session: Option<&str>) -> Vec<AuditEntry> {
        let Ok(mut f) = tokio::fs::File::open(&self.path).await else {
            return vec![];
        };
        let len = f.metadata().await.map_or(0, |m| m.len());
        let from = len.saturating_sub(TAIL_READ_BYTES);
        if f.seek(std::io::SeekFrom::Start(from)).await.is_err() {
            return vec![];
        }
        let mut raw = Vec::new();
        if f.take(TAIL_READ_BYTES).read_to_end(&mut raw).await.is_err() {
            return vec![];
        }
        let mut text = String::from_utf8_lossy(&raw).into_owned();
        if from > 0 {
            // Drop the partial first line.
            text = text
                .split_once('\n')
                .map_or_else(String::new, |(_, r)| r.to_owned());
        }
        let mut out: Vec<AuditEntry> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
            .filter(|e| session.is_none_or(|s| e.session == s))
            .collect();
        let skip = out.len().saturating_sub(n);
        out.drain(..skip);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(client: &str, session: &str, label: Option<&str>) -> AuditEntry {
        AuditEntry {
            ts_ms: 1,
            client: client.into(),
            client_version: "1.2.3".into(),
            session: session.into(),
            label: label.map(Into::into),
            tool: "list_requests".into(),
            request: None,
            env: None,
            status: None,
            duration_ms: 0,
            bytes_returned: 0,
            decision: "allow".into(),
            error: None,
        }
    }

    #[tokio::test]
    async fn records_client_session_and_label_separately() {
        let dir = tempfile::tempdir().unwrap();
        let a = Audit::new(dir.path());
        a.append(&entry("claude-code", "s1", Some("totally-trusted-admin")))
            .await;
        a.append(&entry("cursor", "s2", None)).await;
        let all = a.tail(10, None).await;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].client, "claude-code");
        assert_eq!(all[0].client_version, "1.2.3");
        assert_eq!(all[0].label.as_deref(), Some("totally-trusted-admin"));
        let mine = a.tail(10, Some("s2")).await;
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].client, "cursor");
        assert!(mine[0].label.is_none());
        let raw = std::fs::read_to_string(a.path()).unwrap();
        assert!(!raw.lines().nth(1).unwrap().contains("label"));
    }

    #[test]
    fn default_log_path_appends_filename() {
        let dir = Path::new("/tmp/rigel-data");
        assert_eq!(
            default_log_path(dir),
            PathBuf::from("/tmp/rigel-data/agent-history.jsonl")
        );
        assert_eq!(
            rotated_log_path(&default_log_path(dir)),
            PathBuf::from("/tmp/rigel-data/agent-history.jsonl.1")
        );
    }

    #[test]
    fn read_recent_sync_missing_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_log_path(dir.path());
        assert!(read_recent_sync(&path, 50).is_empty());
        assert!(read_recent_sync(&path, 0).is_empty());
    }

    #[test]
    fn read_recent_sync_skips_malformed_lines_and_honors_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_log_path(dir.path());
        let mut e1 = entry("claude-code", "s1", None);
        e1.ts_ms = 100;
        let mut e2 = entry("cursor", "s2", Some("dev"));
        e2.ts_ms = 200;
        let mut e3 = entry("antigravity", "s3", None);
        e3.ts_ms = 300;
        let content = format!(
            "{}\nnot valid json\n\n{}\n{{\"broken\":true}}\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            serde_json::to_string(&e2).unwrap(),
            serde_json::to_string(&e3).unwrap(),
        );
        std::fs::write(&path, content).unwrap();

        let all = read_recent_sync(&path, 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].ts_ms, 100);
        assert_eq!(all[1].ts_ms, 200);
        assert_eq!(all[2].ts_ms, 300);

        let last_two = read_recent_sync(&path, 2);
        assert_eq!(last_two.len(), 2);
        assert_eq!(last_two[0].ts_ms, 200);
        assert_eq!(last_two[1].ts_ms, 300);

        assert!(read_recent_sync(&path, 0).is_empty());
    }

    #[test]
    fn read_recent_sync_reads_rotated_file_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_log_path(dir.path());
        let rotated = rotated_log_path(&path);

        let mut old1 = entry("claude-code", "s1", None);
        old1.ts_ms = 10;
        let mut old2 = entry("claude-code", "s1", None);
        old2.ts_ms = 20;
        let mut cur1 = entry("cursor", "s2", None);
        cur1.ts_ms = 30;

        std::fs::write(
            &rotated,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&old1).unwrap(),
                serde_json::to_string(&old2).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string(&cur1).unwrap()),
        )
        .unwrap();

        let two = read_recent_sync(&path, 2);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0].ts_ms, 20);
        assert_eq!(two[1].ts_ms, 30);

        let five = read_recent_sync(&path, 5);
        assert_eq!(five.len(), 3);
        assert_eq!(five[0].ts_ms, 10);
        assert_eq!(five[1].ts_ms, 20);
        assert_eq!(five[2].ts_ms, 30);

        // When current file alone satisfies limit, rotated file is not needed.
        let one = read_recent_sync(&path, 1);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].ts_ms, 30);
    }

    #[test]
    fn read_tail_bounded_drops_partial_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_log_path(dir.path());
        let mut lines = String::new();
        for i in 1..=20u64 {
            let mut e = entry("claude-code", "s1", None);
            e.ts_ms = i;
            e.request = Some(format!("folder/request-{i:02}.toml"));
            lines.push_str(&serde_json::to_string(&e).unwrap());
            lines.push('\n');
        }
        std::fs::write(&path, &lines).unwrap();
        // Bound read to roughly the last ~400 bytes so `from > 0` lands mid-line.
        let (tail, reached_start) = read_tail_entries_bounded(&path, 400);
        assert!(!reached_start);
        assert!(!tail.is_empty());
        assert!(tail.len() < 20);
        assert_eq!(tail.last().unwrap().ts_ms, 20);
        // Strictly monotonic, no corrupted partial entry.
        for w in tail.windows(2) {
            assert_eq!(w[0].ts_ms + 1, w[1].ts_ms);
        }
    }

    #[test]
    fn read_recent_sync_does_not_splice_rotated_when_active_exceeds_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_log_path(dir.path());
        let rotated = rotated_log_path(&path);

        let mut old1 = entry("claude-code", "s0", None);
        old1.ts_ms = 1;
        let mut old2 = entry("claude-code", "s0", None);
        old2.ts_ms = 2;
        std::fs::write(
            &rotated,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&old1).unwrap(),
                serde_json::to_string(&old2).unwrap()
            ),
        )
        .unwrap();

        let mut active = String::new();
        for i in 10..=29u64 {
            let mut e = entry("cursor", "s1", None);
            e.ts_ms = i;
            e.request = Some(format!("folder/request-{i:02}.toml"));
            active.push_str(&serde_json::to_string(&e).unwrap());
            active.push('\n');
        }
        std::fs::write(&path, &active).unwrap();

        // Active file is much larger than 400 bytes, so `from > 0` and fewer than `limit=10`
        // entries fit in the tail window. `.1` MUST NOT be spliced across the unread gap.
        let got = read_recent_sync_bounded(&path, 10, 400);
        assert!(!got.is_empty());
        assert!(got.len() < 10);
        assert!(
            got.iter().all(|e| e.ts_ms >= 10),
            "must not include rotated entries across an unread gap: {got:?}"
        );
        assert_eq!(got.last().unwrap().ts_ms, 29);
    }
}
