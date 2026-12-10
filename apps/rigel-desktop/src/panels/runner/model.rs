//! Runner view-model: configuration, run state machine, data files, exports.
//! Pure logic, no gpui, unit tested.

use std::path::Path;
use std::time::Duration;

use rigel_engine::runner::{RequestResult, RunOptions, RunStats, RunSummary};
use rigel_model::{Collection, Folder, Item};
use rigel_script::{TestStatus, VarMap};

/// What the user configured for a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunConfig {
    /// Folder or request path to run; `None` runs everything.
    pub only: Option<String>,
    /// Environment name; `None` runs without one.
    pub environment: Option<String>,
    /// Number of iterations (at least 1; the data file's rows win when set).
    pub iterations: u32,
    /// Delay between requests in milliseconds.
    pub delay_ms: u64,
    /// Stop at the first failed request or test.
    pub bail: bool,
    /// Run once per selected value of every multi-choice variable.
    pub matrix: bool,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            only: None,
            environment: None,
            iterations: 1,
            delay_ms: 0,
            bail: false,
            matrix: false,
        }
    }
}

impl RunConfig {
    /// The choice-variable combinations a matrix run covers (empty: one plain run).
    pub fn matrix_combos(&self, collection: &Collection) -> Vec<rigel_engine::matrix::Combo> {
        if !self.matrix {
            return vec![];
        }
        let env = self
            .environment
            .as_ref()
            .and_then(|n| collection.environments.iter().find(|e| &e.name == n));
        rigel_engine::matrix::expand(&rigel_engine::matrix::axes_of(env))
    }

    /// Step iterations by `delta`, clamped to `1..=10_000`.
    pub fn step_iterations(&mut self, delta: i32) {
        let v = (self.iterations as i64 + delta as i64).clamp(1, 10_000);
        self.iterations = v as u32;
    }

    /// Step the delay by `delta` ms, clamped to `0..=60_000`.
    pub fn step_delay(&mut self, delta: i64) {
        self.delay_ms = (self.delay_ms as i64 + delta).clamp(0, 60_000) as u64;
    }

    /// Build engine options. `data` rows set the iteration count when non-empty.
    pub fn to_options(
        &self,
        collection: &Collection,
        data: Vec<VarMap>,
        base_dir: &Path,
        trust: rigel_engine::Trust,
    ) -> RunOptions {
        let environment = self
            .environment
            .as_ref()
            .and_then(|n| collection.environments.iter().find(|e| &e.name == n))
            .cloned();
        RunOptions {
            environment,
            // 0 = one iteration per data row (as the CLI); the engine uses 1 when there is no data.
            iterations: if data.is_empty() {
                self.iterations.max(1)
            } else {
                0
            },
            data,
            only: self.only.clone(),
            bail: self.bail,
            delay: (self.delay_ms > 0).then(|| Duration::from_millis(self.delay_ms)),
            base_dir: base_dir.to_path_buf(),
            // Files outside the collection this user allowed (BUG-011).
            allowed_outside_files: crate::outside_files::allowed(base_dir),
            trust,
            contract: crate::panels::spec::logic::contract::current(base_dir),
            ..RunOptions::default()
        }
    }
}

/// A folder choice in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderChoice {
    /// The top-level folder (index into the runner's parts); `None`: the whole project.
    pub part: Option<usize>,
    /// Value for `RunOptions::only`; `None` is all of the top-level folder.
    pub path: Option<String>,
    /// Display label (the folder's name).
    pub label: String,
    /// Nesting depth: 0 for the whole collection, 1 for a top-level folder.
    pub depth: usize,
}

