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
    /// A new collection's folder exists and has files in it.
    #[error("{0} already exists and is not empty; choose another name or folder")]
    NotEmpty(PathBuf),
    /// The folder already holds a `rigel.toml`.
    #[error("{0} already contains a collection")]
    AlreadyCollection(PathBuf),
    /// A new collection's name is unusable.
    #[error("invalid collection name: {0}")]
    InvalidName(String),
    /// No starter template has this id.
    #[error("unknown template `{0}` (see `rigel new --list-templates`)")]
    UnknownTemplate(String),
}
