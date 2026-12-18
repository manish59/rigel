//! Runs window view-model: formatting, the result tree, config text forms,
//! sparkline data. Pure logic, no gpui, unit tested.

use std::collections::{BTreeMap, HashSet};

use rigel_engine::run_store::diff::{
    ChangeKind, CrossServiceDiff, FailurePacketContext, Presence, PublishedDiff, RequestDiff,
    RunDiff, StepChangeKind, StepDiff, format_failure_packet,
};
use rigel_engine::run_store::responses::RequestKey;
use rigel_engine::run_store::{self, Comparison, RunMeta, Snapshot};
use rigel_engine::runner::{RequestResult, RunSummary};
use rigel_model::run_config::RunConfig;
use rigel_script::TestStatus;
use rigel_vcs::FieldChange;

/// `rigel run --config runs/x.run.toml`, for the clipboard.
pub fn cli_command(config_rel_path: &str) -> String {
    format!("rigel run --config {config_rel_path}")
}

/// Human duration: `840 ms`, `3.2 s`, `2 m 05 s`.
pub fn fmt_duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms} ms"),
        1000..=59_999 => format!("{:.1} s", ms as f64 / 1000.0),
        _ => format!("{} m {:02} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

/// Signed millisecond delta: `+12 ms`, `-1.2 s`.
pub fn fmt_delta(d: i64) -> String {
    let sign = if d < 0 { "-" } else { "+" };
    let a = d.unsigned_abs();
    if a >= 1000 {
        format!("{sign}{:.1} s", a as f64 / 1000.0)
    } else {
        format!("{sign}{a} ms")
    }
}

/// Signed percentage change: `+150%`, `-20%`, or `from 0 ms` when baseline was 0.
pub fn fmt_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) if p >= 0.0 => format!("+{p:.0}%"),
        Some(p) => format!("{p:.0}%"),
        None => "from 0 ms".to_owned(),
    }
}

/// Short label for a cross-service step difference.
pub fn step_change_label(c: StepChangeKind) -> &'static str {
    match c {
        StepChangeKind::Added => "added",
        StepChangeKind::Removed => "removed",
        StepChangeKind::NewlyFailing => "newly failing",
        StepChangeKind::NewlyPassing => "newly passing",
        StepChangeKind::OutcomeChanged => "outcome changed",
        StepChangeKind::TargetChanged => "target changed",
    }
}

/// Compact summary of what changed on a cross-service step.
pub fn step_diff_detail(s: &StepDiff) -> String {
    match s.change {
        StepChangeKind::TargetChanged => {
            let old = s.old_target.as_deref().unwrap_or("-");
            let new = s.new_target.as_deref().unwrap_or("-");
            format!("{old} -> {new}")
        }
        StepChangeKind::Added => {
            let target = s.new_target.as_deref().unwrap_or("");
            let outcome = s.new_outcome.as_deref().unwrap_or("");
            if outcome.is_empty() {
                target.to_owned()
            } else if target.is_empty() {
                outcome.to_owned()
            } else {
                format!("{target} · {outcome}")
            }
        }
        StepChangeKind::Removed => {
            let target = s.old_target.as_deref().unwrap_or("");
            let outcome = s.old_outcome.as_deref().unwrap_or("");
            if outcome.is_empty() {
                target.to_owned()
            } else if target.is_empty() {
                outcome.to_owned()
            } else {
                format!("{target} · was {outcome}")
            }
        }
        StepChangeKind::NewlyFailing
        | StepChangeKind::NewlyPassing
        | StepChangeKind::OutcomeChanged => {
            let target = s
                .new_target
                .as_deref()
                .or(s.old_target.as_deref())
                .unwrap_or("");
            let old = s.old_outcome.as_deref().unwrap_or("-");
            let new = s.new_outcome.as_deref().unwrap_or("-");
            if target.is_empty() {
                format!("{old} -> {new}")
            } else {
                format!("{target} · {old} -> {new}")
            }
        }
    }
}

