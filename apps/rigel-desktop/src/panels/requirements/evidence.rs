//! The data behind protocol runs on the Requirements screen: the verdict of an evidence
//! record, result chips, step groups, the list of past runs and the latest results for
//! traceability. Pure functions and plain file reads; callers run the reads off the UI thread.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rigel_assure::protocol::{EVIDENCE_FILE, Evidence, StepResult, fingerprint};
use rigel_assure::trace::TestResult;

/// How many past runs the screen reads.
const MAX_RUNS: usize = 30;

/// A colour role, resolved against the palette by the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Passed.
    Ok,
    /// Failed.
    Err,
    /// Needs attention (incomplete, dry run).
    Warn,
    /// Neutral.
    Muted,
}

/// The one-line verdict of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictVm {
    /// `PASS`, `FAIL`, `INCOMPLETE: N manual pending` or `DRY RUN: NOT EVIDENCE`.
    pub label: String,
    /// Why, for a dry run.
    pub detail: Option<String>,
    /// Colour role.
    pub tone: Tone,
}

/// The verdict of `ev`. A dry run is never evidence, whatever it says; then a deviation
/// is a failure; then pending manual steps leave the run incomplete.
pub fn verdict(ev: &Evidence) -> VerdictVm {
    if ev.dry_run {
        return VerdictVm {
            label: "DRY RUN: NOT EVIDENCE".into(),
            detail: Some(
                ev.dry_run_reason
                    .clone()
                    .unwrap_or_else(|| "uncommitted changes".into()),
            ),
            tone: Tone::Warn,
        };
    }
    let (label, tone) = if !ev.ok() {
        ("FAIL".to_owned(), Tone::Err)
    } else if ev.pending() > 0 {
        (
            format!("INCOMPLETE: {} manual pending", ev.pending()),
            Tone::Warn,
        )
    } else if ev.verdict() != "pass" {
        // Untested requirements or a `--folder` run (RIGEL-AUDIT-026).
        let n = ev.untested().len();
        let label = if n > 0 {
            format!("INCOMPLETE: {n} requirement(s) untested")
        } else {
            "INCOMPLETE: partial run".to_owned()
        };
        (label, Tone::Warn)
    } else {
        ("PASS".to_owned(), Tone::Ok)
    };
    VerdictVm {
        label,
        detail: None,
        tone,
    }
}

/// Plain label and colour of a step result.
pub fn chip(r: StepResult) -> (&'static str, Tone) {
    match r {
        StepResult::Pass => ("Pass", Tone::Ok),
        StepResult::Fail => ("Fail", Tone::Err),
        StepResult::Skipped => ("Not run", Tone::Muted),
        StepResult::Pending => ("Pending", Tone::Warn),
    }
}

/// A titled run of steps (indexes into `Evidence::steps`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// `Automated` or `Manual`.
    pub title: &'static str,
    /// Step indexes, in run order.
    pub steps: Vec<usize>,
}

/// The steps split into automated and manual ones (empty groups are left out; manual ones
/// first while any is pending).
pub fn groups(ev: &Evidence) -> Vec<Group> {
    let (manual, auto): (Vec<usize>, Vec<usize>) =
        (0..ev.steps.len()).partition(|&i| ev.steps[i].is_manual());
    // Steps waiting for a person come first: they are what the reader has to do.
    let mut both = [("Automated", auto), ("Manual", manual)];
    if ev.pending() > 0 {
        both.reverse();
    }
    both.into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(title, steps)| Group { title, steps })
        .collect()
}

/// One earlier run in `<project>/.rigel/evidence/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastRun {
    /// The evidence folder.
    pub dir: PathBuf,
    /// Its name (UTC time, commit).
    pub name: String,
    /// Verdict label.
    pub verdict: String,
    /// Verdict colour.
    pub tone: Tone,
    /// Who ran it.
    pub tester: String,
    /// Environment.
    pub environment: String,
    /// Start time as written in the record.
    pub started: String,
}

