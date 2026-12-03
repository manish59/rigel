//! Signed self-update for Rigel (ADR 0018). No GUI code: the desktop app and the CLI
//! drive it.
//!
//! The flow: [`check::check`] fetches `latest-<channel>.json` and its detached `.sig`,
//! verifies the Ed25519 signature with a compiled-in key ([`keys`]), validates the
//! manifest ([`manifest`]) and decides whether this build should update, honoring the
//! managed policy ([`policy`]). [`download::download`] fetches the platform asset into a
//! resumable temp file and checks its size and SHA-256. [`apply`] stages and installs it
//! the way the detected install type ([`install`]) needs, or explains the package-manager
//! command to run instead.

pub mod apply;
pub mod check;
pub mod download;
pub mod hex;
pub mod install;
pub mod keys;
pub mod manifest;
pub mod platform;
pub mod policy;
pub mod version;

pub use check::{CheckConfig, Proxy, Release, Verdict, check};
pub use install::{InstallKind, PackageManager};
pub use manifest::{Asset, AssetKind, Channel, Manifest};
pub use platform::Product;
pub use policy::{Effective, Managed, ManagedUpdates, UserSettings};
pub use version::Version;

/// Everything that can stop an update. Messages are written for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    /// This build has no release key, so nothing can be verified.
    #[error("updates are not configured in this build (no release signing key)")]
    NoKeys,
    /// A key could not be read.
    #[error("{0}")]
    Key(String),
    /// The manifest signature did not verify with any trusted key.
    #[error("the update manifest is not signed by a Rigel release key")]
    Signature,
    /// The manifest uses a schema this build does not know.
    #[error(
        "the update manifest uses schema {0}; this version understands schema 1 (update manually)"
    )]
    Schema(u32),
    /// The manifest is malformed.
    #[error("invalid update manifest: {0}")]
    Manifest(String),
    /// The manifest is for another channel.
    #[error("asked for the {expected} channel but the manifest is for {got}")]
    Channel {
        /// Requested channel.
        expected: String,
        /// Channel in the manifest.
        got: String,
    },
    /// The release has no build for this platform.
    #[error("this release has no build for {0}")]
    NoAsset(String),
    /// A URL is not https (http is allowed only for loopback).
    #[error("refusing insecure URL {0} (https required)")]
    Insecure(String),
    /// Network failure.
    #[error("network error: {0}")]
    Network(String),
    /// The server answered with an error status.
    #[error("{url} answered HTTP {status}")]
    Http {
        /// Requested URL.
        url: String,
        /// Status code.
        status: u16,
    },
    /// Download size differs from the manifest.
    #[error("downloaded {got} bytes but the manifest says {expected}")]
    Size {
        /// Size in the manifest.
        expected: u64,
        /// Size received.
        got: u64,
    },
    /// Download hash differs from the manifest.
    #[error(
        "downloaded file does not match the manifest checksum (expected {expected}, got {got})"
    )]
    Hash {
        /// SHA-256 in the manifest.
        expected: String,
        /// SHA-256 of the file.
        got: String,
    },
    /// Local file problem.
    #[error("{0}")]
    Io(String),
    /// The user cancelled.
    #[error("cancelled")]
    Cancelled,
    /// Updates are turned off by policy.
    #[error("{0}")]
    Disabled(String),
    /// Installing failed.
    #[error("could not install the update: {0}")]
    Apply(String),
}

impl UpdateError {
    /// True when the failure is about trust (signature, key, checksum), not connectivity.
    pub fn is_security(&self) -> bool {
        matches!(
            self,
            UpdateError::Signature
                | UpdateError::NoKeys
                | UpdateError::Hash { .. }
                | UpdateError::Size { .. }
                | UpdateError::Insecure(_)
        )
    }
}

impl From<std::io::Error> for UpdateError {
    fn from(e: std::io::Error) -> Self {
        UpdateError::Io(e.to_string())
    }
}
