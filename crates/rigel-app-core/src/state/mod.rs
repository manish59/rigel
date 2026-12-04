//! View-model: tabs, request drafts, variables, commands, settings, history.
//!
//! Nothing here draws or does I/O. The GUI renders these types and dispatches
//! the commands; every behaviour is unit-tested without a window.
//!
//! Module map:
//! - [`encoding`]: wire-form percent-encoding helpers for params.
//! - [`params`]: URL <-> params table sync and path variables.
//! - [`bulk`]: `key: value` bulk-edit text <-> key-value tables.
//! - [`body`]: body mode switching that keeps every mode's content.
//! - [`headers`]: read-only preview of engine-generated headers.
//! - [`draft`]: [`RequestDraft`], the editable request.
//! - [`tabs`]: [`Workspace`] of tabs with live/snapshot budget and session snapshots.
//! - [`variables`]: `{{var}}` spans, resolution, autocomplete.
//! - [`var_complete`]: the `{{` autocomplete popup: caret context, ranking, insertion.
//! - [`commands`], [`keymap`], [`palette`]: command registry, keybindings, fuzzy palette.
//! - [`settings`]: zoom and settings (TOML, forward compatible).
//! - [`history`]: bounded in-memory request history.

pub mod body;
pub mod bulk;
pub mod commands;
pub mod draft;
pub mod encoding;
pub mod headers;
pub mod history;
pub mod keymap;
pub mod palette;
pub mod params;
pub mod settings;
pub mod tabs;
pub mod var_complete;
pub mod variables;

pub use body::{BodyMode, BodyStore, RawLanguage};
pub use commands::{COMMANDS, CommandSpec, Context, Focus, Os, When, command};
pub use draft::{DraftExtras, RequestDraft, Table};
pub use headers::{AutoHeader, AutoHeaderSource, AutoHeaderState};
pub use history::{History, HistoryEntry, HistoryQuery, ResponseMeta, Source, StatusFilter};
pub use keymap::{Chord, Conflict, Keymap};
pub use palette::{Palette, PaletteHit};
pub use settings::{Indent, Settings, Theme, Zoom};
pub use tabs::{SessionSnapshot, TabId, TabInfo, TabKind, TabSnapshot, Workspace};
pub use variables::{Candidate, ResolvedVar, VarContext, VarScope, VarSpan};
