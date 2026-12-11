//! Trust your tests: Rigel's checks on the tests themselves, shared by the CLI, the desktop
//! app and the MCP server.
//!
//! * [`summary`]: "what this tests", a plain-English line per check, read from the files
//!   (no AI); steps that check nothing are flagged.
//! * [`prove`]: re-run a test with deliberate faults and report the ones it did not notice.
//! * [`coverage`]: which endpoints, tables, topics and keys are checked, only called, or
//!   never touched.
//! * [`trace`]: requirement-to-test traceability for validation protocols.
//! * [`protocol`]: protocol runs and the evidence package (report, captures, hashes).
//! * [`author`]: the cross-service test builder behind MCP `create_cross_test` and the
//!   desktop's "New cross test" wizard.

pub mod author;
pub mod coverage;
pub mod local;
pub mod protocol;
mod protocol_report;
pub mod prove;
pub mod script;
pub mod summary;
pub mod trace;

pub use coverage::{Coverage, coverage};
pub use prove::{ProveOptions, ProveReport, prove};
pub use summary::{Summary, summarize, summarize_path};
