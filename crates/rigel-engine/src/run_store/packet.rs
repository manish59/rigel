//! Compact, secret-masked Markdown failure packets for AI coding agents.
//!
//! [`format_failure_packet`] turns a failing [`RunSummary`] (and optional
//! comparison / [`CrossServiceDiff`] / [`RunDiff`]) into a bounded diagnostic
//! summary safe to paste directly into Claude Code, Cursor, or Antigravity.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use rigel_script::TestStatus;
use serde_json::Value;

use crate::netlog::mask::{Masker, STARS};
use crate::runner::{RequestResult, RunSummary};

use super::diff::{
    AssertionFlipKind, ChangeKind, CrossServiceDiff, LATENCY_REGRESSION_MS, LATENCY_REGRESSION_PCT,
    RequestDiff, RunDiff, StepChangeKind, keyed_results, step_service,
};
use super::responses::RequestKey;
use super::{Comparison, RunMeta, Snapshot};

/// Default character budget for a formatted failure packet so it never blows up
/// an AI coding agent's context window.
pub const DEFAULT_PACKET_CAP: usize = 12_000;

const MAX_FAILED_REQUESTS: usize = 15;
const MAX_ASSERTIONS_PER_REQ: usize = 10;
const MAX_STEPS_PER_REQ: usize = 12;
const MAX_DIFF_HEADERS_PER_REQ: usize = 8;
const MAX_DIFF_BODY_PER_REQ: usize = 12;
const MAX_PUBLISHED_PER_REQ: usize = 8;
const MAX_LATENCY_REGRESSIONS: usize = 10;
const MAX_OTHER_CHANGES: usize = 10;
const MAX_ERROR_PREVIEW: usize = 280;
const MAX_VALUE_PREVIEW: usize = 140;

/// Query parameter names whose values are always masked in redacted URLs.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "auth",
    "authorization",
    "sig",
    "signature",
    "session",
    "session_id",
    "jwt",
    "bearer",
    "credential",
    "credentials",
    "private_key",
    "x-amz-signature",
    "x-amz-security-token",
    "x-amz-credential",
];

/// Optional metadata and comparison context for [`format_failure_packet`].
#[derive(Debug, Clone, Default)]
pub struct FailurePacketContext<'a> {
    /// Index metadata of the failing/newer run.
    pub meta: Option<&'a RunMeta>,
    /// Index metadata of the older/baseline run being compared against.
    pub baseline_meta: Option<&'a RunMeta>,
    /// Snapshot of the failing/newer run (config file, masked overrides).
    pub snapshot: Option<&'a Snapshot>,
    /// Whether the older run is the pinned baseline.
    pub against_baseline: bool,
    /// Optional git branch/commit label (e.g. `main` or `main@a1b2c3d`).
    pub git_ref: Option<&'a str>,
    /// Extra known secret values to mask in addition to automatic redaction.
    pub secrets: &'a [String],
    /// Maximum output size in characters before cleanly truncating
    /// (defaults to [`DEFAULT_PACKET_CAP`]).
    pub max_chars: Option<usize>,
}

fn redact_text(text: &str, masker: &Masker) -> String {
    let first = masker.text(text);
    rigel_secretscan::mask_credentials(&first, STARS)
}

fn is_sensitive_query_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if SENSITIVE_QUERY_KEYS.contains(&lower.as_str()) {
        return true;
    }
    lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || (lower.contains("token") && !rigel_secretscan::is_paging_name(&lower))
}

/// Redact userinfo, sensitive query parameters, known secrets and detected
/// credentials from a URL.
pub(crate) fn redact_url(raw: &str, masker: &Masker) -> String {
    let mut s = masker.url(raw);
    if let Ok(mut parsed) = url::Url::parse(&s)
        && parsed.query().is_some()
    {
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| {
                let k_str = k.into_owned();
                let v_str = if is_sensitive_query_key(&k_str) {
                    STARS.to_owned()
                } else {
                    redact_text(&v, masker)
                };
                (k_str, v_str)
            })
            .collect();
        {
            let mut ser = parsed.query_pairs_mut();
            ser.clear();
            for (k, v) in &pairs {
                ser.append_pair(k, v);
            }
        }
        s = parsed.to_string();
    }
    redact_text(&s, masker)
}

fn redact_header_value(name: &str, value: &str, masker: &Masker) -> String {
    let first = masker.header(name, value);
    rigel_secretscan::mask_credentials(&first, STARS)
}

