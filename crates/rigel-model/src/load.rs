//! Saved load profiles: `load/<name>.load.toml` inside a collection.
//!
//! A profile says what to hit (a request, a folder or the whole collection as
//! a user journey), how to generate load (virtual users, stages or an arrival
//! rate), pacing, per-VU data, pass/fail thresholds and safety limits. Every
//! field is optional on disk; defaults give a 10 VU, 30 second constant run.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fs::{FsError, atomic_write, slugify};

/// Directory (relative to the collection root) holding load profiles.
pub const LOAD_DIR: &str = "load";
/// File extension of a load profile.
pub const LOAD_EXT: &str = ".load.toml";

/// Default hard cap on virtual users (raise `cap_vus` to go higher).
pub const DEFAULT_CAP_VUS: u32 = 1000;
/// Default hard cap on the arrival rate in iterations per second.
pub const DEFAULT_CAP_RATE: f64 = 5000.0;
/// Most worker threads a load run may use.
pub const MAX_WORKERS: u32 = 64;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// How load is generated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Executor {
    /// Closed model: a fixed (or staged) number of virtual users, each looping
    /// the journey until the duration ends.
    #[default]
    Vus,
    /// Closed model: `vus` users share `iterations` journeys in total.
    Iterations,
    /// Open model: journeys start at a constant or ramping rate, whatever
    /// the response times, up to `max_vus` in flight.
    ArrivalRate,
}

/// What a profile runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadTarget {
    /// Path or name of a request or folder; empty runs the whole collection.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

/// One ramp stage: reach `target` (VUs, or iterations/s) over `duration`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    /// Length of the stage (`30s`, `2m`, `500ms`).
    pub duration: String,
    /// Level to reach by the end of the stage.
    pub target: f64,
}

/// A pass/fail rule over the run's metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThresholdSpec {
    /// `p95<300ms`, `error_rate<1%`, `rps>100`; optional `[Request name] ` prefix.
    pub expr: String,
    /// Stop the run as soon as this threshold fails.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub abort: bool,
}

/// A saved load profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoadProfile {
    /// Display name (also the file's slug).
    pub name: String,
    /// What this profile is for.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// What to run.
    pub target: LoadTarget,
    /// Setup step: a request or folder (path or name; e.g. a login) run once per virtual
    /// user before its journeys. The run values it sets (a token) stay with that user.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub setup: String,
    /// Environment name; none runs without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Load generation model.
    pub executor: Executor,
    /// Virtual users (closed models).
    pub vus: u32,
    /// Run length for constant load (`30s`).
    pub duration: String,
    /// Total journeys for the `iterations` executor.
    #[serde(skip_serializing_if = "is_zero")]
    pub iterations: u32,
    /// Journeys per second for the `arrival-rate` executor.
    pub rate: f64,
    /// Most journeys in flight under `arrival-rate`.
    pub max_vus: u32,
    /// Ramp stages; they replace `duration`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
    /// Wait after each journey: `250ms` or a random range `100ms-1s`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub think: String,
    /// Per-VU data rows (CSV or JSON), relative to the collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_file: Option<String>,
    /// Seed for faker and think-time randomness (reproducible runs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Pass/fail rules.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub thresholds: Vec<ThresholdSpec>,
    /// Non-local hosts this profile may hit without `--yes`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_hosts: Vec<String>,
    /// Hard cap on virtual users.
    pub cap_vus: u32,
    /// Hard cap on the arrival rate.
    pub cap_rate: f64,
    /// Request timeout in milliseconds.
    pub timeout_ms: u64,
    /// How long in-flight work may finish after the end or a stop.
    pub grace: String,
    /// Worker threads that share the virtual users and the arrival rate; `0`
    /// picks one per CPU core. Never more than the peak load needs.
    #[serde(skip_serializing_if = "is_zero")]
    pub workers: u32,
}