/// Parse the text of an `evidence.json` found in `dir`.
pub fn parse_run(dir: &Path, json: &str) -> Option<(PastRun, Evidence)> {
    let ev: Evidence = serde_json::from_str(json).ok()?;
    let v = verdict(&ev);
    let run = PastRun {
        dir: dir.to_owned(),
        name: dir.file_name()?.to_string_lossy().into_owned(),
        verdict: v.label,
        tone: v.tone,
        tester: ev.tester.clone(),
        environment: ev.environment.clone().unwrap_or_default(),
        started: ev.started.clone(),
    };
    Some((run, ev))
}

/// The folder where protocol runs are kept.
pub fn evidence_root(project: &Path) -> PathBuf {
    project.join(".rigel").join("evidence")
}

/// The results of the newest run, for traceability.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Latest {
    /// Text for the screen: which run the results come from.
    pub label: String,
    /// Result of each step by its project-relative path.
    pub results: BTreeMap<String, TestResult>,
}

/// Past runs (newest first) and the results of the newest. Blocking.
pub fn scan(project: &Path) -> (Vec<PastRun>, Option<Latest>) {
    let Ok(rd) = std::fs::read_dir(evidence_root(project)) else {
        return (Vec::new(), None);
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join(EVIDENCE_FILE).is_file())
        .collect();
    dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    let mut runs = Vec::new();
    let mut latest = None;
    for d in dirs.into_iter().take(MAX_RUNS) {
        let Some((run, ev)) = std::fs::read_to_string(d.join(EVIDENCE_FILE))
            .ok()
            .and_then(|t| parse_run(&d, &t))
        else {
            continue;
        };
        if latest.is_none() {
            latest = Some(Latest {
                label: format!(
                    "Results from the run of {}{}",
                    run.started,
                    if ev.dry_run { " (dry run)" } else { "" }
                ),
                results: ev
                    .steps
                    .iter()
                    .map(|s| {
                        let r = match s.result {
                            StepResult::Pass => TestResult::Pass,
                            StepResult::Fail => TestResult::Fail,
                            StepResult::Skipped | StepResult::Pending => TestResult::Skipped,
                        };
                        (s.path.clone(), r)
                    })
                    .collect(),
            });
        }
        runs.push(run);
    }
    (runs, latest)
}

