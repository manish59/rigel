//! Append-only JSONL history of every agent tool call.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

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

/// Writer/reader for the history file.
#[derive(Debug, Clone)]
pub struct Audit {
    path: PathBuf,
}

impl Audit {
    /// History at `<dir>/agent-history.jsonl`.
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("agent-history.jsonl"),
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
}
