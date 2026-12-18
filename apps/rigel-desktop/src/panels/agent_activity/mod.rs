//! Live Agent Activity panel: real-time view of every `rigel mcp` tool call
//! written to `agent-history.jsonl`.
//!
//! Pure filtering, tail-loading, mtime change detection and Markdown formatting
//! live in [`model`]; the `gpui` view lives in [`view`].

pub mod model;
pub mod view;

#[cfg(test)]
mod tests;

pub use view::{AgentActivityEvent, AgentActivityView};