/// Compact summary of a published evidence key change.
pub fn published_diff_detail(p: &PublishedDiff) -> String {
    let val = |v: &Option<serde_json::Value>| {
        v.as_ref()
            .map(|x| match x {
                serde_json::Value::String(s) => format!("{s:?}"),
                other => other.to_string(),
            })
            .unwrap_or_else(|| "null".to_owned())
    };
    match p.kind {
        ChangeKind::Added => format!("+ {}", val(&p.new)),
        ChangeKind::Removed => format!("- {}", val(&p.old)),
        ChangeKind::Changed => format!("{} -> {}", val(&p.old), val(&p.new)),
    }
}

/// Whether the run shown in Detail view has any failures (failed requests,
/// failed assertions, failed hooks, or failing cross-service steps).
/// Cancelled runs with zero actual failures return `false`.
pub fn has_detail_failures(meta: &RunMeta, summary: &RunSummary) -> bool {
    let has_hook_failure = summary
        .hooks
        .iter()
        .any(|h| h.error.is_some() || h.tests.iter().any(|t| t.status == TestStatus::Failed));
    let has_req_failure = summary
        .results
        .iter()
        .any(|r| !r.skipped && (r.failed() || r.steps.iter().any(|s| !s.ok)));
    has_req_failure || has_hook_failure || (!meta.success && !meta.cancelled)
}

/// Whether a comparison shows regressions or failures worth copying as a
/// diagnostic packet for an AI coding agent.
pub fn has_compare_regressions(
    cmp: &Comparison,
    cross_service: &CrossServiceDiff,
    b: &RunMeta,
) -> bool {
    !cmp.newly_failing.is_empty() || cross_service.has_regressions() || (!b.success && !b.cancelled)
}

/// Build the secret-masked Markdown failure packet for the Run Detail view.
pub fn detail_failure_packet(
    meta: &RunMeta,
    summary: &RunSummary,
    snapshot: &Snapshot,
    git_ref: Option<&str>,
    secrets: &[String],
) -> String {
    let ctx = FailurePacketContext {
        meta: Some(meta),
        snapshot: Some(snapshot),
        git_ref,
        secrets,
        ..Default::default()
    };
    format_failure_packet(summary, None, None, None, &ctx)
}

/// Build the secret-masked Markdown failure packet for the Run Compare view.
#[allow(clippy::too_many_arguments)]
pub fn compare_failure_packet(
    a: &RunMeta,
    b: &RunMeta,
    summary_b: &RunSummary,
    cmp: &Comparison,
    cross_service: &CrossServiceDiff,
    responses: Option<&RunDiff>,
    against_baseline: bool,
    git_ref: Option<&str>,
    secrets: &[String],
) -> String {
    let ctx = FailurePacketContext {
        meta: Some(b),
        baseline_meta: Some(a),
        against_baseline,
        git_ref,
        secrets,
        ..Default::default()
    };
    format_failure_packet(summary_b, Some(cmp), Some(cross_service), responses, &ctx)
}

/// `Today 14:03`, `Yesterday 09:12` or `2026-11-28 17:45` in local time.
pub fn fmt_when(ms: u64, now_ms: u64, tz_offset_min: i32) -> String {
    let shift = |t: u64| (t as i64 + tz_offset_min as i64 * 60_000).max(0) as u64;
    let day = |t: u64| shift(t) / 86_400_000;
    let (_, _, _, h, mi, _) = run_store::civil(shift(ms));
    let hm = format!("{h:02}:{mi:02}");
    match day(now_ms).saturating_sub(day(ms)) {
        0 => format!("Today {hm}"),
        1 => format!("Yesterday {hm}"),
        _ => {
            let t = run_store::format_time(shift(ms));
            t[..16].to_owned()
        }
    }
}

