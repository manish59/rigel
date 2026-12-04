//! Fast app open for Rigel.
//!
//! * [`load_collection_parallel`]: drop-in, parallel `load_collection`.
//! * [`WorkspaceIndex`]: compact binary sidebar index, validated in the
//!   background by mtime/size.
//! * [`SessionState`]: restore tabs, drafts and scroll positions.
//! * [`scaffold`]: create a new (empty or example) collection.
//! * [`ResponseCache`]: content-addressed, memory-mapped response bodies.
//!
//! Everything here writes under a caller-supplied (or [`default_cache_dir`])
//! private directory, never inside a collection.

mod error;
mod index;
mod loader;
mod response_cache;
pub mod scaffold;
mod session;
mod trust;
mod util;
mod walk;

pub use error::WorkspaceError;
pub use index::{
    Freshness, Index, IndexDelta, IndexFolder, IndexItem, IndexRequest, ScanError, WorkspaceIndex,
    default_cache_dir, env_dir,
};
pub use loader::{load_collection_parallel, load_request};
pub use response_cache::{CachedResponse, ResponseCache, ResponseMeta, ResponseRef};
pub use session::{
    SessionState, SessionWriter, TabState, load_session, save_session, session_file,
};
pub use trust::{TrustEntry, TrustStore, default_trust_file};
