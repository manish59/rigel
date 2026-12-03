//! Artifact storage: Postgres rows by default, or files under `RIGEL_ARTIFACT_DIR`.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::AppError;

/// Largest single artifact a runner may upload.
pub const MAX_ARTIFACT_BYTES: usize = 8 * 1024 * 1024;
/// Most artifacts per job attempt.
pub const MAX_ARTIFACTS: usize = 10;
/// Accepted artifact kinds.
pub const KINDS: &[&str] = &["json", "junit", "html", "log", "other"];

/// Directory for filesystem storage, from `RIGEL_ARTIFACT_DIR` (unset = database).
pub fn configured_dir() -> Option<PathBuf> {
    std::env::var_os("RIGEL_ARTIFACT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Hex SHA-256.
pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Default content type for a kind.
pub fn content_type(kind: &str) -> &'static str {
    match kind {
        "json" => "application/json",
        "junit" => "application/xml",
        "html" => "text/html; charset=utf-8",
        "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Artifact file names: no separators, no leading dot.
pub fn name_ok(n: &str) -> bool {
    (1..=100).contains(&n.len())
        && !n.starts_with('.')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Where the file of artifact `id` lives (ids are server-generated UUIDs).
pub fn path_for(dir: &Path, org: Uuid, job: Uuid, id: Uuid) -> PathBuf {
    dir.join(org.to_string())
        .join(job.to_string())
        .join(id.to_string())
}

/// Write an artifact file.
pub async fn write_file(path: &Path, data: &[u8]) -> Result<(), AppError> {
    if let Some(p) = path.parent() {
        tokio::fs::create_dir_all(p)
            .await
            .map_err(|e| AppError::Internal(format!("artifact dir: {e}")))?;
    }
    tokio::fs::write(path, data)
        .await
        .map_err(|e| AppError::Internal(format!("artifact write: {e}")))
}

/// Read an artifact file.
pub async fn read_file(path: &Path) -> Result<Vec<u8>, AppError> {
    tokio::fs::read(path)
        .await
        .map_err(|e| AppError::Internal(format!("artifact read: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_restricted() {
        assert!(name_ok("report.json"));
        for bad in ["", ".hidden", "a/b", "..", "a b", "x\\y"] {
            assert!(!name_ok(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn filesystem_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = path_for(d.path(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        write_file(&p, b"hello").await.unwrap();
        assert_eq!(read_file(&p).await.unwrap(), b"hello");
        assert_eq!(sha256_hex(b"hello").len(), 64);
    }
}