/// One bar of the history sparkline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    /// Height in `0.15..=1.0` (relative duration).
    pub height: f32,
    /// The run passed.
    pub ok: bool,
    /// Run start, ms since the epoch (for the tooltip).
    pub started_ms: u64,
    /// Run duration in ms (for the tooltip).
    pub duration_ms: u64,
}

/// Tooltip of one sparkline bar: when, how long, and the verdict.
pub fn bar_tip(b: &Bar, now_ms: u64, tz_offset_min: i32) -> String {
    format!(
        "{} · {} · {}",
        fmt_when(b.started_ms, now_ms, tz_offset_min),
        fmt_duration(b.duration_ms),
        if b.ok { "passed" } else { "failed" }
    )
}

/// Sparkline of the newest `n` runs, oldest first. `metas` is newest first.
pub fn sparkline(metas: &[RunMeta], n: usize) -> Vec<Bar> {
    let take: Vec<&RunMeta> = metas.iter().take(n).collect();
    let max = take.iter().map(|m| m.duration_ms).max().unwrap_or(1).max(1) as f32;
    take.iter()
        .rev()
        .map(|m| Bar {
            height: (m.duration_ms as f32 / max).clamp(0.15, 1.0),
            ok: m.success,
            started_ms: m.started_ms,
            duration_ms: m.duration_ms,
        })
        .collect()
}

/// Pass rate over the metas, as a fraction.
pub fn pass_rate(metas: &[RunMeta]) -> Option<f32> {
    (!metas.is_empty())
        .then(|| metas.iter().filter(|m| m.success).count() as f32 / metas.len() as f32)
}

/// Unique request paths of failing requests (for "re-run failed only").
pub fn failed_paths(s: &RunSummary) -> Vec<String> {
    let mut seen = HashSet::new();
    s.results
        .iter()
        .filter(|r| r.failed())
        .filter(|r| seen.insert(r.path.clone()))
        .map(|r| r.path.clone())
        .collect()
}

/// A row of the results tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// An iteration header.
    Iteration {
        /// Zero-based iteration.
        n: u32,
        /// Requests in it.
        requests: usize,
        /// Failing requests.
        failed: usize,
    },
    /// A request; `index` points into `RunSummary::results`.
    Request {
        /// Result index.
        index: usize,
        /// Expanded to show its assertions.
        open: bool,
    },
    /// One assertion of the request at `index`.
    Test {
        /// Result index.
        index: usize,
        /// Assertion index.
        test: usize,
    },
}

/// Key identifying an expandable request row.
pub fn row_key(index: usize) -> usize {
    index
}

/// Flatten results into rows. Iteration headers only appear when there is more
/// than one iteration. Failing requests are expanded by default; `toggled`
/// flips the default for the listed request indexes. `only_failed` hides
/// passing requests.
pub fn rows(s: &RunSummary, toggled: &HashSet<usize>, only_failed: bool) -> Vec<Row> {
    let multi = s.results.iter().any(|r| r.iteration > 0);
    let mut out = Vec::with_capacity(s.results.len() + 8);
    let mut cur: Option<u32> = None;
    for (i, r) in s.results.iter().enumerate() {
        if only_failed && !r.failed() {
            continue;
        }
        if multi && cur != Some(r.iteration) {
            cur = Some(r.iteration);
            let group = s.results.iter().filter(|x| x.iteration == r.iteration);
            out.push(Row::Iteration {
                n: r.iteration,
                requests: group.clone().count(),
                failed: group.filter(|x| x.failed()).count(),
            });
        }
        let open = r.failed() != toggled.contains(&row_key(i));
        out.push(Row::Request { index: i, open });
        if open {
            for t in 0..r.tests.len() {
                out.push(Row::Test { index: i, test: t });
            }
        }
    }
    out
}

