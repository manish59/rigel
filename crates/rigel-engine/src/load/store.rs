//! Past load runs, stored next to the normal run store: `.rigel/load-runs/`.
//!
//! One JSON report per run (the same document `rigel load --out` writes), named
//! `<unix-seconds>-<slug>.json`. Like `.rigel/runs/` the directory is not for git.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::report::LoadReport;

/// Directory of stored load runs, relative to the collection root.
pub const LOAD_RUNS_DIR: &str = ".rigel/load-runs";

/// Most reports kept; older ones are deleted on save.
pub const KEEP: usize = 50;

/// A stored run, summarised for a list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// File of the report.
    pub path: PathBuf,
    /// Profile name.
    pub name: String,
    /// Start time, seconds since the Unix epoch.
    pub started_at: u64,
    /// Run length in milliseconds.
    pub duration_ms: u64,
    /// Requests sent.
    pub requests: u64,
    /// Requests per second.
    pub rps: f64,
    /// 95th percentile latency in ms.
    pub p95_ms: f64,
    /// Failed share, percent.
    pub error_pct: f64,
    /// Every threshold held.
    pub passed: bool,
}

/// Save `report` under `root`; returns the file. Prunes beyond [`KEEP`].
pub fn save(root: &Path, report: &LoadReport) -> std::io::Result<PathBuf> {
    let dir = root.join(LOAD_RUNS_DIR);
    std::fs::create_dir_all(&dir)?;
    let slug = rigel_model::fs::slugify(&report.name);
    let mut path = dir.join(format!(
        "{}-{}.json",
        report.started_at,
        if slug.is_empty() { "load" } else { &slug }
    ));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("{}-{}-{n}.json", report.started_at, slug));
    }
    rigel_model::fs::atomic_write(&path, report.to_json().as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    prune(root, KEEP);
    Ok(path)
}

fn files(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root.join(LOAD_RUNS_DIR)) else {
        return vec![];
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    // Names start with the start time: newest last, then reverse.
    v.sort();
    v.reverse();
    v
}

/// Newest runs first, at most `limit`.
pub fn list(root: &Path, limit: usize) -> Vec<Entry> {
    files(root)
        .into_iter()
        .filter_map(|p| {
            let r = load(&p).ok()?;
            Some(Entry {
                path: p,
                name: r.name,
                started_at: r.started_at,
                duration_ms: r.duration_ms,
                requests: r.stats.requests,
                rps: r.stats.rps_avg,
                p95_ms: r.stats.latency.p95_ms,
                error_pct: r.stats.error_pct,
                passed: r.passed,
            })
        })
        .take(limit)
        .collect()
}

/// Read one stored report.
pub fn load(path: &Path) -> Result<LoadReport, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    LoadReport::from_json(&text)
}

/// Delete the oldest reports beyond `keep`.
pub fn prune(root: &Path, keep: usize) {
    for p in files(root).into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_load_prune() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..4u64 {
            let r = LoadReport {
                name: "Soak".into(),
                started_at: 1000 + i,
                passed: i % 2 == 0,
                ..Default::default()
            };
            save(dir.path(), &r).unwrap();
        }
        let l = list(dir.path(), 10);
        assert_eq!(l.len(), 4);
        assert_eq!(l[0].started_at, 1003);
        assert!(load(&l[1].path).unwrap().passed);
        prune(dir.path(), 2);
        assert_eq!(list(dir.path(), 10).len(), 2);
    }
}
