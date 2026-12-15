//! Reusable widgets and helpers shared by panels.

// Public API for panel modules (Body, Auth); not all of it is used yet.
// Public API (contract C2) adopted by other panels after merge.
pub mod diagnostics;
#[allow(dead_code)]
pub mod editor;
#[allow(dead_code)]
pub mod editor_model;
pub mod errors;
#[allow(dead_code)]
pub mod file_pick;
pub mod form_values;
pub mod scroll;
pub mod var_complete;
