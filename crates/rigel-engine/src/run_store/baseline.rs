//! Baselines: one pinned known-good run per run configuration
//! (`.rigel/runs/baseline.json`). New runs of the configuration are diffed
//! against it; retention never deletes a pinned run.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::diff::{RunDiff, diff_runs};

/// File holding the pins, inside `.rigel/runs/`.
pub const BASELINE_FILE: &str = "baseline.json";
/// Key of runs that did not come from a saved configuration.
pub const ADHOC: &str = "(adhoc)";

/// One pinned run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselinePin {
    /// Record id.
    pub run: String,
    /// When it was pinned (ms since the Unix epoch).
    #[serde(default)]
    pub pinned_ms: u64,
}

/// Contents of `baseline.json`: configuration name (or [`ADHOC`]) to pin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baselines {
    /// Pins by configuration.
    #[serde(default)]
    pub pins: BTreeMap<String, BaselinePin>,
}

/// Result of diffing a run against its configuration's baseline.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BaselineDiff {
    /// The baseline record.
    pub baseline: String,
    /// The full diff (baseline is A, the run is B).
    pub diff: RunDiff,
}

impl BaselineDiff {
    /// Requests that differ from the baseline.
    pub fn differing(&self) -> usize {
        self.diff.differing()
    }
}

/// Key used for `config` in `baseline.json`.
pub fn config_key(config: Option<&str>) -> String {
    config.unwrap_or(ADHOC).to_owned()
}

/// Load the pins of the collection at `root` (none when unset or unreadable).
pub fn load_baselines(root: &Path) -> Baselines {
    std::fs::read_to_string(super::runs_dir(root).join(BASELINE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save(root: &Path, b: &Baselines) -> std::io::Result<()> {
    super::ensure_ignored(root)?;
    std::fs::create_dir_all(super::runs_dir(root))?;
    std::fs::write(
        super::runs_dir(root).join(BASELINE_FILE),
        serde_json::to_vec_pretty(b).map_err(std::io::Error::other)?,
    )
}

/// Pin record `id` as the baseline of its configuration. Returns the
/// configuration key. The record must have stored responses.
pub fn pin_baseline(root: &Path, id: &str) -> std::io::Result<String> {
    super::check_id(id)?;
    let meta = super::read_meta(root, id)?;
    if !super::responses::has_responses(root, id) {
        return Err(std::io::Error::other(format!(
            "run {id} has no stored responses; it cannot be a baseline"
        )));
    }
    let key = config_key(meta.config.as_deref());
    let mut b = load_baselines(root);
    b.pins.insert(
        key.clone(),
        BaselinePin {
            run: id.to_owned(),
            pinned_ms: super::now_ms(),
        },
    );
    save(root, &b)?;
    Ok(key)
}

/// Remove the pin of `config`; returns whether one existed.
pub fn unpin_baseline(root: &Path, config: Option<&str>) -> std::io::Result<bool> {
    let mut b = load_baselines(root);
    let had = b.pins.remove(&config_key(config)).is_some();
    if had {
        save(root, &b)?;
    }
    Ok(had)
}

/// The baseline record of `config`, if pinned and still present.
pub fn baseline_for(root: &Path, config: Option<&str>) -> Option<String> {
    let b = load_baselines(root);
    let pin = b.pins.get(&config_key(config))?;
    super::runs_dir(root)
        .join(&pin.run)
        .join("meta.json")
        .is_file()
        .then(|| pin.run.clone())
}

/// Ids of every pinned record.
pub fn pinned_ids(root: &Path) -> Vec<String> {
    load_baselines(root)
        .pins
        .into_values()
        .map(|p| p.run)
        .collect()
}

/// Whether record `id` is a pinned baseline.
pub fn is_baseline(root: &Path, id: &str) -> bool {
    load_baselines(root).pins.values().any(|p| p.run == id)
}

/// Diff record `id` against its configuration's baseline. `Ok(None)` when no
/// baseline is pinned, or `id` is the baseline itself.
pub fn diff_against_baseline(root: &Path, id: &str) -> std::io::Result<Option<BaselineDiff>> {
    let meta = super::read_meta(root, id)?;
    let Some(base) = baseline_for(root, meta.config.as_deref()) else {
        return Ok(None);
    };
    if base == id {
        return Ok(None);
    }
    let diff = diff_runs(root, &base, id)?;
    Ok(Some(BaselineDiff {
        baseline: base,
        diff,
    }))
}
