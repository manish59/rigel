use std::path::PathBuf;

use rigel_model::fs::FsError;
use thiserror::Error;

/// Errors from this crate. Corrupt caches never surface here; they fall back.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// Reading or parsing the collection failed (same errors as `rigel-model`).
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Writing a cache file failed.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Encoding a cache or session file failed.
    #[error("encode {what}: {message}")]
    Encode { what: &'static str, message: String },
}