impl Default for LoadProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            target: LoadTarget::default(),
            setup: String::new(),
            environment: None,
            executor: Executor::Vus,
            vus: 10,
            duration: "30s".into(),
            iterations: 0,
            rate: 10.0,
            max_vus: 100,
            stages: vec![],
            think: String::new(),
            data_file: None,
            seed: None,
            thresholds: vec![],
            allow_hosts: vec![],
            cap_vus: DEFAULT_CAP_VUS,
            cap_rate: DEFAULT_CAP_RATE,
            timeout_ms: 30_000,
            grace: "10s".into(),
            workers: 0,
        }
    }
}

impl LoadProfile {
    /// A profile with the given name and everything else default.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// File stem of the saved file.
    pub fn slug(&self) -> String {
        let s = slugify(&self.name);
        if s.is_empty() { "load".to_owned() } else { s }
    }

    /// Path of the file relative to the collection root.
    pub fn rel_path(&self) -> String {
        format!("{LOAD_DIR}/{}{LOAD_EXT}", self.slug())
    }

    /// Total planned run length (stages summed, else `duration`); `None` for
    /// the iterations executor without a duration.
    pub fn planned_duration(&self) -> Result<Option<Duration>, String> {
        if !self.stages.is_empty() {
            let mut total = Duration::ZERO;
            for s in &self.stages {
                total += parse_duration(&s.duration)?;
            }
            return Ok(Some(total));
        }
        if self.executor == Executor::Iterations && self.duration.trim().is_empty() {
            return Ok(None);
        }
        parse_duration(&self.duration).map(Some)
    }

    /// Worker threads a run uses: `workers` (or one per core when `0`), capped
    /// at [`MAX_WORKERS`] and at the peak load (no idle workers).
    pub fn effective_workers(&self, cores: usize) -> usize {
        let want = if self.workers == 0 {
            cores.max(1)
        } else {
            self.workers as usize
        };
        let useful = match self.executor {
            Executor::ArrivalRate => self.peak().ceil().min(f64::from(self.max_vus)),
            _ => self.peak().ceil(),
        };
        want.min(MAX_WORKERS as usize).min((useful as usize).max(1))
    }

    /// Highest planned level: VUs (closed) or iterations/s (open).
    pub fn peak(&self) -> f64 {
        let stage_peak = self.stages.iter().map(|s| s.target).fold(0.0, f64::max);
        match self.executor {
            Executor::ArrivalRate => stage_peak.max(self.rate),
            _ => stage_peak.max(f64::from(self.vus)),
        }
    }

    /// Check the profile is runnable and within its own caps.
    pub fn validate(&self) -> Result<(), String> {
        for s in &self.stages {
            let d = parse_duration(&s.duration)?;
            if d.is_zero() {
                return Err("a stage duration must be above zero".into());
            }
            if !(s.target >= 0.0 && s.target.is_finite()) {
                return Err("a stage target must be zero or more".into());
            }
        }
        if self.stages.is_empty() && self.executor != Executor::Iterations {
            let d = parse_duration(&self.duration)?;
            if d.is_zero() {
                return Err("duration must be above zero".into());
            }
        }
        if self.executor == Executor::Iterations && self.iterations == 0 {
            return Err("the iterations executor needs iterations > 0".into());
        }
        if self.executor == Executor::ArrivalRate
            && self.stages.is_empty()
            && !(self.rate > 0.0 && self.rate.is_finite())
        {
            return Err("rate must be above zero".into());
        }
        parse_think(&self.think)?;
        parse_duration(&self.grace)?;
        let peak = self.peak();
        let (cap, unit, key) = match self.executor {
            Executor::ArrivalRate => {
                if self.max_vus > self.cap_vus {
                    return Err(format!(
                        "max_vus {} exceeds the cap of {} (raise cap_vus to allow it)",
                        self.max_vus, self.cap_vus
                    ));
                }
                (self.cap_rate, "iterations/s", "cap_rate")
            }
            _ => (f64::from(self.cap_vus), "VUs", "cap_vus"),
        };
        if peak > cap {
            return Err(format!(
                "peak of {peak} {unit} exceeds the cap of {cap} (raise {key} to allow it)"
            ));
        }
        Ok(())
    }
}

