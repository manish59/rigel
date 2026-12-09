//! Performance / load testing on the same send path as everything else.
//!
//! A load test runs the collection runner ([`crate::Runner`]) from many virtual
//! users at once. Each journey is one runner iteration over the target (a
//! request, a folder or the whole collection), so auth, variables, chained
//! values, scripts, assertions, the shared connection pool and the workspace
//! policy guard behave exactly as in a normal run.
//!
//! * [`hist`]: fixed-memory latency histogram.
//! * [`metrics`]: the recorder and the live / series types.
//! * [`threshold`]: pass/fail rules (`p95<300ms`).
//! * [`safety`]: non-local host confirmation and the runtime host gate.
//! * [`sample`]: full examples (response, script output) of the first failures per error.
//! * [`exec`]: the executors and [`run`].
//! * [`store`]: past runs under `.rigel/load-runs/`.
//! * [`report`]: the JSON report and the self-contained HTML report.

pub mod exec;
pub mod hist;
pub mod metrics;
pub mod report;
pub mod safety;
pub mod sample;
pub mod store;
pub mod threshold;

pub use exec::{LoadSpec, Preflight, preflight, run, unresolved_variables};
pub use metrics::{Delta, ErrorExample, LiveStats, Merger, Recorder, TopError};
pub use report::{LoadReport, REPORT_SCHEMA};
pub use threshold::{Threshold, ThresholdResult};

use rigel_model::{Folder, RequestItem};

/// Does the profile target `path` (a request or folder path or name; empty is
/// everything) include `item`? Same rule as the runner's `only`.
pub fn matches_target(path: &str, ancestors: &[&Folder], item: &RequestItem) -> bool {
    path.is_empty()
        || item.path == path
        || item.request.name == path
        || ancestors
            .iter()
            .skip(1)
            .any(|f| f.path == path || f.name == path)
}