/// "Whole project" first, then each top-level folder with every folder inside it
/// depth-first (nested folders after their parent, one level deeper).
pub fn project_choices(parts: &[super::Part]) -> Vec<FolderChoice> {
    fn walk(part: usize, f: &Folder, depth: usize, out: &mut Vec<FolderChoice>) {
        for sub in f.items.iter().filter_map(|i| match i {
            Item::Folder(f) => Some(f),
            Item::Request(_) => None,
        }) {
            out.push(FolderChoice {
                part: Some(part),
                path: Some(sub.path.clone()),
                label: sub.name.clone(),
                depth,
            });
            walk(part, sub, depth + 1, out);
        }
    }
    let mut out = vec![FolderChoice {
        part: None,
        path: None,
        label: "Whole project".to_owned(),
        depth: 0,
    }];
    for (i, p) in parts.iter().enumerate() {
        out.push(FolderChoice {
            part: Some(i),
            path: None,
            label: p.collection.meta.name.clone(),
            depth: 1,
        });
        walk(i, &p.collection.root, 2, &mut out);
    }
    out
}

/// Number of requests a run with `only` executes per iteration.
pub fn planned_requests(collection: &Collection, only: Option<&str>) -> usize {
    collection
        .flatten()
        .into_iter()
        .filter(|(anc, item)| match only {
            None => true,
            Some(sel) => {
                item.path == sel
                    || item.request.name == sel
                    || anc.iter().skip(1).any(|f| f.path == sel || f.name == sel)
            }
        })
        .count()
}

/// Expected number of results: data rows (or iterations) times requests.
pub fn expected_results(per_iteration: usize, iterations: u32, data_rows: usize) -> usize {
    let iters = if data_rows > 0 {
        data_rows
    } else {
        iterations.max(1) as usize
    };
    per_iteration * iters
}

/// Parse a data file by extension: `.json` (array of objects) or CSV.
pub fn parse_data(name: &str, text: &str) -> Result<Vec<VarMap>, String> {
    if name.to_ascii_lowercase().ends_with(".json") {
        let rows: Vec<serde_json::Map<String, serde_json::Value>> =
            serde_json::from_str(text).map_err(|e| format!("Invalid JSON data file: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(k, v)| match v {
                        serde_json::Value::String(s) => (k, s),
                        other => (k, other.to_string()),
                    })
                    .collect()
            })
            .collect())
    } else {
        parse_csv(text)
    }
}

/// Parse CSV (RFC 4180: quoted fields, doubled quotes, embedded newlines).
/// The first record is the header.
pub fn parse_csv(text: &str) -> Result<Vec<VarMap>, String> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut rec: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_q = false;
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
        return Err("Unterminated quote in CSV data file".to_owned());
    }
    if !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        records.push(rec);
    }
    records.retain(|r| !(r.len() == 1 && r[0].is_empty()));
    let mut it = records.into_iter();
    let Some(header) = it.next() else {
        return Ok(Vec::new());
    };
    Ok(it
        .map(|r| header.iter().cloned().zip(r).collect::<VarMap>())
        .collect())
}

/// Where a run is in its life.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RunPhase {
    /// Nothing started yet.
    #[default]
    Idle,
    /// In flight.
    Running,
    /// Completed normally.
    Finished,
    /// Stopped by the user; results so far are kept.
    Cancelled,
    /// Could not run (bad data file, ...).
    Failed(String),
}

/// Aggregated counts shown in the header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Requests finished.
    pub requests: usize,
    /// Requests with an error or a failed test.
    pub failed: usize,
    /// Requests skipped by a script.
    pub skipped: usize,
    /// Tests passed.
    pub tests_passed: usize,
    /// Tests failed.
    pub tests_failed: usize,
}

/// The live state of one run.
#[derive(Debug, Default)]
pub struct RunState {
    /// Lifecycle phase.
    pub phase: RunPhase,
    /// Results streamed so far.
    pub results: Vec<RequestResult>,
    /// Expected total number of results; 0 if unknown.
    pub expected: usize,
    /// Show only failed requests.
    pub only_failed: bool,
    /// Final stats, once finished.
    pub stats: Option<RunStats>,
    /// Total wall time in ms, once finished.
    pub duration_ms: u64,
}