fn clip_inline(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = one.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

fn format_json_preview(v: &Value, masker: &Masker) -> String {
    let raw = match v {
        Value::String(s) => format!("{:?}", redact_text(s, masker)),
        other => redact_text(&other.to_string(), masker),
    };
    clip_inline(&raw, MAX_VALUE_PREVIEW)
}

fn fmt_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) if p >= 0.0 => format!("+{p:.0}%"),
        Some(p) => format!("{p:.0}%"),
        None => "from 0 ms".to_owned(),
    }
}

fn step_change_tag(c: StepChangeKind) -> &'static str {
    match c {
        StepChangeKind::Added => "added",
        StepChangeKind::Removed => "removed",
        StepChangeKind::NewlyFailing => "newly failing",
        StepChangeKind::NewlyPassing => "newly passing",
        StepChangeKind::OutcomeChanged => "outcome changed",
        StepChangeKind::TargetChanged => "target changed",
    }
}

fn cap_packet(mut out: String, max_chars: usize) -> String {
    let cap = max_chars.max(256);
    if out.chars().count() <= cap {
        return out;
    }
    let footer = format!("\n\n> _Truncated at {cap} chars to fit agent context window._\n");
    let budget = cap.saturating_sub(footer.chars().count());
    let byte_end = out
        .char_indices()
        .nth(budget)
        .map(|(i, _)| i)
        .unwrap_or(out.len());
    // Prefer cutting on a line boundary so Markdown stays valid.
    let cut = out[..byte_end].rfind('\n').unwrap_or(byte_end);
    out.truncate(cut);
    out.push_str(&footer);
    out
}

