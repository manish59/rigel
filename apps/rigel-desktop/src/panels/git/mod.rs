//! Git panel: branch, request-level changes, commit, pull, push, Publish.
//!
//! `model` holds the logic (unit tested); `view` is the thin gpui entity.

pub mod model;
pub mod view;

pub use view::GitPanel;