impl RunState {
    /// Begin a run expecting `expected` results; clears old results.
    pub fn start(&mut self, expected: usize) {
        *self = RunState {
            phase: RunPhase::Running,
            expected,
            only_failed: self.only_failed,
            ..RunState::default()
        };
    }

    /// Record one streamed result. Ignored unless running.
    pub fn push(&mut self, r: RequestResult) {
        if self.phase == RunPhase::Running {
            self.results.push(r);
        }
    }

    /// Mark the run complete with the engine's summary.
    pub fn finish(&mut self, summary: &RunSummary) {
        if self.phase == RunPhase::Running {
            self.phase = RunPhase::Finished;
            self.stats = Some(summary.stats.clone());
            self.duration_ms = summary.duration_ms;
        }
    }

    /// The run was stopped by the user.
    pub fn cancel(&mut self) {
        if self.phase == RunPhase::Running {
            self.phase = RunPhase::Cancelled;
        }
    }

    /// The run could not run.
    pub fn fail(&mut self, msg: impl Into<String>) {
        self.phase = RunPhase::Failed(msg.into());
    }

    /// True while a run is active.
    pub fn is_running(&self) -> bool {
        self.phase == RunPhase::Running
    }

    /// Progress as `(done, total)`; total is at least `done`.
    pub fn progress(&self) -> (usize, usize) {
        let done = self.results.len();
        (done, self.expected.max(done))
    }

    /// Progress in `0.0..=1.0`; a finished run is always full.
    pub fn fraction(&self) -> f32 {
        if self.phase == RunPhase::Finished {
            return 1.0;
        }
        match self.progress() {
            (_, 0) => 0.0,
            (d, t) => d as f32 / t as f32,
        }
    }

    /// Results to display, honouring the failed-only filter.
    #[allow(dead_code)] // used by tests
    pub fn visible(&self) -> Vec<&RequestResult> {
        self.results
            .iter()
            .filter(|r| !self.only_failed || r.failed())
            .collect()
    }

    /// Counts over the results so far.
    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for r in &self.results {
            c.requests += 1;
            c.failed += r.failed() as usize;
            c.skipped += r.skipped as usize;
            for t in &r.tests {
                match t.status {
                    TestStatus::Passed => c.tests_passed += 1,
                    TestStatus::Failed => c.tests_failed += 1,
                    TestStatus::Skipped => {}
                }
            }
        }
        c
    }
}

/// Recompute stats from streamed results (used when the run was cancelled).
pub fn stats_of(results: &[RequestResult]) -> RunStats {
    let mut st = RunStats {
        iterations: results.iter().map(|r| r.iteration + 1).max().unwrap_or(0),
        ..RunStats::default()
    };
    for r in results {
        st.requests += 1;
        st.requests_failed += r.failed() as usize;
        st.requests_skipped += r.skipped as usize;
        for t in &r.tests {
            match t.status {
                TestStatus::Passed => st.tests_passed += 1,
                TestStatus::Failed => st.tests_failed += 1,
                TestStatus::Skipped => st.tests_skipped += 1,
            }
        }
    }
    st
}

fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => o.push(c),
        }
    }
    o
}

fn suite_name(r: &RequestResult) -> String {
    let mut crumbs = r.folders.clone();
    crumbs.push(r.name.clone());
    let mut name = crumbs.join(" / ");
    if r.iteration > 0 {
        name.push_str(&format!(" #{}", r.iteration + 1));
    }
    name
}

fn failures(r: &RequestResult) -> usize {
    r.tests
        .iter()
        .filter(|t| t.status == TestStatus::Failed)
        .count()
}

