//! Slow and flaky request trends across saved runs: pass rate, p50/p95
//! duration and a flaky flag per request, computed from the run store.

use std::collections::BTreeMap;
use std::path::Path;

use crate::run_store;
use crate::runner::RunSummary;

/// Statistics of one request over the runs looked at.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestTrend {
    /// Request path.
    pub path: String,
    /// Request name (from the newest run).
    pub name: String,
    /// Executions counted (skipped ones are left out).
    pub runs: u32,
    /// Executions that passed.
    pub passed: u32,
    /// Median time, ms.
    pub p50_ms: u64,
    /// 95th percentile time, ms.
    pub p95_ms: u64,
    /// Passed in some runs and failed (or needed a retry) in others.
    pub flaky: bool,
    /// Pass or fail of each run, oldest first (for a sparkline).
    pub outcomes: Vec<bool>,
}

impl RequestTrend {
    /// Pass rate in `0.0..=1.0`.
    pub fn pass_rate(&self) -> f64 {
        if self.runs == 0 {
            1.0
        } else {
            f64::from(self.passed) / f64::from(self.runs)
        }
    }
}

/// Nearest-rank percentile of an ascending list.
pub fn percentile(sorted: &[u64], pct: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (f64::from(pct) / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Trends over `summaries` (oldest first). A request is flaky when its
/// outcomes differ between runs, or it passed only after a retry.
pub fn compute(summaries: &[RunSummary]) -> Vec<RequestTrend> {
    #[derive(Default)]
    struct Acc {
        name: String,
        times: Vec<u64>,
        outcomes: Vec<bool>,
        retried: bool,
    }
    let mut by: BTreeMap<String, Acc> = BTreeMap::new();
    for s in summaries {
        // One outcome per run: any failing iteration fails the run's entry.
        let mut this: BTreeMap<&str, (bool, &crate::runner::RequestResult)> = BTreeMap::new();
        for r in s.results.iter().filter(|r| !r.skipped && !r.quarantined) {
            let e = this.entry(r.path.as_str()).or_insert((true, r));
            e.0 &= !r.failed();
        }
        for r in s.results.iter().filter(|r| !r.skipped && !r.quarantined) {
            let a = by.entry(r.path.clone()).or_default();
            a.name.clone_from(&r.name);
            a.times.push(r.time_ms);
            a.retried |= r.flaky;
        }
        for (path, (ok, _)) in this {
            if let Some(a) = by.get_mut(path) {
                a.outcomes.push(ok);
            }
        }
    }
    let mut out: Vec<RequestTrend> = by
        .into_iter()
        .map(|(path, mut a)| {
            a.times.sort_unstable();
            let passed = a.outcomes.iter().filter(|o| **o).count() as u32;
            let mixed = a.outcomes.iter().any(|o| *o) && a.outcomes.iter().any(|o| !*o);
            RequestTrend {
                path,
                name: a.name,
                runs: a.outcomes.len() as u32,
                passed,
                p50_ms: percentile(&a.times, 50),
                p95_ms: percentile(&a.times, 95),
                flaky: mixed || a.retried,
                outcomes: a.outcomes,
            }
        })
        .collect();
    // Worst first: flaky, then lowest pass rate, then slowest p95.
    out.sort_by(|a, b| {
        b.flaky
            .cmp(&a.flaky)
            .then(a.pass_rate().total_cmp(&b.pass_rate()))
            .then(b.p95_ms.cmp(&a.p95_ms))
            .then(a.path.cmp(&b.path))
    });
    out
}

/// Trends over the newest `limit` saved runs of the collection at `root`
/// (optionally one configuration's). Reads full records, so keep `limit` small.
pub fn load(root: &Path, config: Option<&str>, limit: usize) -> Vec<RequestTrend> {
    let mut metas = run_store::list_runs(root, config, limit);
    // `list_runs` is newest first; trends read oldest first.
    metas.reverse();
    let summaries: Vec<RunSummary> = metas
        .iter()
        .filter_map(|m| run_store::load_summary(root, &m.id).ok())
        .collect();
    compute(&summaries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{RequestResult, RunStats};
    use rigel_script::{TestResult, TestStatus};

    fn result(path: &str, ms: u64, pass: bool, retried: bool) -> RequestResult {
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
            size: 0,
            tests: vec![TestResult {
                name: "t".into(),
                status: if pass {
                    TestStatus::Passed
                } else {
                    TestStatus::Failed
                },
                error: None,
            }],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            attempts: 1,
            flaky: retried,
            quarantined: false,
            steps: vec![],
        }
    }

    fn run(results: Vec<RequestResult>) -> RunSummary {
        RunSummary {
            collection: "c".into(),
            environment: None,
            results,
            stats: RunStats::default(),
            duration_ms: 0,
            seed: 0,
            run_id: String::new(),
            hooks: vec![],
            cancelled: false,
            variables: Default::default(),
        }
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let v: Vec<u64> = (1..=20).collect();
        assert_eq!(percentile(&v, 50), 10);
        assert_eq!(percentile(&v, 95), 19);
        assert_eq!(percentile(&v, 100), 20);
        assert_eq!(percentile(&[], 50), 0);
        assert_eq!(percentile(&[7], 95), 7);
    }

    #[test]
    fn flaky_means_mixed_outcomes_or_a_retry() {
        let runs: Vec<RunSummary> = (0..6)
            .map(|i| {
                run(vec![
                    result("steady", 10 + i, true, false),
                    result("broken", 20, false, false),
                    result("mixed", 30 + i * 10, i % 3 != 0, false),
                    result("retried", 5, true, i == 4),
                ])
            })
            .collect();
        let t = compute(&runs);
        let get = |p: &str| t.iter().find(|x| x.path == p).unwrap();
        assert!(!get("steady").flaky);
        assert_eq!(get("steady").pass_rate(), 1.0);
        assert!(!get("broken").flaky, "always failing is not flaky");
        assert_eq!(get("broken").pass_rate(), 0.0);
        let m = get("mixed");
        assert!(m.flaky);
        assert_eq!(m.runs, 6);
        assert_eq!(m.passed, 4);
        assert_eq!(m.outcomes, vec![false, true, true, false, true, true]);
        assert_eq!(m.p50_ms, 50);
        assert_eq!(m.p95_ms, 80);
        assert!(get("retried").flaky);
        // Flaky requests are listed first.
        assert!(t[0].flaky && t[1].flaky);
    }

    #[test]
    fn skipped_and_quarantined_are_ignored() {
        let mut skipped = result("s", 1, true, false);
        skipped.skipped = true;
        let mut q = result("q", 1, false, false);
        q.quarantined = true;
        assert!(compute(&[run(vec![skipped, q])]).is_empty());
    }

    #[test]
    fn loads_from_the_run_store() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..3u64 {
            let s = run(vec![result("a", 10 * (i + 1), i != 1, false)]);
            let info = run_store::RunInfo {
                source: "cli".into(),
                ..Default::default()
            };
            run_store::save_run(dir.path(), &s, &info).unwrap();
            // Run ids sort by second; keep them distinct.
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        let t = load(dir.path(), None, 10);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].runs, 3);
        assert_eq!(t[0].outcomes, vec![true, false, true]);
        assert!(t[0].flaky);
    }
}