/// Parse `500ms`, `30s`, `2m`, `1h`, `1.5s` (a bare number is seconds).
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty duration".into());
    }
    let (num, unit) = match t.find(|c: char| c.is_ascii_alphabetic()) {
        Some(i) => t.split_at(i),
        None => (t, "s"),
    };
    let n: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("bad duration {s:?} (use 500ms, 30s, 2m, 1h)"))?;
    let secs = match unit.trim() {
        "ms" => n / 1000.0,
        "s" => n,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        _ => return Err(format!("bad duration unit in {s:?} (use ms, s, m, h)")),
    };
    if !(secs >= 0.0 && secs.is_finite()) || secs > 86_400.0 {
        return Err(format!("duration {s:?} is out of range"));
    }
    Ok(Duration::from_secs_f64(secs))
}

/// Parse think time: empty, `250ms` or a range `100ms-1s` (also `..`).
pub fn parse_think(s: &str) -> Result<Option<(Duration, Duration)>, String> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let split = t.split_once("..").or_else(|| t.split_once('-'));
    match split {
        Some((a, b)) => {
            let (a, b) = (parse_duration(a)?, parse_duration(b)?);
            if b < a {
                return Err(format!("think range {s:?} ends before it starts"));
            }
            Ok(Some((a, b)))
        }
        None => {
            let d = parse_duration(t)?;
            Ok(Some((d, d)))
        }
    }
}

fn io_err(path: &Path, source: std::io::Error) -> FsError {
    FsError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Profile-level keys that are not valid inside any sub-table of a profile.
const PROFILE_KEYS: &[&str] = &[
    "allow_hosts",
    "cap_vus",
    "cap_rate",
    "timeout_ms",
    "grace",
    "workers",
    "think",
    "executor",
    "vus",
    "rate",
    "max_vus",
    "data_file",
    "seed",
    "setup",
    "environment",
    "iterations",
];

/// A profile-level key written after a `[table]` header belongs to that table and
/// would be ignored silently; name it so the user can move it above the first table.
fn misplaced_key(text: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(text).ok()?;
    for (name, v) in &table {
        let subs: Vec<&toml::Table> = match v {
            toml::Value::Table(t) => vec![t],
            toml::Value::Array(a) => a.iter().filter_map(toml::Value::as_table).collect(),
            _ => continue,
        };
        for t in subs {
            if let Some(k) = PROFILE_KEYS.iter().find(|k| t.contains_key(**k)) {
                return Some(format!(
                    "`{k}` is inside the `{name}` table, so it does not apply to the profile; \
                     move it above the first [table] header"
                ));
            }
        }
    }
    None
}

/// Load one load profile file.
pub fn load_profile(path: &Path) -> Result<LoadProfile, FsError> {
    let text = crate::fs::read_text(path)?;
    if let Some(msg) = misplaced_key(&text) {
        return Err(io_err(
            path,
            std::io::Error::new(std::io::ErrorKind::InvalidData, msg),
        ));
    }
    let mut p: LoadProfile = toml::from_str(&text).map_err(|source| FsError::Parse {
        path: path.to_owned(),
        source,
    })?;
    if p.name.trim().is_empty() {
        p.name = path
            .file_name()
            .map(|n| n.to_string_lossy().trim_end_matches(LOAD_EXT).to_owned())
            .unwrap_or_default();
    }
    Ok(p)
}

/// Save `p` to `<root>/load/<slug>.load.toml`; returns the path.
pub fn save_profile(root: &Path, p: &LoadProfile) -> Result<PathBuf, FsError> {
    let path = root.join(LOAD_DIR).join(format!("{}{LOAD_EXT}", p.slug()));
    let text = toml::to_string_pretty(p).map_err(|source| FsError::Serialize {
        what: path.display().to_string(),
        source,
    })?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    atomic_write(&path, text.as_bytes())?;
    Ok(path)
}

/// All load profiles of a collection, sorted by file name; unparsable files
/// are skipped.
pub fn list_profiles(root: &Path) -> Vec<(PathBuf, LoadProfile)> {
    let Ok(rd) = std::fs::read_dir(root.join(LOAD_DIR)) else {
        return vec![];
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(LOAD_EXT))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| load_profile(&p).ok().map(|c| (p, c)))
        .collect()
}