/// JUnit XML: one suite per request execution, one case per test.
pub fn junit_xml(collection: &str, results: &[RequestResult], duration_ms: u64) -> String {
    let tests: usize = results
        .iter()
        .map(|r| r.tests.len() + r.error.is_some() as usize)
        .sum();
    let fails: usize = results.iter().map(failures).sum();
    let errors = results.iter().filter(|r| r.error.is_some()).count();
    let secs = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
    let mut o = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    o.push_str(&format!(
        "<testsuites name=\"{}\" tests=\"{tests}\" failures=\"{fails}\" errors=\"{errors}\" time=\"{}\">\n",
        xml_escape(&format!("rigel: {collection}")),
        secs(duration_ms)
    ));
    for r in results {
        let name = xml_escape(&suite_name(r));
        o.push_str(&format!(
            "  <testsuite name=\"{name}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" time=\"{}\">\n",
            r.tests.len() + r.error.is_some() as usize,
            failures(r),
            r.error.is_some() as usize,
            secs(r.time_ms)
        ));
        if let Some(e) = &r.error {
            o.push_str(&format!(
                "    <testcase name=\"request\" classname=\"{name}\"><error message=\"{}\"/></testcase>\n",
                xml_escape(e)
            ));
        }
        for t in &r.tests {
            o.push_str(&format!(
                "    <testcase name=\"{}\" classname=\"{name}\"",
                xml_escape(&t.name)
            ));
            match t.status {
                TestStatus::Passed => o.push_str("/>\n"),
                TestStatus::Skipped => o.push_str("><skipped/></testcase>\n"),
                TestStatus::Failed => o.push_str(&format!(
                    "><failure message=\"{}\"/></testcase>\n",
                    xml_escape(t.error.as_deref().unwrap_or(""))
                )),
            }
        }
        o.push_str("  </testsuite>\n");
    }
    o.push_str("</testsuites>\n");
    o
}

