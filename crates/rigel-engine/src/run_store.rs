//! Run history: every run is stored under
//! `<collection>/.rigel/runs/<timestamp>-<config>/` (local, gitignored).
//!
//! A record holds `summary.json` (the full [`RunSummary`], secrets masked),
//! `junit.xml`, `report.html`, `snapshot.json` (config and environment as
//! run) and `meta.json` (a few hundred bytes, written last: its presence marks
//! the record complete, so listing the history reads only `meta.json` files).
//! While a run is in progress, results stream to `results.ndjson`.
//!
//! Each request's response (status, headers, masked body) streams to
//! `responses.ndjson.zst` ([`responses`]); two records can then be diffed
//! field by field ([`diff`]) and one record per configuration pinned as the
//! baseline ([`baseline`]), whose diff lands in `baseline-check.json`.

pub mod baseline;
pub mod diff;
pub mod packet;
pub mod responses;
pub mod search;

use std::collections::{BTreeMap, HashMap};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rigel_model::run_config::RunConfig;
use rigel_model::{Collection, Environment};
use serde::{Deserialize, Serialize};

use crate::runner::{RequestResult, RunOptions, RunStats, RunSummary, Runner};
use crate::single::RunRuntime;
use baseline::BaselineDiff;
use responses::{ResponseSettings, ResponseSink, ResponseStore};

/// Run records live here, relative to the collection root.
pub const RUNS_PATH: &str = ".rigel/runs";
/// Largest serialized size of one failing result in a record.
pub const SNAPSHOT_CAP: usize = 256 * 1024;
/// Console budget kept for a passing request.
const PASS_CONSOLE_CAP: usize = 16 * 1024;
/// Records kept when no retention is configured.
pub const DEFAULT_KEEP_LAST: usize = 50;

/// Index entry of one stored run (`meta.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunMeta {
    /// Directory name, `YYYYMMDD-HHMMSS-<config>`; sorts by time.
    pub id: String,
    /// Saved run configuration name, if the run came from one.
    #[serde(default)]
    pub config: Option<String>,
    /// Collection name.
    pub collection: String,
    /// Environment name.
    #[serde(default)]
    pub environment: Option<String>,
    /// Start time, milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Whether the run passed.
    pub success: bool,
    /// Who produced the record: `desktop` or `cli`.
    #[serde(default)]
    pub source: String,
    /// Executed requests.
    #[serde(default)]
    pub requests: usize,
    /// Failed requests.
    #[serde(default)]
    pub requests_failed: usize,
    /// Passed assertions.
    #[serde(default)]
    pub tests_passed: usize,
    /// Failed assertions.
    #[serde(default)]
    pub tests_failed: usize,
    /// Requests that passed only after a retry.
    #[serde(default)]
    pub flaky: usize,
    /// Iterations run.
    #[serde(default)]
    pub iterations: u32,
    /// Seed of the run.
    #[serde(default)]
    pub seed: u64,
    /// The run was cancelled.
    #[serde(default)]
    pub cancelled: bool,
    /// The record this run repeated, if any.
    #[serde(default)]
    pub rerun_of: Option<String>,
}

/// Config and environment as they were when the run started (`snapshot.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The run configuration used, if any.
    #[serde(default)]
    pub config: Option<RunConfig>,
    /// Path of the configuration file relative to the collection.
    #[serde(default)]
    pub config_file: Option<String>,
    /// Environment name.
    #[serde(default)]
    pub environment: Option<String>,
    /// Environment variables with secret values masked.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Variable overrides of this particular run (matrix row, `Run with...`).
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
}

/// What [`RunWriter::finish`] needs besides the summary.
#[derive(Debug, Clone, Default)]
pub struct RunInfo {
    /// Run configuration used.
    pub config: Option<RunConfig>,
    /// Configuration file path relative to the collection.
    pub config_file: Option<String>,
    /// Environment used.
    pub environment: Option<Environment>,
    /// `desktop` or `cli`.
    pub source: String,
    /// Record this run repeated.
    pub rerun_of: Option<String>,
    /// Extra variable overrides of this run.
    pub overrides: BTreeMap<String, String>,
    /// Secret values to mask everywhere.
    pub secrets: Vec<String>,
}

/// How many records to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    /// Keep the newest N records.
    pub keep_last: Option<usize>,
    /// Drop records older than N days.
    pub max_age_days: Option<u64>,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            keep_last: Some(DEFAULT_KEEP_LAST),
            max_age_days: None,
        }
    }
}

