//! Fast app open for Rigel.
//!
//! * [`load_collection_parallel`]: drop-in, parallel `load_collection`.
//! * [`WorkspaceIndex`]: compact binary sidebar index, validated in the
//!   background by mtime/size.
//! * [`SessionState`]: restore tabs, drafts and scroll positions.
//! * [`find_collections`]: bounded search for collections in a folder (a project root with no `rigel.toml` counts as one entry).
//! * [`scaffold`]: create a new (empty or example) collection.
//! * [`validate`]: check a project, collection or file (`rigel validate`, MCP authoring).
//! * [`ResponseCache`]: content-addressed, memory-mapped response bodies.
//!
//! Everything here writes under a caller-supplied (or [`default_cache_dir`])
//! private directory, never inside a collection.

mod error;
mod find;
mod index;
mod loader;
mod response_cache;
pub mod scaffold;
mod session;
mod trust;
mod util;
pub mod validate;
mod walk;

pub use error::WorkspaceError;
pub use find::{FindLimits, FindResult, FoundCollection, find_collections, is_collection};
pub use index::{
    Freshness, Index, IndexDelta, IndexFolder, IndexItem, IndexRequest, ScanError, WorkspaceIndex,
    default_cache_dir, env_dir,
};
pub use loader::{load_collection_parallel, load_request};
pub use response_cache::{CachedResponse, ResponseCache, ResponseMeta, ResponseRef};
pub use session::{
    SESSION_VERSION, SessionState, SessionWriter, TabState, load_session, save_session,
    session_file,
};
pub use trust::{TrustEntry, TrustStore, default_trust_file};
