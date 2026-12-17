//! Timing and flakiness history: `.rigel/history/<collection>.json` inside the
//! collection (gitignored), so later runs can flag requests that got slower
//! than usual and count requests that only passed after a retry.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::runner::RunSummary;

/// Samples kept per request.
const MAX_SAMPLES: usize = 20;
/// Samples needed before "slower than usual" is judged.
const MIN_SAMPLES: usize = 3;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// Times (ms) of recent passing runs, oldest first.
    #[serde(default)]
    samples: Vec<u64>,
    #[serde(default)]
    runs: u32,
    /// Runs that passed only after a retry.
    #[serde(default)]
    flaky: u32,
    #[serde(default)]
    failures: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    requests: BTreeMap<String, Entry>,
}

/// A request that took much longer than its history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowRequest {
    /// Request path.
    pub path: String,
    /// This run's time.
    pub time_ms: u64,
    /// Median of the history.
    pub median_ms: u64,
}

/// A request with a flaky record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlakyRequest {
    /// Request path.
    pub path: String,
    /// Passed only after a retry in this run.
    pub this_run: bool,
    /// Runs in the history (including this one) that needed a retry.
    pub runs_flaky: u32,
    /// Runs in the history (including this one).
    pub runs: u32,
}

/// What the history says about a finished run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HistoryReport {
    /// Requests slower than usual.
    pub slow: Vec<SlowRequest>,
    /// Requests that were flaky now or before.
    pub flaky: Vec<FlakyRequest>,
}

/// Timing history of one collection.
#[derive(Debug, Clone)]
pub struct History {
    path: PathBuf,
    data: Data,
}

impl History {
    /// Load the history of `collection` under `base_dir` (empty when the file
    /// is missing or unreadable).
    pub fn load(base_dir: &Path, collection: &str) -> Self {
        let path = base_dir
            .join(".rigel")
            .join("history")
            .join(format!("{}.json", slug(collection)));
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    /// Compare `summary` with the history. Call before [`record`](Self::record).
    pub fn report(&self, summary: &RunSummary) -> HistoryReport {
        let mut out = HistoryReport::default();
        for r in &summary.results {
            if r.skipped {
                continue;
            }
            let prior = self.data.requests.get(&r.path);
            if let Some(e) = prior
                && !r.failed()
                && e.samples.len() >= MIN_SAMPLES
            {
                let median = median(&e.samples);
                // Twice the median and a real difference, so tiny timings
                // do not flap.
                if r.time_ms > median.saturating_mul(2) && r.time_ms >= median + 50 {
                    out.slow.push(SlowRequest {
                        path: r.path.clone(),
                        time_ms: r.time_ms,
                        median_ms: median,
                    });
                }
            }
            let before = prior.map_or(0, |e| e.flaky);
            if r.flaky || before > 0 {
                out.flaky.push(FlakyRequest {
                    path: r.path.clone(),
                    this_run: r.flaky,
                    runs_flaky: before + u32::from(r.flaky),
                    runs: prior.map_or(0, |e| e.runs) + 1,
                });
            }
        }
        out
    }

    /// Add this run to the history.
    pub fn record(&mut self, summary: &RunSummary) {
        self.data.version = 1;
        for r in summary.results.iter().filter(|r| !r.skipped) {
            let e = self.data.requests.entry(r.path.clone()).or_default();
            e.runs += 1;
            if r.failed() {
                e.failures += 1;
            } else {
                e.samples.push(r.time_ms);
                if e.samples.len() > MAX_SAMPLES {
                    e.samples.remove(0);
                }
            }
            if r.flaky {
                e.flaky += 1;
            }
        }
    }

    /// Write the history, creating `.rigel/` with a `.gitignore` that keeps
    /// it out of version control.
    pub fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
            // `.rigel/` is the parent of `history/`.
            if let Some(root) = dir.parent() {
                let ignore = root.join(".gitignore");
                if !ignore.exists() {
                    std::fs::write(ignore, "*\n")?;
                }
            }
        }
        let text = serde_json::to_string_pretty(&self.data).map_err(std::io::Error::other)?;
        std::fs::write(&self.path, text)
    }
}

fn median(samples: &[u64]) -> u64 {
    let mut v = samples.to_vec();
    v.sort_unstable();
    v[v.len() / 2]
}

fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-');
    if s.is_empty() {
        "collection".into()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{RequestResult, RunStats};

    fn result(path: &str, ms: u64, flaky: bool) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: path.into(),
            name: path.into(),
            folders: vec![],
            method: "GET".into(),
            url: String::new(),
            status: Some(200),
            status_text: String::new(),
            time_ms: ms,
            time_us: 0,
            size: 0,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            published: Default::default(),
            attempts: if flaky { 2 } else { 1 },
            flaky,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    fn summary(results: Vec<RequestResult>) -> RunSummary {
        RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "c".into(),
            environment: None,
            results,
            stats: RunStats::default(),
            duration_ms: 0,
            variables: Default::default(),
            seed: 1,
            run_id: "x".into(),
            hooks: vec![],
            cancelled: false,
        }
    }

    #[test]
    fn slow_and_flaky_detection_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = History::load(dir.path(), "My API");
        for _ in 0..4 {
            h.record(&summary(vec![result("a.req.toml", 100, false)]));
        }
        h.save().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".rigel/.gitignore")).unwrap(),
            "*\n"
        );
        assert!(dir.path().join(".rigel/history/my-api.json").is_file());

        let h = History::load(dir.path(), "My API");
        let now = summary(vec![result("a.req.toml", 500, true)]);
        let rep = h.report(&now);
        assert_eq!(
            rep.slow,
            [SlowRequest {
                path: "a.req.toml".into(),
                time_ms: 500,
                median_ms: 100
            }]
        );
        assert_eq!(rep.flaky.len(), 1);
        assert!(rep.flaky[0].this_run);
        // Within the usual range: nothing reported.
        let fast = summary(vec![result("a.req.toml", 150, false)]);
        assert!(h.report(&fast).slow.is_empty());
        // Unknown request: no history, no verdict.
        let unknown = summary(vec![result("b.req.toml", 9999, false)]);
        assert!(h.report(&unknown).slow.is_empty());
    }

    #[test]
    fn corrupt_history_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(".rigel/history");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("c.json"), "{not json").unwrap();
        let h = History::load(dir.path(), "c");
        assert!(
            h.report(&summary(vec![result("a", 1, false)]))
                .slow
                .is_empty()
        );
    }
}