/// Directory holding the records of `root`.
pub fn runs_dir(root: &Path) -> PathBuf {
    root.join(RUNS_PATH)
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `(year, month, day, hour, minute, second)` in UTC for epoch milliseconds.
pub fn civil(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `2026-12-02 14:03:09` (UTC).
pub fn format_time(ms: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(ms);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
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
    let s = s.trim_matches('-').to_owned();
    if s.is_empty() { "run".to_owned() } else { s }
}

fn ensure_ignored(root: &Path) -> std::io::Result<()> {
    let dir = root.join(".rigel");
    std::fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    // Local results stay out of git, but the files meant to be shared do not:
    // the collection policy and the secret-scan ignore list.
    let wanted = "*\n!.gitignore\n!policy.toml\n!scan-ignore\n";
    match std::fs::read_to_string(&ignore) {
        Ok(t) if t != "*\n" => {}
        _ => std::fs::write(ignore, wanted)?,
    }
    Ok(())
}

/// Replace every secret value in `s`, in any of its encoded forms
/// ([`rigel_secretscan::secret_forms`]), with `***` (short secrets only where
/// they stand as a whole token, see [`replace_secret`]).
pub fn mask(s: &str, secrets: &[String]) -> String {
    let mut out = s.to_owned();
    mask_in_place(&mut out, &all_forms(secrets));
    out
}

/// Every encoded form of every secret, longest first.
fn all_forms(secrets: &[String]) -> Vec<String> {
    let mut forms: Vec<String> = secrets
        .iter()
        .filter(|v| !v.is_empty())
        .flat_map(|v| rigel_secretscan::secret_forms(v))
        .collect();
    forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
    forms.dedup();
    forms
}

/// Secrets shorter than this are masked only as whole tokens: a short value
/// such as `rigel` also occurs inside ordinary words (`rigel-test`).
pub const SHORT_SECRET_LEN: usize = 8;

/// `text` with `secret` replaced by `***`, or `None` when nothing matched.
/// A secret shorter than [`SHORT_SECRET_LEN`] matches only where it is not
/// part of a longer word (letters, digits, `_` and `-` on either side).
pub fn replace_secret(text: &str, secret: &str) -> Option<String> {
    if secret.is_empty() || !text.contains(secret) {
        return None;
    }
    if secret.len() >= SHORT_SECRET_LEN {
        return Some(text.replace(secret, "***"));
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (i, _) in text.match_indices(secret) {
        let end = i + secret.len();
        let joined = text[..i].chars().next_back().is_some_and(is_word)
            || text[end..].chars().next().is_some_and(is_word);
        if joined {
            continue;
        }
        out.push_str(&text[last..i]);
        out.push_str("***");
        last = end;
    }
    if last == 0 {
        return None;
    }
    out.push_str(&text[last..]);
    Some(out)
}

/// Mask `forms` (from [`all_forms`]) in `s`.
fn mask_in_place(s: &mut String, forms: &[String]) {
    for f in forms {
        if let Some(m) = replace_secret(s, f) {
            *s = m;
        }
    }
}

/// Mask `forms` (from [`all_forms`]) recursively inside a JSON value.
fn mask_json_value(v: &mut serde_json::Value, forms: &[String]) {
    match v {
        serde_json::Value::String(s) => mask_in_place(s, forms),
        serde_json::Value::Array(arr) => {
            for item in arr {
                mask_json_value(item, forms);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                mask_json_value(val, forms);
            }
        }
        _ => {}
    }
}

/// Mask `forms` (from [`all_forms`]) in every string of `r`.
fn mask_result(r: &mut RequestResult, secrets: &[String]) {
    if secrets.is_empty() {
        return;
    }
    mask_in_place(&mut r.url, secrets);
    mask_in_place(&mut r.status_text, secrets);
    if let Some(e) = r.error.as_mut() {
        mask_in_place(e, secrets);
    }
    for c in &mut r.console {
        mask_in_place(&mut c.message, secrets);
    }
    for t in &mut r.tests {
        mask_in_place(&mut t.name, secrets);
        if let Some(e) = t.error.as_mut() {
            mask_in_place(e, secrets);
        }
    }
    for st in &mut r.steps {
        mask_in_place(&mut st.target, secrets);
        mask_in_place(&mut st.outcome, secrets);
    }
    for val in r.published.values_mut() {
        mask_json_value(val, secrets);
    }
}

/// Mask `secrets` in every string of the summary.
pub fn mask_summary(s: &mut RunSummary, secrets: &[String]) {
    let secrets = &all_forms(secrets);
    for r in &mut s.results {
        mask_result(r, secrets);
    }
    for h in &mut s.hooks {
        if let Some(e) = h.error.as_mut() {
            mask_in_place(e, secrets);
        }
        for c in &mut h.console {
            mask_in_place(&mut c.message, secrets);
        }
        for t in &mut h.tests {
            if let Some(e) = t.error.as_mut() {
                mask_in_place(e, secrets);
            }
        }
    }
}

fn truncate(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("... [truncated]");
    }
}

/// Cap what a stored result keeps: passing requests drop the visualizer and
/// keep a small console; failing requests keep everything up to
/// [`SNAPSHOT_CAP`] serialized bytes.
pub fn cap_result(r: &mut RequestResult) {
    if !r.failed() {
        r.visualizer = None;
        let mut budget = PASS_CONSOLE_CAP;
        r.console.retain_mut(|c| {
            if budget == 0 {
                return false;
            }
            truncate(&mut c.message, budget);
            budget = budget.saturating_sub(c.message.len());
            true
        });
        return;
    }
    let size = |r: &RequestResult| serde_json::to_vec(r).map(|v| v.len()).unwrap_or(0);
    if size(r) <= SNAPSHOT_CAP {
        return;
    }
    r.visualizer = None;
    for c in &mut r.console {
        truncate(&mut c.message, 2048);
    }
    if let Some(e) = r.error.as_mut() {
        truncate(e, 16 * 1024);
    }
    for t in &mut r.tests {
        if let Some(e) = t.error.as_mut() {
            truncate(e, 4096);
        }
    }
    // Halve the console until it fits (a handful of passes, not one per line).
    while size(r) > SNAPSHOT_CAP && !r.console.is_empty() {
        r.console.truncate(r.console.len() / 2);
    }
}

/// Writes one record, streaming results to disk as they arrive.
pub struct RunWriter {
    root: PathBuf,
    dir: PathBuf,
    id: String,
    started_ms: u64,
    secrets: Vec<String>,
    /// Every encoded form of `secrets` ([`all_forms`]), for streamed results.
    forms: Vec<String>,
    stream: Option<BufWriter<std::fs::File>>,
    responses: Option<Arc<ResponseStore>>,
}

/// Small summary of a record's diff against its baseline (`baseline-check.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineCheck {
    /// Baseline record id.
    pub baseline: String,
    /// Requests that differ.
    pub differing: usize,
    /// Total differences.
    pub changes: usize,
}

/// File name of the baseline summary inside a record.
pub const BASELINE_CHECK_FILE: &str = "baseline-check.json";

/// The baseline summary of record `id`, if it was diffed against one.
pub fn read_baseline_check(root: &Path, id: &str) -> Option<BaselineCheck> {
    let text = std::fs::read_to_string(runs_dir(root).join(id).join(BASELINE_CHECK_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

impl RunWriter {
    /// Start a record for `config` (a name, or none) under `root`.
    pub fn begin(root: &Path, config: Option<&str>, secrets: Vec<String>) -> std::io::Result<Self> {
        ensure_ignored(root)?;
        let started_ms = now_ms();
        let (y, mo, d, h, mi, s) = civil(started_ms);
        let base = format!(
            "{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{}",
            slug(config.unwrap_or("adhoc"))
        );
        let mut id = base.clone();
        let mut n = 1;
        while runs_dir(root).join(&id).exists() {
            n += 1;
            id = format!("{base}-{n}");
        }
        let dir = runs_dir(root).join(&id);
        std::fs::create_dir_all(&dir)?;
        let stream = BufWriter::new(std::fs::File::create(dir.join("results.ndjson"))?);
        Ok(Self {
            root: root.to_owned(),
            dir,
            id,
            started_ms,
            forms: all_forms(&secrets),
            secrets,
            stream: Some(stream),
            responses: None,
        })
    }

    /// Start keeping responses (status, headers, masked bodies) in this
    /// record; set the returned sink as [`RunOptions::responses`]. `None` when
    /// `settings.mode` is off or the file cannot be created.
    pub fn response_sink(&mut self, settings: ResponseSettings) -> Option<Arc<dyn ResponseSink>> {
        if settings.mode == responses::ResponseMode::Off {
            return None;
        }
        if self.responses.is_none() {
            let store = ResponseStore::create(&self.dir, settings, self.secrets.clone()).ok()?;
            self.responses = Some(Arc::new(store));
        }
        self.responses.clone().map(|s| s as Arc<dyn ResponseSink>)
    }

    /// Id (directory name) of the record being written.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Append one finished request to the on-disk stream.
    pub fn push(&mut self, r: &RequestResult) {
        let Some(w) = self.stream.as_mut() else {
            return;
        };
        let mut r = r.clone();
        mask_result(&mut r, &self.forms);
        cap_result(&mut r);
        let ok = serde_json::to_writer(&mut *w, &r).is_ok() && w.write_all(b"\n").is_ok();
        if !ok {
            self.stream = None;
        }
    }

    /// Abandon the record (a cancelled run): remove its directory.
    pub fn discard(mut self) {
        drop(self.stream.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    /// Finish the record: write the summary, reports, snapshot and meta.
    pub fn finish(self, summary: &RunSummary, info: &RunInfo) -> std::io::Result<RunMeta> {
        self.finish_full(summary, info).map(|(m, _)| m)
    }

    /// [`RunWriter::finish`], then diff against the configuration's baseline
    /// when one is pinned and responses were kept (summary in
    /// `baseline-check.json`). The second value is `None` when there was
    /// nothing to diff against, and the diff's error when it failed.
    pub fn finish_full(
        mut self,
        summary: &RunSummary,
        info: &RunInfo,
    ) -> std::io::Result<(RunMeta, Option<std::io::Result<BaselineDiff>>)> {
        drop(self.stream.take());
        let _ = std::fs::remove_file(self.dir.join("results.ndjson"));
        let mut secrets = self.secrets.clone();
        secrets.extend(info.secrets.iter().cloned());
        let mut kept_responses = false;
        if let Some(store) = self.responses.take() {
            // Secrets learned after a response was written (resolved late, or
            // only reported at the end): mask the file again.
            let done = store.finish().and_then(|used| {
                let late: Vec<String> = secrets
                    .iter()
                    .filter(|v| v.len() >= 4 && !used.contains(*v))
                    .cloned()
                    .collect();
                if late.is_empty() {
                    Ok(())
                } else {
                    responses::remask(store.path(), &late)
                }
            });
            match done {
                Ok(()) => kept_responses = true,
                // Never leave a file that may hold an unmasked secret.
                Err(_) => {
                    let _ = std::fs::remove_file(store.path());
                }
            }
        }
        let mut s = summary.clone();
        mask_summary(&mut s, &secrets);
        for r in &mut s.results {
            cap_result(r);
        }

        let file = std::fs::File::create(self.dir.join("summary.json"))?;
        let mut w = BufWriter::new(file);
        serde_json::to_writer(&mut w, &s).map_err(std::io::Error::other)?;
        w.flush()?;
        std::fs::write(self.dir.join("report.html"), crate::report_html::html(&s))?;
        let junit = crate::report_junit::junit(&s).map_err(std::io::Error::other)?;
        std::fs::write(self.dir.join("junit.xml"), junit)?;

        let mut variables = BTreeMap::new();
        if let Some(env) = &info.environment {
            for v in env.variables.iter().filter(|v| v.enabled) {
                let val = if v.secret {
                    "***".to_owned()
                } else {
                    mask(&v.value, &secrets)
                };
                variables.insert(v.key.clone(), val);
            }
        }
        let overrides = info
            .overrides
            .iter()
            .map(|(k, v)| (k.clone(), mask(v, &secrets)))
            .collect();
        let snap = Snapshot {
            config: info.config.clone(),
            config_file: info.config_file.clone(),
            environment: info.environment.as_ref().map(|e| e.name.clone()),
            variables,
            overrides,
        };
        std::fs::write(
            self.dir.join("snapshot.json"),
            serde_json::to_vec_pretty(&snap).map_err(std::io::Error::other)?,
        )?;

        let meta = RunMeta {
            id: self.id.clone(),
            config: info.config.as_ref().map(|c| c.name.clone()),
            collection: s.collection.clone(),
            environment: s.environment.clone(),
            started_ms: self.started_ms,
            duration_ms: s.duration_ms,
            success: s.success(),
            source: info.source.clone(),
            requests: s.stats.requests,
            // Requests with a transport error or a failed assertion.
            requests_failed: s
                .results
                .iter()
                .filter(|r| r.failed() && !r.quarantined)
                .count(),
            tests_passed: s.stats.tests_passed,
            tests_failed: s.stats.tests_failed,
            flaky: s.stats.requests_flaky,
            iterations: s.stats.iterations,
            seed: s.seed,
            cancelled: s.cancelled,
            rerun_of: info.rerun_of.clone(),
        };
        // meta.json last: it marks the record complete.
        std::fs::write(
            self.dir.join("meta.json"),
            serde_json::to_vec_pretty(&meta).map_err(std::io::Error::other)?,
        )?;
        let check = if kept_responses {
            match baseline::diff_against_baseline(&self.root, &meta.id) {
                Ok(Some(d)) => {
                    let c = BaselineCheck {
                        baseline: d.baseline.clone(),
                        differing: d.differing(),
                        changes: d.diff.change_count(),
                    };
                    if let Ok(bytes) = serde_json::to_vec_pretty(&c) {
                        let _ = std::fs::write(self.dir.join(BASELINE_CHECK_FILE), bytes);
                    }
                    Some(Ok(d))
                }
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            }
        } else {
            None
        };
        let retention = load_retention(&self.root);
        let _ = prune(&self.root, retention, now_ms());
        Ok((meta, check))
    }
}

/// Write a record for an already finished summary (used by the CLI and tests).
pub fn save_run(root: &Path, summary: &RunSummary, info: &RunInfo) -> std::io::Result<RunMeta> {
    let w = RunWriter::begin(
        root,
        info.config.as_ref().map(|c| c.name.as_str()),
        info.secrets.clone(),
    )?;
    w.finish(summary, info)
}

/// Read one record's index entry.
pub fn read_meta(root: &Path, id: &str) -> std::io::Result<RunMeta> {
    let text = std::fs::read_to_string(runs_dir(root).join(id).join("meta.json"))?;
    serde_json::from_str(&text).map_err(std::io::Error::other)
}

/// Ids of all complete records, newest first. Reads directory names only.
pub fn list_ids(root: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(runs_dir(root)) else {
        return vec![];
    };
    let mut ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("meta.json").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}

/// Index entries, newest first; `config` filters by configuration name and
/// `limit` stops reading early.
pub fn list_runs(root: &Path, config: Option<&str>, limit: usize) -> Vec<RunMeta> {
    let mut out = Vec::new();
    for id in list_ids(root) {
        if out.len() >= limit {
            break;
        }
        if let Ok(m) = read_meta(root, &id)
            && config.is_none_or(|c| m.config.as_deref() == Some(c))
        {
            out.push(m);
        }
    }
    out
}

/// Load the full summary of a record.
pub fn load_summary(root: &Path, id: &str) -> std::io::Result<RunSummary> {
    let file = std::fs::File::open(runs_dir(root).join(id).join("summary.json"))?;
    serde_json::from_reader(std::io::BufReader::new(file)).map_err(std::io::Error::other)
}

/// Load the config/environment snapshot of a record.
pub fn load_snapshot(root: &Path, id: &str) -> std::io::Result<Snapshot> {
    let text = std::fs::read_to_string(runs_dir(root).join(id).join("snapshot.json"))?;
    serde_json::from_str(&text).map_err(std::io::Error::other)
}

/// Path of a file of a record (`report.html`, `junit.xml`, `summary.json`).
pub fn record_file(root: &Path, id: &str, name: &str) -> PathBuf {
    runs_dir(root).join(id).join(name)
}

/// Refuse ids that could leave the runs directory.
fn check_id(id: &str) -> std::io::Result<()> {
    if id.is_empty() || id.contains(['/', '\\']) || id.starts_with('.') {
        return Err(std::io::Error::other("invalid run id"));
    }
    Ok(())
}

/// Delete one record.
pub fn delete_run(root: &Path, id: &str) -> std::io::Result<()> {
    check_id(id)?;
    std::fs::remove_dir_all(runs_dir(root).join(id))
}

/// Retention stored for this collection (default: keep the last 50).
pub fn load_retention(root: &Path) -> Retention {
    std::fs::read_to_string(runs_dir(root).join("retention.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Persist the retention setting.
pub fn save_retention(root: &Path, r: Retention) -> std::io::Result<()> {
    ensure_ignored(root)?;
    std::fs::create_dir_all(runs_dir(root))?;
    std::fs::write(
        runs_dir(root).join("retention.json"),
        serde_json::to_vec_pretty(&r).map_err(std::io::Error::other)?,
    )
}

/// Remove records beyond `r`; incomplete records older than an hour go too.
/// Returns the removed ids.
pub fn prune(root: &Path, r: Retention, now: u64) -> std::io::Result<Vec<String>> {
    let mut removed = Vec::new();
    let Ok(rd) = std::fs::read_dir(runs_dir(root)) else {
        return Ok(removed);
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() && !p.join("meta.json").is_file() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d > Duration::from_secs(3600));
            if old && std::fs::remove_dir_all(&p).is_ok() {
                removed.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let ids = list_ids(root);
    // A pinned baseline is never pruned.
    let pinned = baseline::pinned_ids(root);
    for (i, id) in ids.iter().enumerate() {
        if pinned.contains(id) {
            continue;
        }
        let too_many = r.keep_last.is_some_and(|n| i >= n);
        let too_old = r.max_age_days.is_some_and(|days| {
            read_meta(root, id).is_ok_and(|m| now.saturating_sub(m.started_ms) > days * 86_400_000)
        });
        if (too_many || too_old) && delete_run(root, id).is_ok() {
            removed.push(id.clone());
        }
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Compare
// ---------------------------------------------------------------------------

/// Pass/fail of one assertion (or a request-level error) in a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestChange {
    /// `path` of the request.
    pub request: String,
    /// Assertion name, or `(request)` for a transport or script error.
    pub test: String,
    /// Failure message in the newer run, when failing.
    pub message: Option<String>,
}

/// Timing of one request in two runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimingDelta {
    /// Request path.
    pub request: String,
    /// Mean time in run A (ms).
    pub a_ms: u64,
    /// Mean time in run B (ms).
    pub b_ms: u64,
}

impl TimingDelta {
    /// `b - a` in milliseconds.
    pub fn delta(&self) -> i64 {
        self.b_ms as i64 - self.a_ms as i64
    }

    /// Relative change `((b - a) / a) * 100.0`, or `None` when `a_ms == 0`.
    pub fn percent_change(&self) -> Option<f64> {
        diff::is_latency_regression(self.a_ms, self.b_ms).1
    }

    /// Whether this request meets the latency regression threshold
    /// (`>= +50%` and `>= +50 ms`).
    pub fn is_regression(&self) -> bool {
        diff::is_latency_regression(self.a_ms, self.b_ms).2
    }
}

/// What changed between an older run A and a newer run B.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Comparison {
    /// Passing in A, failing in B.
    pub newly_failing: Vec<TestChange>,
    /// Failing in A, passing in B.
    pub fixed: Vec<TestChange>,
    /// Failing in both.
    pub still_failing: Vec<TestChange>,
    /// Only in B.
    pub added: Vec<TestChange>,
    /// Only in A.
    pub removed: Vec<TestChange>,
    /// Requests present in both, slowest regression first.
    pub timings: Vec<TimingDelta>,
    /// Total duration of A and B (ms).
    pub duration_ms: (u64, u64),
}

fn outcomes(s: &RunSummary) -> HashMap<(String, String), (bool, Option<String>)> {
    let mut m = HashMap::new();
    for r in s.results.iter().filter(|r| !r.skipped) {
        if let Some(e) = &r.error {
            m.insert(
                (r.path.clone(), "(request)".to_owned()),
                (false, Some(e.clone())),
            );
        }
        for t in &r.tests {
            let failed = t.status == rigel_script::TestStatus::Failed;
            let e = m
                .entry((r.path.clone(), t.name.clone()))
                .or_insert((true, None));
            if failed {
                *e = (false, t.error.clone());
            }
        }
    }
    m
}

fn mean_times(s: &RunSummary) -> BTreeMap<String, u64> {
    let mut acc: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for r in s.results.iter().filter(|r| !r.skipped) {
        let e = acc.entry(r.path.clone()).or_default();
        e.0 += r.time_ms;
        e.1 += 1;
    }
    acc.into_iter()
        .map(|(k, (t, n))| (k, t / n.max(1)))
        .collect()
}

/// Compare an older run `a` with a newer run `b`.
pub fn compare(a: &RunSummary, b: &RunSummary) -> Comparison {
    let (oa, ob) = (outcomes(a), outcomes(b));
    let mut c = Comparison {
        duration_ms: (a.duration_ms, b.duration_ms),
        ..Comparison::default()
    };
    let change = |k: &(String, String), msg: Option<String>| TestChange {
        request: k.0.clone(),
        test: k.1.clone(),
        message: msg,
    };
    let mut keys: Vec<_> = ob.keys().chain(oa.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    for k in &keys {
        match (oa.get(k), ob.get(k)) {
            (Some((true, _)), Some((false, m))) => c.newly_failing.push(change(k, m.clone())),
            (Some((false, _)), Some((true, _))) => c.fixed.push(change(k, None)),
            (Some((false, _)), Some((false, m))) => c.still_failing.push(change(k, m.clone())),
            (None, Some((ok, m))) => c.added.push(change(k, (!ok).then(|| m.clone()).flatten())),
            (Some(_), None) => c.removed.push(change(k, None)),
            _ => {}
        }
    }
    let (ta, tb) = (mean_times(a), mean_times(b));
    for (k, av) in &ta {
        if let Some(bv) = tb.get(k) {
            c.timings.push(TimingDelta {
                request: k.clone(),
                a_ms: *av,
                b_ms: *bv,
            });
        }
    }
    c.timings.sort_by_key(|t| std::cmp::Reverse(t.delta()));
    c
}

// ---------------------------------------------------------------------------
// Running a configuration
// ---------------------------------------------------------------------------

/// Parse an iteration data file by extension: `.json` (array of objects) or CSV
/// with a header row.
pub fn parse_data(name: &str, text: &str) -> Result<Vec<rigel_script::VarMap>, String> {
    if name.to_ascii_lowercase().ends_with(".json") {
        let rows: Vec<serde_json::Map<String, serde_json::Value>> =
            serde_json::from_str(text).map_err(|e| format!("invalid JSON data file: {e}"))?;
        return Ok(rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(k, v)| match v {
                        serde_json::Value::String(s) => (k, s),
                        other => (k, other.to_string()),
                    })
                    .collect()
            })
            .collect());
    }
    let mut records: Vec<Vec<String>> = Vec::new();
    let (mut rec, mut field, mut in_q) = (Vec::new(), String::new(), false);
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if in_q {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_q = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => in_q = true,
            ',' => rec.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut rec));
            }
            _ => field.push(c),
        }
    }
    if in_q {
        return Err("unterminated quote in CSV data file".to_owned());
    }
    if !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        records.push(rec);
    }
    records.retain(|r| !(r.len() == 1 && r[0].is_empty()));
    let mut it = records.into_iter();
    let Some(header) = it.next() else {
        return Ok(vec![]);
    };
    Ok(it
        .map(|row| header.iter().cloned().zip(row).collect())
        .collect())
}

/// Apply a saved configuration to engine options: selection, environment,
/// iterations, data file, pacing, retries, parallelism and variable overrides.
/// The request timeout belongs to the HTTP client; read it from
/// [`RunConfig::timeout_ms`].
pub fn apply_config(
    cfg: &RunConfig,
    collection: &Collection,
    root: &Path,
    opts: &mut RunOptions,
) -> Result<(), String> {
    opts.selection = cfg.selection.clone();
    if let Some(name) = &cfg.environment {
        let env = collection
            .environment(name)
            .ok_or_else(|| format!("no environment named {name:?}"))?;
        opts.environment = Some(env.clone());
    }
    opts.iterations = cfg.iterations;
    opts.correlate = cfg.correlate;
    if let Some(file) = &cfg.data_file {
        let path = root.join(file);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        opts.data = parse_data(file, &text)?;
    }
    if cfg.delay_ms > 0 {
        opts.delay = Some(Duration::from_millis(cfg.delay_ms));
    }
    opts.bail = cfg.bail;
    if cfg.retries.is_some() {
        opts.retries = cfg.retries;
    }
    if let Some(p) = cfg.parallel {
        opts.parallel = p;
    }
    opts.environment_overrides.extend(cfg.variables.clone());
    if cfg.seed.is_some() {
        opts.seed = cfg.seed;
    }
    let hook = |file: &Option<String>| -> Result<Option<rigel_model::Script>, String> {
        let Some(f) = file else { return Ok(None) };
        let path = root.join(f);
        let code = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        let lang = if f.ends_with(".py") {
            rigel_model::ScriptLang::Python
        } else {
            rigel_model::ScriptLang::Js
        };
        Ok(Some(rigel_model::Script { lang, code }))
    };
    if cfg.before_all.is_some() {
        opts.before_all = hook(&cfg.before_all)?;
    }
    if cfg.after_all.is_some() {
        opts.after_all = hook(&cfg.after_all)?;
    }
    Ok(())
}

/// Merge matrix rows into one summary: results are concatenated with the
/// iteration number continuing across rows; stats add up.
pub fn merge_summaries(mut parts: Vec<RunSummary>) -> RunSummary {
    let mut first = parts.remove(0);
    for p in parts {
        let offset = first.stats.iterations;
        first.results.extend(p.results.into_iter().map(|mut r| {
            r.iteration += offset;
            r
        }));
        first.hooks.extend(p.hooks);
        first.duration_ms += p.duration_ms;
        first.cancelled |= p.cancelled;
        let (a, b) = (&mut first.stats, p.stats);
        *a = RunStats {
            iterations: a.iterations + b.iterations,
            requests: a.requests + b.requests,
            requests_failed: a.requests_failed + b.requests_failed,
            requests_skipped: a.requests_skipped + b.requests_skipped,
            tests_passed: a.tests_passed + b.tests_passed,
            tests_failed: a.tests_failed + b.tests_failed,
            tests_skipped: a.tests_skipped + b.tests_skipped,
            requests_flaky: a.requests_flaky + b.requests_flaky,
            requests_quarantined: a.requests_quarantined + b.requests_quarantined,
            hooks_failed: a.hooks_failed + b.hooks_failed,
        };
    }
    first
}

/// Run `opts` once per matrix row (one pass when `combos` is just the empty
/// row), streaming results to `on_result`, and merge the summaries.
pub async fn run_matrix(
    runner: &Runner,
    collection: &Collection,
    opts: &RunOptions,
    combos: &[Vec<(String, String)>],
    mut on_result: impl FnMut(&RequestResult),
) -> (RunSummary, RunRuntime) {
    let mut parts = Vec::new();
    let mut runtime = RunRuntime::default();
    for row in combos {
        let mut o = opts.clone();
        o.environment_overrides.extend(row.iter().cloned());
        let (s, rt) = runner.run_full(collection, &o, &mut on_result).await;
        let stop = s.cancelled || (opts.bail && !s.success());
        parts.push(s);
        runtime.secrets.extend(rt.secrets);
        runtime.warnings.extend(rt.warnings);
        runtime.wire_headers.extend(rt.wire_headers);
        if stop {
            break;
        }
    }
    runtime.secrets.sort();
    runtime.secrets.dedup();
    (merge_summaries(parts), runtime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_script::{ConsoleLine, TestResult, TestStatus};

    fn result(path: &str, ok: bool, ms: u64) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: path.into(),
            name: path.into(),
            folders: vec![],
            method: "GET".into(),
            url: format!("http://x/{path}?token=SECRET123"),
            status: Some(if ok { 200 } else { 500 }),
            status_text: String::new(),
            time_ms: ms,
            time_us: 0,
            size: 10,
            tests: vec![TestResult {
                name: "status ok".into(),
                status: if ok {
                    TestStatus::Passed
                } else {
                    TestStatus::Failed
                },
                error: (!ok).then(|| "expected 200".to_owned()),
            }],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            published: Default::default(),
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    pub(crate) fn summary(rs: Vec<RequestResult>) -> RunSummary {
        let failed = rs.iter().filter(|r| r.failed()).count();
        RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "demo".into(),
            environment: Some("local".into()),
            stats: RunStats {
                iterations: 1,
                requests: rs.len(),
                requests_failed: failed,
                tests_passed: rs.len() - failed,
                tests_failed: failed,
                ..RunStats::default()
            },
            results: rs,
            duration_ms: 42,
            seed: 7,
            run_id: "abc".into(),
            hooks: vec![],
            cancelled: false,
            variables: Default::default(),
        }
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(format_time(1_764_684_189_000), "2025-12-02 14:03:09");
        assert_eq!(civil(951_782_400_000).1, 2); // 2000-02-29
    }

    #[test]
    fn short_secrets_mask_whole_tokens_only() {
        let short = vec!["rigel".to_owned()];
        assert_eq!(
            mask("GET http://h/rigel-test", &short),
            "GET http://h/rigel-test"
        );
        assert_eq!(mask("myrigel rigels", &short), "myrigel rigels");
        assert_eq!(
            mask("postgres://u:rigel@db password=rigel; \"rigel\"", &short),
            "postgres://u:***@db password=***; \"***\""
        );
        assert_eq!(mask("rigel", &short), "***");
        // Long secrets are still masked anywhere.
        let long = vec!["s3cr3t-token-value".to_owned()];
        assert_eq!(mask("xs3cr3t-token-valuey", &long), "x***y");
    }

    #[test]
    fn write_read_and_mask() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = RunConfig::named("Smoke");
        cfg.selection = vec!["a".into()];
        let mut w = RunWriter::begin(dir.path(), Some("Smoke"), vec!["SECRET123".into()]).unwrap();
        let rs = vec![result("a", true, 10), result("b", false, 20)];
        for r in &rs {
            w.push(r);
        }
        let ndjson = std::fs::read_to_string(w.dir.join("results.ndjson")).unwrap();
        // Buffered; the stream file exists while the run is in progress.
        assert!(!ndjson.contains("SECRET123"));
        let info = RunInfo {
            config: Some(cfg),
            source: "cli".into(),
            ..RunInfo::default()
        };
        let meta = w.finish(&summary(rs), &info).unwrap();
        assert!(meta.id.ends_with("-smoke"));
        assert!(!meta.success);
        assert_eq!(meta.requests_failed, 1);
        let rd = dir.path().join(".rigel/runs").join(&meta.id);
        for f in [
            "summary.json",
            "report.html",
            "junit.xml",
            "snapshot.json",
            "meta.json",
        ] {
            let text = std::fs::read_to_string(rd.join(f)).unwrap();
            assert!(!text.contains("SECRET123"), "{f} leaked a secret");
        }
        assert!(!rd.join("results.ndjson").exists());
        let loaded = load_summary(dir.path(), &meta.id).unwrap();
        assert_eq!(loaded.results.len(), 2);
        assert!(loaded.results[1].url.contains("***"));
        assert_eq!(read_meta(dir.path(), &meta.id).unwrap(), meta);
        assert_eq!(list_runs(dir.path(), Some("Smoke"), 10).len(), 1);
        assert!(list_runs(dir.path(), Some("Other"), 10).is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".rigel/.gitignore")).unwrap(),
            "*\n!.gitignore\n!policy.toml\n!scan-ignore\n"
        );
        assert_eq!(
            load_snapshot(dir.path(), &meta.id)
                .unwrap()
                .config
                .unwrap()
                .name,
            "Smoke"
        );
    }

    #[test]
    fn late_secrets_are_masked_in_stored_responses() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = RunWriter::begin(dir.path(), None, vec!["EARLY-SECRET".into()]).unwrap();
        let sink = w.response_sink(ResponseSettings::default()).unwrap();
        let resp = crate::http::HttpResponse {
            status: 200,
            status_text: "OK".into(),
            http_version: "HTTP/1.1".into(),
            final_url: "http://x/a".into(),
            headers: vec![rigel_script::Header {
                key: "X-Late".into(),
                value: "LATE-SECRET".into(),
            }],
            body: bytes::Bytes::from_static(br#"{"a":"EARLY-SECRET","b":"LATE-SECRET"}"#),
            spool: None,
            request: None,
            timing: Default::default(),
        };
        let r = result("a", true, 1);
        sink.record(&r, Some(&resp), &[]);
        drop(sink);
        let info = RunInfo {
            secrets: vec!["LATE-SECRET".into()],
            ..RunInfo::default()
        };
        let meta = w.finish(&summary(vec![r]), &info).unwrap();
        let stored = responses::load_responses(dir.path(), &meta.id).unwrap();
        let text = serde_json::to_string(&stored).unwrap();
        assert!(
            !text.contains("EARLY-SECRET") && !text.contains("LATE-SECRET"),
            "{text}"
        );
        assert_eq!(stored[0].header("x-late"), Some("***"));
        assert!(responses::load_responses(dir.path(), "../x").is_err());
    }

    #[test]
    fn caps_failing_snapshots() {
        let mut r = result("a", false, 1);
        r.console = (0..400)
            .map(|_| ConsoleLine {
                level: "log".into(),
                message: "x".repeat(10_000),
                source: None,
            })
            .collect();
        cap_result(&mut r);
        assert!(serde_json::to_vec(&r).unwrap().len() <= SNAPSHOT_CAP);
        // A passing request keeps only a small console.
        let mut p = result("a", true, 1);
        p.console = r.console.clone();
        cap_result(&mut p);
        assert!(serde_json::to_vec(&p).unwrap().len() < PASS_CONSOLE_CAP + 4096);
    }

    #[test]
    fn prune_by_count_and_age() {
        let dir = tempfile::tempdir().unwrap();
        let s = summary(vec![result("a", true, 1)]);
        let mut ids = vec![];
        for _ in 0..5 {
            ids.push(save_run(dir.path(), &s, &RunInfo::default()).unwrap().id);
        }
        assert_eq!(list_ids(dir.path()).len(), 5);
        let removed = prune(
            dir.path(),
            Retention {
                keep_last: Some(2),
                max_age_days: None,
            },
            now_ms(),
        )
        .unwrap();
        assert_eq!(removed.len(), 3);
        assert_eq!(list_ids(dir.path()).len(), 2);
        // The newest two survive.
        ids.sort();
        assert_eq!(list_ids(dir.path())[0], *ids.last().unwrap());
        let removed = prune(
            dir.path(),
            Retention {
                keep_last: None,
                max_age_days: Some(1),
            },
            now_ms() + 3 * 86_400_000,
        )
        .unwrap();
        assert_eq!(removed.len(), 2);
        assert!(list_ids(dir.path()).is_empty());
        save_retention(
            dir.path(),
            Retention {
                keep_last: Some(1),
                max_age_days: None,
            },
        )
        .unwrap();
        assert_eq!(load_retention(dir.path()).keep_last, Some(1));
    }

    #[test]
    fn auto_prune_on_finish() {
        let dir = tempfile::tempdir().unwrap();
        save_retention(
            dir.path(),
            Retention {
                keep_last: Some(2),
                max_age_days: None,
            },
        )
        .unwrap();
        let s = summary(vec![result("a", true, 1)]);
        for _ in 0..4 {
            save_run(dir.path(), &s, &RunInfo::default()).unwrap();
        }
        assert_eq!(list_ids(dir.path()).len(), 2);
    }

    #[test]
    fn compare_finds_regressions_and_fixes() {
        let a = summary(vec![
            result("ok", true, 10),
            result("fixed", false, 10),
            result("broken", true, 10),
            result("gone", true, 5),
            result("still", false, 10),
        ]);
        let b = summary(vec![
            result("ok", true, 12),
            result("fixed", true, 10),
            result("broken", false, 40),
            result("new", true, 5),
            result("still", false, 10),
        ]);
        let c = compare(&a, &b);
        assert_eq!(c.newly_failing.len(), 1);
        assert_eq!(c.newly_failing[0].request, "broken");
        assert_eq!(c.newly_failing[0].message.as_deref(), Some("expected 200"));
        assert_eq!(c.fixed[0].request, "fixed");
        assert_eq!(c.still_failing[0].request, "still");
        assert_eq!(c.added[0].request, "new");
        assert_eq!(c.removed[0].request, "gone");
        assert_eq!(c.timings[0].request, "broken");
        assert_eq!(c.timings[0].delta(), 30);
    }

    #[test]
    fn data_files() {
        let rows = parse_data("d.csv", "a,b\n1,\"x,y\"\n2,z\n").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["b"], "x,y");
        let rows = parse_data("d.json", r#"[{"a":1,"b":"q"}]"#).unwrap();
        assert_eq!(rows[0]["a"], "1");
        assert!(parse_data("d.csv", "a\n\"x").is_err());
    }

    #[test]
    fn merge_continues_iterations() {
        let m = merge_summaries(vec![
            summary(vec![result("a", true, 1)]),
            summary(vec![result("a", false, 1)]),
        ]);
        assert_eq!(m.results.len(), 2);
        assert_eq!(m.results[1].iteration, 1);
        assert_eq!(m.stats.requests_failed, 1);
        assert_eq!(m.stats.iterations, 2);
        assert_eq!(m.duration_ms, 84);
    }

    #[test]
    fn mask_summary_and_save_run_mask_published_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = result("orders/create.req.toml", false, 20);
        r.published
            .insert("raw".into(), serde_json::json!("prefix SECRET123 suffix"));
        r.published.insert(
            "nested".into(),
            serde_json::json!({
                "conn": "Server=db;Password=SECRET123;Db=orders",
                "items": ["ok", "SECRET123"]
            }),
        );
        let info = RunInfo {
            source: "cli".into(),
            secrets: vec!["SECRET123".into()],
            ..RunInfo::default()
        };
        let meta = save_run(dir.path(), &summary(vec![r]), &info).unwrap();
        let loaded = load_summary(dir.path(), &meta.id).unwrap();
        let pub_json = serde_json::to_string(&loaded.results[0].published).unwrap();
        assert!(!pub_json.contains("SECRET123"), "{pub_json}");
        assert!(pub_json.contains("***"), "{pub_json}");
    }
}
