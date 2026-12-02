//! Framework-independent desktop app logic. See `docs/tasks/app-core.md`.
//!
//! The GUI layer renders [`state`] and edits text through [`editor`]; it holds
//! no behaviour of its own.

pub mod editor;
pub mod state;