/// Format a compact, secret-masked Markdown diagnostic packet for pasting into
/// an AI coding agent (Claude Code, Cursor, Antigravity).
///
/// Works for both a standalone failing run (`comparison`/`cross_service`/`response_diff`
/// all `None`) and a run comparison against a previous run or pinned baseline.
pub fn format_failure_packet(
    summary: &RunSummary,
    comparison: Option<&Comparison>,
    cross_service: Option<&CrossServiceDiff>,
    response_diff: Option<&RunDiff>,
    ctx: &FailurePacketContext<'_>,
) -> String {
    let masker = Masker::new(ctx.secrets, STARS);
    let max_chars = ctx.max_chars.unwrap_or(DEFAULT_PACKET_CAP);
    let mut out = String::with_capacity(2048);

    // ---- Header ------------------------------------------------------------
    let _ = writeln!(out, "# Rigel Failure Packet\n");
    let _ = writeln!(
        out,
        "- **Collection:** `{}`",
        redact_text(&summary.collection, &masker)
    );
    let env_label = summary
        .environment
        .as_deref()
        .or_else(|| ctx.snapshot.and_then(|s| s.environment.as_deref()))
        .unwrap_or("(none)");
    let _ = writeln!(
        out,
        "- **Environment:** `{}`",
        redact_text(env_label, &masker)
    );

    let failed_reqs = summary
        .results
        .iter()
        .filter(|r| !r.skipped && (r.failed() || r.steps.iter().any(|s| !s.ok)))
        .count();
    let total_reqs = summary.results.iter().filter(|r| !r.skipped).count();
    let _ = writeln!(
        out,
        "- **Summary:** {failed_reqs}/{total_reqs} requests failing · {} assertions failed ({} passed) · {} ms",
        summary.stats.tests_failed, summary.stats.tests_passed, summary.duration_ms
    );

    let mut run_bits = Vec::new();
    if let Some(m) = ctx.meta {
        run_bits.push(format!("id `{}`", m.id));
        if let Some(cfg) = &m.config {
            run_bits.push(format!("config `{}`", redact_text(cfg, &masker)));
        }
        if !m.source.is_empty() {
            run_bits.push(format!("source `{}`", m.source));
        }
    } else if !summary.run_id.is_empty() {
        run_bits.push(format!("run_id `{}`", summary.run_id));
    }
    if let Some(file) = ctx.snapshot.and_then(|s| s.config_file.as_deref()) {
        run_bits.push(format!("file `{}`", redact_text(file, &masker)));
    }
    if summary.seed > 0 {
        run_bits.push(format!("seed `{}`", summary.seed));
    }
    if !run_bits.is_empty() {
        let _ = writeln!(out, "- **Run:** {}", run_bits.join(" · "));
    }
    if let Some(git) = ctx.git_ref.filter(|g| !g.trim().is_empty()) {
        let _ = writeln!(out, "- **Git:** `{}`", redact_text(git.trim(), &masker));
    }
    if let Some(base) = ctx.baseline_meta {
        let kind = if ctx.against_baseline {
            "pinned baseline"
        } else {
            "previous run"
        };
        let _ = writeln!(out, "- **Compared against:** `{}` ({kind})", base.id);
    }
    if let Some(snap) = ctx.snapshot
        && !snap.overrides.is_empty()
    {
        let ov: Vec<String> = snap
            .overrides
            .iter()
            .take(8)
            .map(|(k, v)| {
                let val = if is_sensitive_query_key(k) {
                    STARS.to_owned()
                } else {
                    redact_text(v, &masker)
                };
                format!("`{}={}`", redact_text(k, &masker), clip_inline(&val, 40))
            })
            .collect();
        let _ = writeln!(out, "- **Overrides:** {}", ov.join(", "));
    }

    // Regression summary line when comparing.
    if comparison.is_some() || cross_service.is_some() {
        let mut reg_bits = Vec::new();
        let newly_failing = comparison.map_or_else(
            || {
                cross_service
                    .map(|c| c.newly_failing_assertions().count())
                    .unwrap_or(0)
            },
            |c| c.newly_failing.len(),
        );
        if newly_failing > 0 {
            reg_bits.push(format!("{newly_failing} newly failing assertions"));
        }
        if let Some(cs) = cross_service {
            let step_regs = cs.step_regressions().count();
            if step_regs > 0 {
                reg_bits.push(format!("{step_regs} cross-service step regressions"));
            }
            let lat_regs = cs.latency_regressions().count();
            if lat_regs > 0 {
                reg_bits.push(format!("{lat_regs} latency regressions"));
            }
        }
        if let Some(rd) = response_diff
            && rd.differing() > 0
        {
            reg_bits.push(format!("{} response diffs", rd.differing()));
        }
        if !reg_bits.is_empty() {
            let _ = writeln!(out, "- **Regressions:** {}", reg_bits.join(" · "));
        }
    }

    // ---- Index comparison structures by RequestKey -------------------------
    let resp_by_key: HashMap<&RequestKey, &RequestDiff> = response_diff
        .map(|d| d.requests.iter().map(|r| (&r.key, r)).collect())
        .unwrap_or_default();

    let keyed = keyed_results(&summary.results);
    let mut interesting_keys: HashSet<RequestKey> = HashSet::new();
    for (key, r) in &keyed {
        if r.failed() || r.steps.iter().any(|s| !s.ok) {
            interesting_keys.insert(key.clone());
        }
    }
    if let Some(cs) = cross_service {
        for o in &cs.outcomes {
            if o.is_regression() {
                interesting_keys.insert(o.key.clone());
            }
        }
        for a in &cs.assertions {
            if a.is_regression() {
                interesting_keys.insert(a.key.clone());
            }
        }
        for s in &cs.steps {
            if s.is_regression() {
                interesting_keys.insert(s.key.clone());
            }
        }
    }

    let failing_items: Vec<&(RequestKey, &RequestResult)> = keyed
        .iter()
        .filter(|(k, _)| interesting_keys.contains(k))
        .collect();

    // ---- Failing Requests & Regressions ------------------------------------
    if !failing_items.is_empty() {
        let _ = writeln!(out, "\n## Failing Requests\n");
        for (idx, (key, r)) in failing_items.iter().take(MAX_FAILED_REQUESTS).enumerate() {
            let url = redact_url(&r.url, &masker);
            let _ = writeln!(
                out,
                "### {}. `{}` — `{} {}`",
                idx + 1,
                key.label(),
                r.method,
                clip_inline(&url, 180)
            );

            // Status + timing + optional flip/regression notes.
            let status_text = match r.status {
                Some(code) if !r.status_text.is_empty() => {
                    format!("{code} {}", redact_text(&r.status_text, &masker))
                }
                Some(code) => code.to_string(),
                None => "no response".to_owned(),
            };
            let mut status_notes = Vec::new();
            if let Some(cs) = cross_service {
                if let Some(o) = cs.outcomes.iter().find(|o| o.key == *key)
                    && let Some((old_st, _)) = o.status_flip
                {
                    status_notes.push(format!(
                        "was {}",
                        old_st.map_or_else(|| "no response".to_owned(), |c| c.to_string())
                    ));
                }
                if let Some(lat) = cs.latencies.iter().find(|l| l.key == *key && l.regression) {
                    status_notes.push(format!(
                        "latency regression: {} ms -> {} ms ({:+} ms, {})",
                        lat.a_ms,
                        lat.b_ms,
                        lat.delta_ms,
                        fmt_pct(lat.percent_change)
                    ));
                }
            }
            if status_notes.is_empty() {
                let _ = writeln!(out, "- **Status:** `{status_text}` · `{} ms`", r.time_ms);
            } else {
                let _ = writeln!(
                    out,
                    "- **Status:** `{status_text}` · `{} ms` ({})",
                    r.time_ms,
                    status_notes.join("; ")
                );
            }

            if let Some(err) = &r.error {
                let _ = writeln!(
                    out,
                    "- **Error:** {}",
                    clip_inline(&redact_text(err, &masker), MAX_ERROR_PREVIEW)
                );
            }

            // Failed assertions.
            let failed_tests: Vec<_> = r
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Failed)
                .collect();
            if !failed_tests.is_empty() {
                let _ = writeln!(out, "- **Failed assertions ({}):**", failed_tests.len());
                for t in failed_tests.iter().take(MAX_ASSERTIONS_PER_REQ) {
                    let badge = cross_service
                        .and_then(|cs| {
                            cs.assertions
                                .iter()
                                .find(|f| f.key == *key && f.name == t.name)
                        })
                        .map(|f| match f.kind {
                            AssertionFlipKind::NewlyFailing => " `[NEWLY FAILING]`",
                            AssertionFlipKind::ErrorChanged => " `[ERROR CHANGED]`",
                            AssertionFlipKind::Added => " `[NEW]`",
                            _ => "",
                        })
                        .unwrap_or("");
                    let name = clip_inline(&redact_text(&t.name, &masker), 120);
                    match &t.error {
                        Some(e) if !e.is_empty() => {
                            let msg = clip_inline(&redact_text(e, &masker), MAX_ERROR_PREVIEW);
                            let _ = writeln!(out, "  - `{name}`{badge}: {msg}");
                        }
                        _ => {
                            let _ = writeln!(out, "  - `{name}`{badge}");
                        }
                    }
                }
                if failed_tests.len() > MAX_ASSERTIONS_PER_REQ {
                    let _ = writeln!(
                        out,
                        "  - _(+{} more failed assertions)_",
                        failed_tests.len() - MAX_ASSERTIONS_PER_REQ
                    );
                }
            }

            // Cross-service steps.
            if !r.steps.is_empty() {
                let _ = writeln!(out, "- **Cross-service steps ({}):**", r.steps.len());
                for st in r.steps.iter().take(MAX_STEPS_PER_REQ) {
                    let tag = if st.ok { "PASS" } else { "FAIL" };
                    let svc = step_service(st);
                    let target = clip_inline(&redact_text(&st.target, &masker), 140);
                    let outcome = clip_inline(&redact_text(&st.outcome, &masker), 160);
                    let _ = writeln!(
                        out,
                        "  - `[{tag}] {svc} {}` `{target}` -> {outcome} ({} ms)",
                        st.name, st.duration_ms
                    );
                }
                if r.steps.len() > MAX_STEPS_PER_REQ {
                    let _ = writeln!(
                        out,
                        "  - _(+{} more steps)_",
                        r.steps.len() - MAX_STEPS_PER_REQ
                    );
                }
            }

            // Cross-service step diffs & published diffs for this request.
            if let Some(cs) = cross_service {
                let step_diffs: Vec<_> = cs.steps.iter().filter(|s| s.key == *key).collect();
                if !step_diffs.is_empty() {
                    let _ = writeln!(out, "- **Step diffs vs. baseline:**");
                    for sd in step_diffs.iter().take(MAX_STEPS_PER_REQ) {
                        let tag = step_change_tag(sd.change);
                        let target = sd
                            .new_target
                            .as_deref()
                            .or(sd.old_target.as_deref())
                            .unwrap_or("");
                        let target = clip_inline(&redact_text(target, &masker), 120);
                        let detail = match (&sd.old_outcome, &sd.new_outcome) {
                            (Some(o), Some(n)) if o != n => format!(
                                "`{}` -> `{}`",
                                clip_inline(&redact_text(o, &masker), 100),
                                clip_inline(&redact_text(n, &masker), 100)
                            ),
                            (None, Some(n)) => {
                                format!("`{}`", clip_inline(&redact_text(n, &masker), 120))
                            }
                            (Some(o), None) => {
                                format!("was `{}`", clip_inline(&redact_text(o, &masker), 120))
                            }
                            _ => match (&sd.old_target, &sd.new_target) {
                                (Some(ot), Some(nt)) if ot != nt => format!(
                                    "target `{}` -> `{}`",
                                    clip_inline(&redact_text(ot, &masker), 90),
                                    clip_inline(&redact_text(nt, &masker), 90)
                                ),
                                _ => String::new(),
                            },
                        };
                        let _ = writeln!(
                            out,
                            "  - `[{tag}] {} {}` `{target}` {detail}",
                            sd.service, sd.name
                        );
                    }
                }

                let pub_diffs: Vec<_> = cs.published.iter().filter(|p| p.key == *key).collect();
                if !pub_diffs.is_empty() {
                    let _ = writeln!(out, "- **Published evidence diffs:**");
                    for pd in pub_diffs.iter().take(MAX_PUBLISHED_PER_REQ) {
                        let k = redact_text(&pd.evidence_key, &masker);
                        let val_str = match pd.kind {
                            ChangeKind::Added => format!(
                                "+ {}",
                                pd.new.as_ref().map_or_else(
                                    || "null".into(),
                                    |v| format_json_preview(v, &masker)
                                )
                            ),
                            ChangeKind::Removed => format!(
                                "- {}",
                                pd.old.as_ref().map_or_else(
                                    || "null".into(),
                                    |v| format_json_preview(v, &masker)
                                )
                            ),
                            ChangeKind::Changed => format!(
                                "{} -> {}",
                                pd.old.as_ref().map_or_else(
                                    || "null".into(),
                                    |v| format_json_preview(v, &masker)
                                ),
                                pd.new.as_ref().map_or_else(
                                    || "null".into(),
                                    |v| format_json_preview(v, &masker)
                                )
                            ),
                        };
                        let _ = writeln!(out, "  - `{k}`: {val_str}");
                    }
                }
            }

            // Response diff vs baseline for this request.
            if let Some(rd) = resp_by_key.get(key)
                && rd.differs()
            {
                let _ = writeln!(out, "- **Response diff vs. baseline:**");
                if let Some((a, b)) = rd.status {
                    let _ = writeln!(
                        out,
                        "  - Status: `{}` -> `{}`",
                        a.map_or_else(|| "-".into(), |c| c.to_string()),
                        b.map_or_else(|| "-".into(), |c| c.to_string())
                    );
                }
                for h in rd.headers.iter().take(MAX_DIFF_HEADERS_PER_REQ) {
                    let old = h
                        .old
                        .as_deref()
                        .map(|v| clip_inline(&redact_header_value(&h.name, v, &masker), 80))
                        .unwrap_or_else(|| "(absent)".into());
                    let new = h
                        .new
                        .as_deref()
                        .map(|v| clip_inline(&redact_header_value(&h.name, v, &masker), 80))
                        .unwrap_or_else(|| "(absent)".into());
                    let _ = writeln!(out, "  - Header `{}`: `{old}` -> `{new}`", h.name);
                }
                if rd.headers.len() > MAX_DIFF_HEADERS_PER_REQ {
                    let _ = writeln!(
                        out,
                        "  - _(+{} more header diffs)_",
                        rd.headers.len() - MAX_DIFF_HEADERS_PER_REQ
                    );
                }
                for fc in rd.body.iter().take(MAX_DIFF_BODY_PER_REQ) {
                    let desc = match fc.kind {
                        ChangeKind::Added => format!(
                            "+ {}",
                            fc.new
                                .as_ref()
                                .map_or_else(|| "null".into(), |v| format_json_preview(v, &masker))
                        ),
                        ChangeKind::Removed => format!(
                            "- {}",
                            fc.old
                                .as_ref()
                                .map_or_else(|| "null".into(), |v| format_json_preview(v, &masker))
                        ),
                        ChangeKind::Changed => format!(
                            "{} -> {}",
                            fc.old
                                .as_ref()
                                .map_or_else(|| "null".into(), |v| format_json_preview(v, &masker)),
                            fc.new
                                .as_ref()
                                .map_or_else(|| "null".into(), |v| format_json_preview(v, &masker))
                        ),
                    };
                    let _ = writeln!(out, "  - Body `{}`: {desc}", fc.path);
                }
                if rd.body.len() > MAX_DIFF_BODY_PER_REQ || rd.more {
                    let extra = rd.body.len().saturating_sub(MAX_DIFF_BODY_PER_REQ);
                    let suffix = if rd.more { "+" } else { "" };
                    let _ = writeln!(out, "  - _(+{extra}{suffix} more body diffs)_");
                }
            }

            out.push('\n');
        }
        if failing_items.len() > MAX_FAILED_REQUESTS {
            let _ = writeln!(
                out,
                "_({} additional failing requests omitted.)_\n",
                failing_items.len() - MAX_FAILED_REQUESTS
            );
        }
    }

    // ---- Failed Hooks ------------------------------------------------------
    let failed_hooks: Vec<_> = summary
        .hooks
        .iter()
        .filter(|h| h.error.is_some() || h.tests.iter().any(|t| t.status == TestStatus::Failed))
        .collect();
    if !failed_hooks.is_empty() {
        let _ = writeln!(out, "## Failed Hooks\n");
        for h in failed_hooks.iter().take(6) {
            let scope = if h.scope.is_empty() {
                "collection"
            } else {
                h.scope.as_str()
            };
            let _ = writeln!(out, "- **{:?} ({scope}):**", h.kind);
            if let Some(err) = &h.error {
                let _ = writeln!(
                    out,
                    "  - Error: {}",
                    clip_inline(&redact_text(err, &masker), MAX_ERROR_PREVIEW)
                );
            }
            for t in h.tests.iter().filter(|t| t.status == TestStatus::Failed) {
                let msg = t
                    .error
                    .as_deref()
                    .map(|e| clip_inline(&redact_text(e, &masker), MAX_ERROR_PREVIEW))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  - `{}`: {msg}",
                    clip_inline(&redact_text(&t.name, &masker), 120)
                );
            }
        }
        out.push('\n');
    }

    // ---- Latency Regressions -----------------------------------------------
    if let Some(cs) = cross_service {
        let regs: Vec<_> = cs.latency_regressions().collect();
        if !regs.is_empty() {
            let _ = writeln!(
                out,
                "## Latency Regressions (>= +{LATENCY_REGRESSION_PCT:.0}% and >= +{LATENCY_REGRESSION_MS} ms)\n"
            );
            for l in regs.iter().take(MAX_LATENCY_REGRESSIONS) {
                let _ = writeln!(
                    out,
                    "- `{}`: {} ms -> {} ms (`{:+} ms`, `{}`)",
                    l.key.label(),
                    l.a_ms,
                    l.b_ms,
                    l.delta_ms,
                    fmt_pct(l.percent_change)
                );
            }
            if regs.len() > MAX_LATENCY_REGRESSIONS {
                let _ = writeln!(
                    out,
                    "- _(+{} more latency regressions)_",
                    regs.len() - MAX_LATENCY_REGRESSIONS
                );
            }
            out.push('\n');
        }

        // ---- Other comparison diffs on non-failing requests ----------------
        let other_steps: Vec<_> = cs
            .steps
            .iter()
            .filter(|s| !interesting_keys.contains(&s.key))
            .collect();
        let other_pub: Vec<_> = cs
            .published
            .iter()
            .filter(|p| !interesting_keys.contains(&p.key))
            .collect();
        if !other_steps.is_empty() || !other_pub.is_empty() {
            let _ = writeln!(out, "## Other Cross-Service Changes\n");
            for sd in other_steps.iter().take(MAX_OTHER_CHANGES) {
                let target = sd
                    .new_target
                    .as_deref()
                    .or(sd.old_target.as_deref())
                    .unwrap_or("");
                let _ = writeln!(
                    out,
                    "- `{}` `[{}]` `{} {}` `{}`",
                    sd.key.label(),
                    step_change_tag(sd.change),
                    sd.service,
                    sd.name,
                    clip_inline(&redact_text(target, &masker), 100)
                );
            }
            for pd in other_pub.iter().take(MAX_OTHER_CHANGES) {
                let _ = writeln!(
                    out,
                    "- `{}` evidence `{}` ({:?})",
                    pd.key.label(),
                    redact_text(&pd.evidence_key, &masker),
                    pd.kind
                );
            }
            out.push('\n');
        }
    }

    // Fallback when called on a completely green run with no regressions.
    if failing_items.is_empty()
        && failed_hooks.is_empty()
        && cross_service.is_none_or(|cs| !cs.has_regressions())
    {
        let _ = writeln!(out, "\nNo failures or regressions detected.\n");
    }

    cap_packet(out, max_chars)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rigel_script::TestResult;
    use serde_json::json;

    use super::*;
    use crate::run_store::diff::{FieldChange, HeaderChange, Presence, diff_summaries};
    use crate::steps::Step;

    fn sample_request(path: &str, url: &str, status: Option<u16>, ms: u64) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: path.into(),
            name: path.into(),
            folders: vec![],
            method: "POST".into(),
            url: url.into(),
            status,
            status_text: if status == Some(500) {
                "Internal Server Error".into()
            } else {
                "OK".into()
            },
            time_ms: ms,
            time_us: 0,
            size: 128,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            published: BTreeMap::new(),
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    fn sample_summary(results: Vec<RequestResult>, duration_ms: u64) -> RunSummary {
        let failed = results.iter().filter(|r| r.failed()).count();
        let tests_failed: usize = results
            .iter()
            .flat_map(|r| &r.tests)
            .filter(|t| t.status == TestStatus::Failed)
            .count();
        let tests_passed: usize = results
            .iter()
            .flat_map(|r| &r.tests)
            .filter(|t| t.status == TestStatus::Passed)
            .count();
        RunSummary {
            collection: "checkout-e2e".into(),
            environment: Some("staging".into()),
            stats: crate::runner::RunStats {
                iterations: 1,
                requests: results.len(),
                requests_failed: failed,
                tests_passed,
                tests_failed,
                ..Default::default()
            },
            results,
            duration_ms,
            seed: 1337,
            run_id: "run-99".into(),
            hooks: vec![],
            cancelled: false,
            variables: Default::default(),
            project: None,
            plain_summary: vec![],
        }
    }

    #[test]
    fn renders_compare_failure_packet_with_steps_diffs_and_latency() {
        let mut a1 = sample_request(
            "orders/create.req.toml",
            "https://api.test/orders",
            Some(201),
            100,
        );
        a1.tests.push(TestResult {
            name: "returns 201".into(),
            status: TestStatus::Passed,
            error: None,
        });
        a1.steps.push(Step {
            kind: "messages".into(),
            name: "wait".into(),
            target: "kafka:orders.created".into(),
            at_ms: 10,
            duration_ms: 20,
            ok: true,
            outcome: "matched".into(),
            artifact: None,
        });
        a1.published.insert("order_status".into(), json!("created"));

        let mut b1 = sample_request(
            "orders/create.req.toml",
            "https://api.test/orders",
            Some(500),
            260,
        );
        b1.tests.push(TestResult {
            name: "returns 201".into(),
            status: TestStatus::Failed,
            error: Some("expected 201, got 500".into()),
        });
        b1.steps.push(Step {
            kind: "db".into(),
            name: "query".into(),
            target: "pg: SELECT * FROM orders".into(),
            at_ms: 5,
            duration_ms: 12,
            ok: true,
            outcome: "0 rows".into(),
            artifact: None,
        });
        b1.steps.push(Step {
            kind: "messages".into(),
            name: "wait".into(),
            target: "kafka:orders.created".into(),
            at_ms: 20,
            duration_ms: 100,
            ok: false,
            outcome: "timed out".into(),
            artifact: None,
        });
        b1.published.insert("order_status".into(), json!("failed"));

        let sa = sample_summary(vec![a1], 100);
        let sb = sample_summary(vec![b1], 260);
        let cmp = crate::run_store::compare(&sa, &sb);
        let cs = diff_summaries(&sa, &sb);
        let rdiff = RunDiff {
            a: "run-a".into(),
            b: "run-b".into(),
            requests: vec![RequestDiff {
                key: RequestKey {
                    path: "orders/create.req.toml".into(),
                    iteration: 0,
                    occurrence: 0,
                },
                label: "orders/create.req.toml".into(),
                method: "POST".into(),
                presence: Presence::Both,
                status: Some((Some(201), Some(500))),
                headers: vec![HeaderChange {
                    name: "x-mode".into(),
                    old: Some("normal".into()),
                    new: Some("degraded".into()),
                }],
                body: vec![FieldChange {
                    path: "$.error".into(),
                    kind: ChangeKind::Added,
                    old: None,
                    new: Some(json!("payment unavailable")),
                }],
                more: false,
                notes: vec![],
                time_ms: (100, 260),
            }],
        };
        let meta_b = RunMeta {
            id: "20261218-120000-smoke".into(),
            config: Some("Smoke".into()),
            collection: "checkout-e2e".into(),
            environment: Some("staging".into()),
            started_ms: 0,
            duration_ms: 260,
            success: false,
            source: "desktop".into(),
            requests: 1,
            requests_failed: 1,
            tests_passed: 0,
            tests_failed: 1,
            flaky: 0,
            iterations: 1,
            seed: 1337,
            cancelled: false,
            rerun_of: None,
        };
        let meta_a = RunMeta {
            id: "20261218-110000-smoke".into(),
            success: true,
            ..meta_b.clone()
        };

        let ctx = FailurePacketContext {
            meta: Some(&meta_b),
            baseline_meta: Some(&meta_a),
            against_baseline: true,
            git_ref: Some("feat/checkout@deadbee"),
            ..Default::default()
        };
        let md = format_failure_packet(&sb, Some(&cmp), Some(&cs), Some(&rdiff), &ctx);
        assert!(md.contains("# Rigel Failure Packet"), "{md}");
        assert!(md.contains("`checkout-e2e`"), "{md}");
        assert!(md.contains("`staging`"), "{md}");
        assert!(md.contains("`feat/checkout@deadbee`"), "{md}");
        assert!(md.contains("pinned baseline"), "{md}");
        assert!(md.contains("orders/create.req.toml"), "{md}");
        assert!(md.contains("[NEWLY FAILING]"), "{md}");
        assert!(md.contains("[FAIL] kafka wait"), "{md}");
        assert!(md.contains("[PASS] db query"), "{md}");
        assert!(md.contains("Step diffs vs. baseline"), "{md}");
        assert!(md.contains("Published evidence diffs"), "{md}");
        assert!(md.contains("Response diff vs. baseline"), "{md}");
        assert!(md.contains("$.error"), "{md}");
        assert!(md.contains("Latency Regressions"), "{md}");
        assert!(md.contains("+160 ms"), "{md}");
    }

    #[test]
    fn masks_all_secrets_urls_headers_and_tokens() {
        let gh_tok = format!("ghp_{}", "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5");
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{}.sig_9aZ1234", "eyJzdWIiOiIxIn0");
        let custom_secret = "ultra-secret-billing-key-9911";

        let mut req = sample_request(
            "auth/login.req.toml",
            &format!(
                "https://alice:superpass123@api.test/v1/login?api_key=key_live_987654&token={gh_tok}&page=2&sig=hmac999"
            ),
            Some(401),
            45,
        );
        req.error = Some(format!(
            "Authorization: Bearer {jwt} failed with {custom_secret}"
        ));
        req.tests.push(TestResult {
            name: "auth works".into(),
            status: TestStatus::Failed,
            error: Some(format!("client_secret=mysecretval123 token={gh_tok}")),
        });
        req.steps.push(Step {
            kind: "db".into(),
            name: "query".into(),
            target: format!("postgres://admin:dbpass99@db.local/app {custom_secret}"),
            at_ms: 1,
            duration_ms: 5,
            ok: false,
            outcome: format!("rejected Bearer {jwt}"),
            artifact: None,
        });

        let summary = sample_summary(vec![req], 45);
        let rdiff = RunDiff {
            a: "a".into(),
            b: "b".into(),
            requests: vec![RequestDiff {
                key: RequestKey {
                    path: "auth/login.req.toml".into(),
                    iteration: 0,
                    occurrence: 0,
                },
                label: "auth/login.req.toml".into(),
                method: "POST".into(),
                presence: Presence::Both,
                status: Some((Some(200), Some(401))),
                headers: vec![
                    HeaderChange {
                        name: "authorization".into(),
                        old: Some("Bearer oldtoken12345".into()),
                        new: Some("Bearer newtoken67890".into()),
                    },
                    HeaderChange {
                        name: "x-api-key".into(),
                        old: None,
                        new: Some("secret-header-val".into()),
                    },
                    HeaderChange {
                        name: "set-cookie".into(),
                        old: None,
                        new: Some("sid=cookievalue999; HttpOnly".into()),
                    },
                ],
                body: vec![FieldChange {
                    path: "$.token".into(),
                    kind: ChangeKind::Changed,
                    old: Some(json!(custom_secret)),
                    new: Some(json!(gh_tok.clone())),
                }],
                more: false,
                notes: vec![],
                time_ms: (10, 45),
            }],
        };

        let secrets = vec![custom_secret.to_owned()];
        let ctx = FailurePacketContext {
            secrets: &secrets,
            ..Default::default()
        };
        let md = format_failure_packet(&summary, None, None, Some(&rdiff), &ctx);

        for leaked in [
            "alice:superpass123",
            "superpass123",
            "key_live_987654",
            "hmac999",
            gh_tok.as_str(),
            jwt.as_str(),
            custom_secret,
            "mysecretval123",
            "oldtoken12345",
            "newtoken67890",
            "secret-header-val",
            "cookievalue999",
        ] {
            assert!(!md.contains(leaked), "secret leaked ({leaked}) in:\n{md}");
        }
        // Safe query parameter preserved.
        assert!(md.contains("page=2"), "{md}");
    }

    #[test]
    fn caps_large_packet_cleanly() {
        let mut results = Vec::new();
        for i in 0..25 {
            let mut r = sample_request(
                &format!("suite/req_{i:02}.req.toml"),
                &format!("https://api.test/items/{i}"),
                Some(500),
                120,
            );
            r.error = Some("x".repeat(400));
            for j in 0..15 {
                r.tests.push(TestResult {
                    name: format!("assertion_{j}"),
                    status: TestStatus::Failed,
                    error: Some("failure detail ".repeat(30)),
                });
            }
            results.push(r);
        }
        let summary = sample_summary(results, 3000);
        let ctx = FailurePacketContext {
            max_chars: Some(1500),
            ..Default::default()
        };
        let md = format_failure_packet(&summary, None, None, None, &ctx);
        assert!(md.chars().count() <= 1500, "len={}", md.chars().count());
        assert!(md.contains("Truncated at 1500 chars"), "{md}");
    }
}