/// Read the record and the fingerprint of the evidence folder `dir`. Blocking.
pub fn read_evidence(dir: &Path) -> Result<(Evidence, String), String> {
    let p = dir.join(EVIDENCE_FILE);
    let text =
        std::fs::read_to_string(&p).map_err(|e| format!("Cannot read {}: {e}", p.display()))?;
    let ev: Evidence = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a valid evidence record: {e}", p.display()))?;
    Ok((ev, fingerprint(dir)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_assure::protocol::Step;

    fn step(path: &str, kind: &str, result: StepResult) -> Step {
        Step {
            path: path.into(),
            name: path.into(),
            kind: kind.into(),
            verifies: vec![],
            risk: None,
            phase: None,
            expected: None,
            instructions: None,
            result,
            errored: false,
            no_check: false,
            actual: String::new(),
            captures: vec![],
            manual: None,
            published: Default::default(),
        }
    }

    fn evidence(steps: Vec<Step>) -> Evidence {
        let mut ev: Evidence = serde_json::from_value(serde_json::json!({
            "schema": 1, "protocol": "p", "clean_tree": true, "dry_run": false,
            "tester": "Ada", "started": "2026-12-10T10:00:00Z", "ended": "2026-12-10T10:01:00Z",
            "tool_version": "0", "requirements": [], "steps": [], "setup": [],
            "deviations": [], "traceability": []
        }))
        .unwrap();
        ev.steps = steps;
        ev.refresh();
        ev
    }

    #[test]
    fn verdict_orders_dry_run_then_fail_then_incomplete() {
        let pass = step("a.req.toml", "http", StepResult::Pass);
        let fail = step("b.req.toml", "http", StepResult::Fail);
        let pending = step("c.manual.toml", "manual", StepResult::Pending);
        let mut ev = evidence(vec![pass.clone()]);
        assert_eq!(verdict(&ev).label, "PASS");
        assert_eq!(verdict(&ev).tone, Tone::Ok);

        ev = evidence(vec![pass.clone(), pending.clone(), pending.clone()]);
        assert_eq!(verdict(&ev).label, "INCOMPLETE: 2 manual pending");

        ev = evidence(vec![pass, fail, pending]);
        assert_eq!(verdict(&ev).label, "FAIL");

        ev.dry_run = true;
        ev.dry_run_reason = Some("uncommitted changes".into());
        let v = verdict(&ev);
        assert_eq!(v.label, "DRY RUN: NOT EVIDENCE");
        assert_eq!(v.detail.as_deref(), Some("uncommitted changes"));
        assert_eq!(v.tone, Tone::Warn);
    }

    #[test]
    fn chips_use_plain_words() {
        assert_eq!(chip(StepResult::Skipped).0, "Not run");
        assert_eq!(chip(StepResult::Pending), ("Pending", Tone::Warn));
        assert_eq!(chip(StepResult::Fail).1, Tone::Err);
    }

    #[test]
    fn steps_group_into_automated_and_manual() {
        let ev = evidence(vec![
            step("a.req.toml", "http", StepResult::Pass),
            step("b.manual.toml", "manual", StepResult::Pass),
            step("c.req.toml", "http", StepResult::Pass),
        ]);
        let g = groups(&ev);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].title, g[0].steps.clone()), ("Automated", vec![0, 2]));
        assert_eq!((g[1].title, g[1].steps.clone()), ("Manual", vec![1]));
        assert!(groups(&evidence(vec![])).is_empty());
        // A pending manual step moves its group to the top.
        let mut pending = ev.clone();
        pending.steps[1].result = StepResult::Pending;
        let g = groups(&pending);
        assert_eq!(g[0].title, "Manual");
    }

    #[test]
    fn parse_run_reads_the_verdict_and_ignores_garbage() {
        let ev = evidence(vec![step("a.req.toml", "http", StepResult::Pass)]);
        let json = serde_json::to_string(&ev).unwrap();
        let (run, _) = parse_run(Path::new("/x/2026-12-10T10-00-00Z-abc"), &json).unwrap();
        assert_eq!(run.verdict, "PASS");
        assert_eq!(run.name, "2026-12-10T10-00-00Z-abc");
        assert_eq!(run.tester, "Ada");
        assert!(parse_run(Path::new("/x/y"), "{not json").is_none());
    }

    #[test]
    fn scan_lists_newest_first_and_skips_broken_folders() {
        let root = tempfile::tempdir().unwrap();
        let base = evidence_root(root.path());
        let json = serde_json::to_string(&evidence(vec![step(
            "a.req.toml",
            "http",
            StepResult::Fail,
        )]))
        .unwrap();
        for (name, text) in [
            ("2026-12-01T00-00-00Z-aaa", json.as_str()),
            ("2026-12-09T00-00-00Z-bbb", json.as_str()),
            ("2026-12-10T00-00-00Z-ccc", "{broken"),
        ] {
            std::fs::create_dir_all(base.join(name)).unwrap();
            std::fs::write(base.join(name).join(EVIDENCE_FILE), text).unwrap();
        }
        std::fs::create_dir_all(base.join("no-record")).unwrap();
        let (runs, latest) = scan(root.path());
        let names: Vec<_> = runs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["2026-12-09T00-00-00Z-bbb", "2026-12-01T00-00-00Z-aaa"]
        );
        assert_eq!(runs[0].verdict, "FAIL");
        let latest = latest.unwrap();
        assert_eq!(latest.results["a.req.toml"], TestResult::Fail);
        assert!(latest.label.contains("2026-12-10T10:00:00Z"));
        assert!(scan(&root.path().join("none")).0.is_empty());
    }
}