/// Failure explanation of a request: the error or the first failing assertion.
pub fn failure_text(r: &RequestResult) -> Option<String> {
    r.error.clone().or_else(|| {
        r.tests
            .iter()
            .find(|t| t.status == TestStatus::Failed)
            .map(|t| match &t.error {
                Some(e) => format!("{}: {e}", t.name),
                None => t.name.clone(),
            })
    })
}

/// `KEY=VALUE` lines to a map (blank lines and `#` comments skipped).
pub fn parse_kv(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Inverse of [`parse_kv`].
pub fn format_kv(m: &BTreeMap<String, String>) -> String {
    m.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `name=a,b,c` lines to a choice-variable matrix.
pub fn parse_matrix(text: &str) -> BTreeMap<String, Vec<String>> {
    parse_kv(text)
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                v.split(',')
                    .map(|x| x.trim().to_owned())
                    .filter(|x| !x.is_empty())
                    .collect(),
            )
        })
        .filter(|(_, v): &(String, Vec<String>)| !v.is_empty())
        .collect()
}

/// Inverse of [`parse_matrix`].
pub fn format_matrix(m: &BTreeMap<String, Vec<String>>) -> String {
    m.iter()
        .map(|(k, v)| format!("{k}={}", v.join(",")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `base`, or `base 2`, `base 3`... so the slug is unused by `existing`.
pub fn unique_name(existing: &[RunConfig], base: &str) -> String {
    let taken = |n: &str| {
        let slug = RunConfig::named(n).slug();
        existing.iter().any(|c| c.slug() == slug)
    };
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_owned())
}

/// "No differences from the baseline" or "n requests differ from the baseline".
pub fn baseline_note(differing: usize) -> String {
    match differing {
        0 => "No differences from the baseline.".to_owned(),
        1 => "1 request differs from the baseline.".to_owned(),
        n => format!("{n} requests differ from the baseline."),
    }
}

/// Key of result `ix` in the stored responses: path, iteration, and how many
/// times the same request already ran in that iteration.
pub fn response_key(s: &RunSummary, ix: usize) -> Option<RequestKey> {
    let r = s.results.get(ix)?;
    let occurrence = s.results[..ix]
        .iter()
        .filter(|o| !o.skipped && o.path == r.path && o.iteration == r.iteration)
        .count() as u32;
    Some(RequestKey {
        path: r.path.clone(),
        iteration: r.iteration,
        occurrence,
    })
}

fn json_text(v: &Option<serde_json::Value>) -> Option<String> {
    v.as_ref().map(|v| match v {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    })
}

/// One request's response differences as field rows for the shared diff widget.
pub fn field_changes(d: &RequestDiff) -> Vec<FieldChange> {
    let mut out = Vec::new();
    match d.presence {
        Presence::Added => out.push(FieldChange {
            group: "request",
            path: "only in the newer run".into(),
            before: None,
            after: Some(d.label.clone()),
        }),
        Presence::Removed => out.push(FieldChange {
            group: "request",
            path: "only in the older run".into(),
            before: Some(d.label.clone()),
            after: None,
        }),
        Presence::Both => {}
    }
    if let Some((a, b)) = d.status {
        let s = |x: Option<u16>| Some(x.map_or("no response".to_owned(), |c| c.to_string()));
        out.push(FieldChange {
            group: "status",
            path: "status".into(),
            before: s(a),
            after: s(b),
        });
    }
    for h in &d.headers {
        out.push(FieldChange {
            group: "header",
            path: h.name.clone(),
            before: h.old.clone(),
            after: h.new.clone(),
        });
    }
    for c in &d.body {
        let (before, after) = match c.kind {
            ChangeKind::Added => (None, json_text(&c.new)),
            ChangeKind::Removed => (json_text(&c.old), None),
            ChangeKind::Changed => (json_text(&c.old), json_text(&c.new)),
        };
        out.push(FieldChange {
            group: "body",
            path: c.path.clone(),
            before,
            after,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result_named(path: &str) -> RequestResult {
        serde_json::from_value(serde_json::json!({
            "iteration": 0, "path": path, "name": path, "method": "GET", "url": "http://x",
            "status": 200, "status_text": "OK", "time_ms": 1, "size": 0
        }))
        .unwrap()
    }

    #[test]
    fn baseline_text_and_response_keys() {
        assert_eq!(baseline_note(0), "No differences from the baseline.");
        assert_eq!(baseline_note(3), "3 requests differ from the baseline.");
        let mut a = result_named("a");
        let b = result_named("b");
        a.iteration = 0;
        let s = RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "c".into(),
            environment: None,
            results: vec![a.clone(), b, a],
            stats: Default::default(),
            duration_ms: 0,
            seed: 0,
            run_id: String::new(),
            hooks: vec![],
            cancelled: false,
            variables: Default::default(),
        };
        let k = response_key(&s, 2).unwrap();
        assert_eq!((k.path.as_str(), k.occurrence), ("a", 1));
        assert_eq!(response_key(&s, 1).unwrap().occurrence, 0);
        assert!(response_key(&s, 9).is_none());
    }

    #[test]
    fn diff_to_field_rows() {
        use rigel_engine::run_store::diff::{FieldChange as BodyChange, HeaderChange};
        let d = RequestDiff {
            key: RequestKey {
                path: "a".into(),
                iteration: 0,
                occurrence: 0,
            },
            label: "a".into(),
            method: "GET".into(),
            presence: Presence::Both,
            status: Some((Some(200), Some(500))),
            headers: vec![HeaderChange {
                name: "x-a".into(),
                old: Some("1".into()),
                new: None,
            }],
            body: vec![BodyChange {
                path: "$.n".into(),
                kind: ChangeKind::Changed,
                old: Some(serde_json::json!("x")),
                new: Some(serde_json::json!({"k": 1})),
            }],
            more: false,
            notes: vec![],
            time_ms: (1, 2),
        };
        let f = field_changes(&d);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].after.as_deref(), Some("500"));
        assert_eq!(f[1].after, None);
        assert_eq!(f[2].before.as_deref(), Some("x"));
        assert!(f[2].after.as_deref().unwrap().contains("\"k\": 1"));
    }

    fn meta(id: &str, ok: bool, ms: u64) -> RunMeta {
        RunMeta {
            id: id.into(),
            config: Some("c".into()),
            collection: "x".into(),
            environment: None,
            started_ms: 0,
            duration_ms: ms,
            success: ok,
            source: "cli".into(),
            requests: 1,
            requests_failed: 0,
            tests_passed: 1,
            tests_failed: 0,
            flaky: 0,
            iterations: 1,
            seed: 0,
            cancelled: false,
            rerun_of: None,
        }
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(840), "840 ms");
        assert_eq!(fmt_duration(3200), "3.2 s");
        assert_eq!(fmt_duration(125_000), "2 m 05 s");
        assert_eq!(fmt_delta(-1200), "-1.2 s");
        assert_eq!(fmt_delta(12), "+12 ms");
    }

    #[test]
    fn when_is_relative() {
        let day = 86_400_000u64;
        let now = 100 * day + 14 * 3_600_000;
        assert_eq!(fmt_when(now - 3_600_000, now, 0), "Today 13:00");
        assert_eq!(fmt_when(now - day, now, 0), "Yesterday 14:00");
        assert!(fmt_when(now - 5 * day, now, 0).starts_with("1970-"));
        // 14:00 UTC is 19:30 at +05:30.
        assert_eq!(fmt_when(now, now, 330), "Today 19:30");
    }

    #[test]
    fn sparkline_is_oldest_first_and_scaled() {
        let metas = vec![
            meta("c", true, 100),
            meta("b", false, 400),
            meta("a", true, 200),
        ];
        let bars = sparkline(&metas, 10);
        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].height, 0.5);
        assert!(!bars[1].ok);
        assert_eq!(bars[1].height, 1.0);
        assert_eq!(bars[1].duration_ms, 400);
        let tip = bar_tip(&bars[1], bars[1].started_ms, 0);
        assert!(tip.ends_with("400 ms · failed"), "{tip}");
        assert!(tip.starts_with("Today "), "{tip}");
        assert_eq!(pass_rate(&metas), Some(2.0 / 3.0));
        assert_eq!(pass_rate(&[]), None);
    }

    #[test]
    fn kv_and_matrix_forms_round_trip() {
        let m = parse_kv("# c\na = 1\n\nb=x=y\nbad\n=zz");
        assert_eq!(m.len(), 2);
        assert_eq!(m["b"], "x=y");
        assert_eq!(parse_kv(&format_kv(&m)), m);
        let x = parse_matrix("region=eu, us\nempty=\n");
        assert_eq!(x["region"], vec!["eu", "us"]);
        assert_eq!(x.len(), 1);
        assert_eq!(parse_matrix(&format_matrix(&x)), x);
    }

    #[test]
    fn names_are_unique_by_slug() {
        let ex = vec![RunConfig::named("Smoke"), RunConfig::named("Smoke 2")];
        assert_eq!(unique_name(&ex, "Nightly"), "Nightly");
        assert_eq!(unique_name(&ex, "smoke"), "smoke 3");
    }

    #[test]
    fn cli_command_text() {
        assert_eq!(
            cli_command("runs/smoke.run.toml"),
            "rigel run --config runs/smoke.run.toml"
        );
    }

    #[test]
    fn pct_and_step_diff_formatting() {
        assert_eq!(fmt_pct(Some(150.4)), "+150%");
        assert_eq!(fmt_pct(Some(-25.0)), "-25%");
        assert_eq!(fmt_pct(None), "from 0 ms");
        assert_eq!(
            step_change_label(StepChangeKind::NewlyFailing),
            "newly failing"
        );
        let sd = StepDiff {
            request: "orders/create.req.toml".into(),
            key: RequestKey {
                path: "orders/create.req.toml".into(),
                iteration: 0,
                occurrence: 0,
            },
            step_kind: "messages".into(),
            service: "kafka".into(),
            name: "wait".into(),
            change: StepChangeKind::NewlyFailing,
            old_target: Some("kafka:orders".into()),
            new_target: Some("kafka:orders".into()),
            old_outcome: Some("matched".into()),
            new_outcome: Some("timed out".into()),
            ok: (Some(true), Some(false)),
            duration_ms: (Some(12), Some(500)),
        };
        assert_eq!(step_diff_detail(&sd), "kafka:orders · matched -> timed out");
        let pd = PublishedDiff {
            request: "orders/create.req.toml".into(),
            key: sd.key.clone(),
            evidence_key: "order_id".into(),
            kind: ChangeKind::Changed,
            old: Some(serde_json::json!("1")),
            new: Some(serde_json::json!("2")),
        };
        assert_eq!(published_diff_detail(&pd), "\"1\" -> \"2\"");
    }

    #[test]
    fn cancelled_run_without_failures_is_excluded_from_detail_failures() {
        let mut cancelled_clean = meta("c1", false, 50);
        cancelled_clean.cancelled = true;
        let ok_summary = RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "c".into(),
            environment: None,
            results: vec![result_named("a")],
            stats: Default::default(),
            duration_ms: 50,
            seed: 0,
            run_id: String::new(),
            hooks: vec![],
            cancelled: true,
            variables: Default::default(),
        };
        assert!(!has_detail_failures(&cancelled_clean, &ok_summary));

        // A cancelled run that actually recorded a failing request still qualifies.
        let mut failing_req = result_named("b");
        failing_req.error = Some("connection reset".into());
        let mut failed_summary = ok_summary.clone();
        failed_summary.results.push(failing_req);
        assert!(has_detail_failures(&cancelled_clean, &failed_summary));
    }
}
