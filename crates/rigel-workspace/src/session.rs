//! Session state: open tabs, drafts, scroll positions.
//!
//! Privacy note: drafts are stored as-is (including any secrets typed into
//! them) in the user's private app data directory. That is acceptable there,
//! unlike in collection files, which are committed to git. Do not put the
//! session file inside a collection.

use std::path::{Path, PathBuf};

use rigel_model::Request;
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;
use crate::response_cache::ResponseRef;
use crate::util::write_atomic;

const SESSION_VERSION: u32 = 1;

/// One open tab.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    /// Request file relative to its collection root; `None` for a scratch request.
    pub request_path: Option<String>,
    /// Index into [`SessionState::collections`].
    pub collection: usize,
    /// Unsaved edits (or the whole scratch request).
    #[serde(with = "draft_toml")]
    pub draft: Option<Request>,
    /// Scroll offsets (request pane, response pane).
    pub scroll: (f32, f32),
    /// Last response, memory-mapped from the response cache on open.
    pub response: Option<ResponseRef>,
}

/// Everything needed to restore the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub version: u32,
    pub collections: Vec<PathBuf>,
    pub tabs: Vec<TabState>,
    pub active: Option<usize>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            collections: Vec::new(),
            tabs: Vec::new(),
            active: None,
        }
    }
}

/// `Request` uses internally tagged enums, which postcard cannot encode, so
/// drafts are stored as TOML text (the same format as the request files).
mod draft_toml {
    use rigel_model::Request;
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Request>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(r) => s.serialize_some(&toml::to_string(r).map_err(S::Error::custom)?),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Request>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|t| toml::from_str(&t).map_err(D::Error::custom))
            .transpose()
    }
}

/// Write the session atomically.
pub fn save_session(path: &Path, state: &SessionState) -> Result<(), WorkspaceError> {
    let bytes = postcard::to_stdvec(state).map_err(|e| WorkspaceError::Encode {
        what: "session",
        message: e.to_string(),
    })?;
    if let Some(dir) = path.parent() {
        crate::util::sweep_stale_tmp(dir, crate::util::TMP_MAX_AGE);
    }
    write_atomic(path, &bytes).map_err(|source| WorkspaceError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Load the session; a missing, corrupt or old-version file yields the default.
pub fn load_session(path: &Path) -> SessionState {
    std::fs::read(path)
        .ok()
        .and_then(|b| postcard::from_bytes::<SessionState>(&b).ok())
        .filter(|s| s.version == SESSION_VERSION)
        .unwrap_or_default()
}
