//! Append-only JSONL history of every agent tool call.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

/// One line of `agent-history.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditEntry {
    /// Unix time in milliseconds.
    pub ts_ms: u64,
    /// MCP client name from `initialize`.
    pub agent: String,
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
        let Ok(mut line) = serde_json::to_string(entry) else {
            return;
        };
        line.push('\n');
        if let Some(dir) = self.path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        let res = async {
            let mut f = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .await?;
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

    /// The last `n` entries, optionally only those of one agent.
    pub async fn tail(&self, n: usize, agent: Option<&str>) -> Vec<AuditEntry> {
        let Ok(text) = tokio::fs::read_to_string(&self.path).await else {
            return vec![];
        };
        let mut out: Vec<AuditEntry> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
            .filter(|e| agent.is_none_or(|a| e.agent == a))
            .collect();
        let skip = out.len().saturating_sub(n);
        out.drain(..skip);
        out
    }
}