/// Delete a saved load profile.
pub fn delete_profile(path: &Path) -> Result<(), FsError> {
    std::fs::remove_file(path).map_err(|e| io_err(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_think() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("7").unwrap(), Duration::from_secs(7));
        assert!(parse_duration("x").is_err());
        assert!(parse_duration("5 parsecs").is_err());
        assert_eq!(parse_think("").unwrap(), None);
        assert_eq!(
            parse_think("100ms-1s").unwrap(),
            Some((Duration::from_millis(100), Duration::from_secs(1)))
        );
        assert!(parse_think("1s-100ms").is_err());
    }

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = LoadProfile::named("Checkout soak");
        p.stages = vec![Stage {
            duration: "10s".into(),
            target: 20.0,
        }];
        p.thresholds = vec![ThresholdSpec {
            expr: "p95<300ms".into(),
            abort: true,
        }];
        let path = save_profile(dir.path(), &p).unwrap();
        assert!(path.ends_with("load/checkout-soak.load.toml"));
        assert_eq!(load_profile(&path).unwrap(), p);
        assert_eq!(list_profiles(dir.path()).len(), 1);
        std::fs::write(dir.path().join("load/min.load.toml"), "name = \"m\"\n").unwrap();
        let m = load_profile(&dir.path().join("load/min.load.toml")).unwrap();
        assert_eq!(m, LoadProfile::named("m"));
        delete_profile(&path).unwrap();
    }

    #[test]
    fn misplaced_profile_key_is_an_error_and_top_level_works() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.load.toml");
        std::fs::write(
            &f,
            "name = \"a\"\nallow_hosts = [\"gateway\"]\n[[thresholds]]\nexpr = \"p95<1s\"\n",
        )
        .unwrap();
        assert_eq!(load_profile(&f).unwrap().allow_hosts, vec!["gateway"]);
        std::fs::write(
            &f,
            "name = \"a\"\n[[thresholds]]\nexpr = \"p95<1s\"\n\nallow_hosts = [\"gateway\"]\n",
        )
        .unwrap();
        let e = load_profile(&f).unwrap_err().to_string();
        assert!(e.contains("allow_hosts") && e.contains("thresholds"), "{e}");
    }

    #[test]
    fn workers_default_round_trip_and_cap() {
        let mut p = LoadProfile::named("w");
        assert_eq!(p.workers, 0);
        assert!(!toml::to_string(&p).unwrap().contains("workers"));
        p.workers = 4;
        let back: LoadProfile = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.workers, 4);
        // Old profiles (no field) load with the default.
        let old: LoadProfile = toml::from_str("name = \"old\"\nvus = 3\n").unwrap();
        assert_eq!(old.workers, 0);
        // auto = cores, never more than the VUs, the cap, or 1 at least.
        assert_eq!(old.effective_workers(16), 3);
        assert_eq!(LoadProfile::named("a").effective_workers(8), 8);
        let mut big = LoadProfile::named("b");
        big.vus = 500;
        big.workers = 1000;
        assert_eq!(big.effective_workers(8), MAX_WORKERS as usize);
        big.workers = 0;
        assert_eq!(big.effective_workers(0), 1);
        let mut open = LoadProfile::named("o");
        open.executor = Executor::ArrivalRate;
        open.rate = 2.0;
        assert_eq!(open.effective_workers(8), 2);
    }

    #[test]
    fn validation_caps() {
        let mut p = LoadProfile::named("x");
        assert!(p.validate().is_ok());
        p.vus = 5000;
        assert!(p.validate().unwrap_err().contains("cap_vus"));
        p.cap_vus = 10_000;
        assert!(p.validate().is_ok());
        let mut r = LoadProfile::named("r");
        r.executor = Executor::ArrivalRate;
        r.rate = 9000.0;
        assert!(r.validate().unwrap_err().contains("cap_rate"));
    }
}
