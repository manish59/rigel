//! Saved run configurations: `runs/<name>.run.toml` inside a collection.
//!
//! A run configuration captures everything needed to repeat a collection run
//! (selection, environment, data, pacing, overrides, matrix, reporters). The
//! files are shared in git; results are not (see `rigel-engine::run_store`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs::{FsError, atomic_write, slugify};

/// Directory (relative to the collection root) holding run configurations.
pub const RUNS_DIR: &str = "runs";
/// File extension of a run configuration.
pub const RUN_EXT: &str = ".run.toml";

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero64(n: &u64) -> bool {
    *n == 0
}

/// A saved, repeatable collection run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunConfig {
    /// Display name (also the file's slug).
    pub name: String,
    /// What this run is for.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Folder or request paths to run, in order. Empty runs everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<String>,
    /// Environment name; none runs without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Iterations; `0` means one per data row (or 1).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub iterations: u32,
    /// Iteration data file (CSV or JSON), relative to the collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_file: Option<String>,
    /// Pause between requests, in milliseconds.
    #[serde(default, skip_serializing_if = "is_zero64")]
    pub delay_ms: u64,
    /// Stop at the first failure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bail: bool,
    /// Retries for failed requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// Request timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Concurrent requests in parallel folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<usize>,
    /// Variable overrides applied on top of the environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, String>,
    /// Choice-variable matrix: the run repeats for every combination.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrix: BTreeMap<String, Vec<String>>,
    /// Reporters to produce: `json`, `junit`, `html`, `markdown`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reporters: Vec<String>,
    /// Seed of `pm.faker`, `random.*` and `{{$guid}}` (reproduces a run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Run-level script (file relative to the collection) before everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_all: Option<String>,
    /// Run-level script (file relative to the collection) after everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_all: Option<String>,
    /// Start the capture servers (mail, webhook, SMS) for the run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub capture: bool,
    /// Write the variables the run ended with as an environment file.
    #[serde(default, skip_serializing_if = "is_false")]
    pub export_environment: bool,
    /// Add `traceparent` and `x-rigel-run-id` headers to every request so log and trace
    /// checks can correlate (`pm.logs`, `pm.traces`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub correlate: bool,
}

impl RunConfig {
    /// A configuration with the given name and everything else default.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// File stem of the saved file (`Smoke tests` becomes `smoke-tests`).
    pub fn slug(&self) -> String {
        let s = slugify(&self.name);
        if s.is_empty() { "run".to_owned() } else { s }
    }

    /// Path of the file relative to the collection root.
    pub fn rel_path(&self) -> String {
        format!("{RUNS_DIR}/{}{RUN_EXT}", self.slug())
    }

    /// Every combination of the matrix as `(variable, value)` rows; one empty
    /// row when there is no matrix.
    pub fn matrix_combinations(&self) -> Vec<Vec<(String, String)>> {
        let mut combos: Vec<Vec<(String, String)>> = vec![vec![]];
        for (key, values) in self.matrix.iter().filter(|(_, v)| !v.is_empty()) {
            let mut next = Vec::with_capacity(combos.len() * values.len());
            for c in &combos {
                for v in values {
                    let mut row = c.clone();
                    row.push((key.clone(), v.clone()));
                    next.push(row);
                }
            }
            combos = next;
        }
        combos
    }
}

fn io_err(path: &Path, source: std::io::Error) -> FsError {
    FsError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Load one run configuration file.
pub fn load_run_config(path: &Path) -> Result<RunConfig, FsError> {
    let text = std::fs::read_to_string(path).map_err(|e| io_err(path, e))?;
    let mut cfg: RunConfig = toml::from_str(&text).map_err(|source| FsError::Parse {
        path: path.to_owned(),
        source,
    })?;
    if cfg.name.trim().is_empty() {
        cfg.name = path
            .file_name()
            .map(|n| n.to_string_lossy().trim_end_matches(RUN_EXT).to_owned())
            .unwrap_or_default();
    }
    Ok(cfg)
}

/// Save `cfg` to `<root>/runs/<slug>.run.toml`; returns the path.
pub fn save_run_config(root: &Path, cfg: &RunConfig) -> Result<PathBuf, FsError> {
    let path = root.join(RUNS_DIR).join(format!("{}{RUN_EXT}", cfg.slug()));
    let text = toml::to_string_pretty(cfg).map_err(|source| FsError::Serialize {
        what: path.display().to_string(),
        source,
    })?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    atomic_write(&path, text.as_bytes())?;
    Ok(path)
}

/// All run configurations of a collection, sorted by file name. Files that
/// fail to parse are skipped.
pub fn list_run_configs(root: &Path) -> Vec<(PathBuf, RunConfig)> {
    let Ok(rd) = std::fs::read_dir(root.join(RUNS_DIR)) else {
        return vec![];
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(RUN_EXT))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| load_run_config(&p).ok().map(|c| (p, c)))
        .collect()
}

/// Delete a saved run configuration.
pub fn delete_run_config(path: &Path) -> Result<(), FsError> {
    std::fs::remove_file(path).map_err(|e| io_err(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> RunConfig {
        RunConfig {
            name: "Smoke tests".into(),
            description: "Fast checks".into(),
            selection: vec!["auth".into(), "users/get.req.toml".into()],
            environment: Some("staging".into()),
            iterations: 3,
            data_file: Some("data/users.csv".into()),
            delay_ms: 50,
            bail: true,
            retries: Some(2),
            timeout_ms: Some(4000),
            parallel: Some(4),
            variables: [("token".to_owned(), "abc".to_owned())].into(),
            matrix: [("region".to_owned(), vec!["eu".to_owned(), "us".to_owned()])].into(),
            reporters: vec!["junit".into(), "html".into()],
            seed: Some(42),
            before_all: Some("hooks/before.js".into()),
            after_all: Some("hooks/after.py".into()),
            capture: true,
            export_environment: true,
            correlate: true,
        }
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = full();
        let path = save_run_config(dir.path(), &cfg).unwrap();
        assert!(path.ends_with("runs/smoke-tests.run.toml"));
        assert_eq!(load_run_config(&path).unwrap(), cfg);
        let listed = list_run_configs(dir.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].1, cfg);
        delete_run_config(&path).unwrap();
        assert!(list_run_configs(dir.path()).is_empty());
    }

    #[test]
    fn minimal_file_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("runs")).unwrap();
        std::fs::write(dir.path().join("runs/x.run.toml"), "name = \"x\"\n").unwrap();
        let (_, c) = &list_run_configs(dir.path())[0];
        assert_eq!(*c, RunConfig::named("x"));
        // Defaults are not written.
        let text = toml::to_string_pretty(c).unwrap();
        assert_eq!(text.trim(), "name = \"x\"");
    }

    #[test]
    fn matrix_expands_in_key_order() {
        let mut c = RunConfig::named("m");
        assert_eq!(
            c.matrix_combinations(),
            vec![Vec::<(String, String)>::new()]
        );
        c.matrix.insert("a".into(), vec!["1".into(), "2".into()]);
        c.matrix.insert("b".into(), vec!["x".into(), "y".into()]);
        let combos = c.matrix_combinations();
        assert_eq!(combos.len(), 4);
        assert_eq!(
            combos[1],
            vec![
                ("a".to_owned(), "1".to_owned()),
                ("b".to_owned(), "y".to_owned())
            ]
        );
    }

    #[test]
    fn runs_dir_is_not_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
        save_run_config(dir.path(), &full()).unwrap();
        let col = crate::fs::load_collection(dir.path()).unwrap();
        assert!(col.root.items.is_empty());
    }
}
