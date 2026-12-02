//! Plugin errors.

/// Errors from loading, installing or calling a plugin.
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// The manifest is missing, unparsable or invalid.
    #[error("invalid plugin manifest: {0}")]
    Manifest(String),
    /// The `.wasm` hash does not match the expected one.
    #[error("sha256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch {
        /// Expected hex digest.
        expected: String,
        /// Actual hex digest.
        actual: String,
    },
    /// A URL install without `--sha256`.
    #[error("refusing to install from a URL without --sha256 (no blind downloads)")]
    MissingSha256,
    /// No plugin with this id.
    #[error("no plugin `{0}` is installed")]
    NotFound(String),
    /// The plugin does not implement the requested kind.
    #[error("plugin `{id}` does not provide `{kind}`")]
    WrongKind {
        /// Plugin id.
        id: String,
        /// Requested kind.
        kind: &'static str,
    },
    /// Compiling or linking the component failed.
    #[error("plugin `{id}` could not be loaded: {message}")]
    Load {
        /// Plugin id.
        id: String,
        /// Details.
        message: String,
    },
    /// The plugin trapped, ran out of fuel or time, or hit its memory cap.
    #[error("plugin `{id}` failed: {message}")]
    Trap {
        /// Plugin id.
        id: String,
        /// Details.
        message: String,
    },
    /// The plugin returned an error from one of its functions.
    #[error("plugin `{id}`: {message}")]
    Guest {
        /// Plugin id.
        id: String,
        /// The plugin's message.
        message: String,
    },
    /// A capability was not granted.
    #[error("capability not granted: {0}")]
    Denied(String),
    /// A download failed.
    #[error("download failed: {0}")]
    Download(String),
    /// File I/O failed.
    #[error("io: {0}")]
    Io(String),
}

impl From<std::io::Error> for PluginError {
    fn from(e: std::io::Error) -> Self {
        PluginError::Io(e.to_string())
    }
}