/// JSON report: collection, stats and every result.
pub fn json_report(
    collection: &str,
    environment: Option<&str>,
    results: &[RequestResult],
    stats: &RunStats,
    duration_ms: u64,
) -> String {
    let v = serde_json::json!({
        "collection": collection,
        "environment": environment,
        "duration_ms": duration_ms,
        "stats": stats,
        "results": results,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_script::TestResult;

    fn res(name: &str, ok: bool) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: name.into(),
            name: name.into(),
            folders: vec!["Auth".into()],
            method: "GET".into(),
            url: "http://x".into(),
            status: Some(200),
            status_text: "OK".into(),
            time_ms: 1500,
            time_us: 0,
            size: 10,
            tests: vec![TestResult {
                name: "a <b>".into(),
                status: if ok {
                    TestStatus::Passed
                } else {
                    TestStatus::Failed
                },
                error: (!ok).then(|| "expected \"1\"".to_owned()),
            }],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    #[test]
    fn state_machine() {
        let mut s = RunState::default();
        s.push(res("x", true));
        assert!(s.results.is_empty(), "ignored while idle");
        s.start(3);
        assert!(s.is_running());
        s.push(res("a", true));
        s.push(res("b", false));
        assert_eq!(s.progress(), (2, 3));
        assert!((s.fraction() - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(s.counts().failed, 1);
        assert_eq!(s.counts().tests_passed, 1);
        s.cancel();
        assert_eq!(s.phase, RunPhase::Cancelled);
        s.push(res("c", true));
        assert_eq!(s.results.len(), 2, "no results after cancel");
        s.start(1);
        assert!(s.results.is_empty());
        s.fail("boom");
        assert_eq!(s.phase, RunPhase::Failed("boom".into()));
    }

    #[test]
    fn progress_total_never_below_done() {
        let mut s = RunState::default();
        s.start(1);
        s.push(res("a", true));
        s.push(res("b", true));
        assert_eq!(s.progress(), (2, 2));
    }

    #[test]
    fn failed_filter_survives_restart() {
        let mut s = RunState::default();
        s.start(2);
        s.only_failed = true;
        s.push(res("a", true));
        s.push(res("b", false));
        assert_eq!(s.visible().len(), 1);
        assert_eq!(s.visible()[0].name, "b");
        s.start(2);
        assert!(s.only_failed);
    }

    #[test]
    fn finish_records_stats() {
        let mut s = RunState::default();
        s.start(1);
        let summary = RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "c".into(),
            environment: None,
            results: vec![],
            stats: RunStats {
                requests: 1,
                ..RunStats::default()
            },
            duration_ms: 42,
            variables: Default::default(),
            seed: 0,
            run_id: String::new(),
            hooks: vec![],
            cancelled: false,
        };
        s.finish(&summary);
        assert_eq!(s.phase, RunPhase::Finished);
        assert_eq!(s.duration_ms, 42);
        assert_eq!(s.fraction(), 1.0);
        s.cancel();
        assert_eq!(
            s.phase,
            RunPhase::Finished,
            "cancel after finish is a no-op"
        );
    }

    #[test]
    fn config_steps_clamp() {
        let mut c = RunConfig::default();
        c.step_iterations(-5);
        assert_eq!(c.iterations, 1);
        c.step_iterations(10);
        assert_eq!(c.iterations, 11);
        c.step_delay(-100);
        assert_eq!(c.delay_ms, 0);
        c.step_delay(250);
        assert_eq!(c.delay_ms, 250);
        assert_eq!(expected_results(3, 2, 0), 6);
        assert_eq!(expected_results(3, 2, 5), 15);
    }

    #[test]
    fn csv_parsing() {
        let rows = parse_csv("name,note\r\nann,\"hi, \"\"there\"\"\"\n\nbob,\"a\nb\"\n").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "ann");
        assert_eq!(rows[0]["note"], "hi, \"there\"");
        assert_eq!(rows[1]["note"], "a\nb");
        assert!(parse_csv("a\n\"x").is_err());
        assert!(parse_csv("").unwrap().is_empty());
        assert_eq!(parse_csv("a,b\n1,2").unwrap()[0]["b"], "2");
    }

    #[test]
    fn json_data() {
        let rows = parse_data("d.json", r#"[{"a":"x","n":3},{"a":"y","n":true}]"#).unwrap();
        assert_eq!(rows[0]["n"], "3");
        assert_eq!(rows[1]["n"], "true");
        assert!(parse_data("d.json", "{").is_err());
        assert_eq!(parse_data("d.csv", "a\n1").unwrap().len(), 1);
    }

    #[test]
    fn junit_output() {
        let mut bad = res("login", false);
        bad.error = Some("timeout & more".into());
        bad.iteration = 1;
        let xml = junit_xml("My <col>", &[res("ok", true), bad], 2345);
        assert!(xml.contains("name=\"rigel: My &lt;col&gt;\""));
        assert!(xml.contains("tests=\"3\" failures=\"1\" errors=\"1\" time=\"2.345\""));
        assert!(xml.contains("testsuite name=\"Auth / login #2\""));
        assert!(xml.contains("<error message=\"timeout &amp; more\"/>"));
        assert!(xml.contains("<failure message=\"expected &quot;1&quot;\"/>"));
        assert!(xml.contains("testcase name=\"a &lt;b&gt;\""));
        assert_eq!(xml.matches("<testsuite ").count(), 2);
        assert_eq!(xml.matches("</testsuite>").count(), 2);
    }

    #[test]
    fn stats_from_results() {
        let mut b = res("b", false);
        b.iteration = 2;
        let st = stats_of(&[res("a", true), b]);
        assert_eq!((st.requests, st.requests_failed, st.iterations), (2, 1, 3));
        assert_eq!((st.tests_passed, st.tests_failed), (1, 1));
    }

    #[test]
    fn json_export_roundtrips() {
        let stats = RunStats::default();
        let s = json_report("c", Some("dev"), &[res("a", true)], &stats, 5);
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["environment"], "dev");
        assert_eq!(v["results"][0]["name"], "a");
        assert_eq!(v["results"][0]["tests"][0]["status"], "passed");
    }
}
