//! Compact, secret-masked Markdown failure packets for AI coding agents.
//!
//! [`format_failure_packet`] turns a failing [`RunSummary`] (and optional
//! comparison / [`CrossServiceDiff`] / [`RunDiff`]) into a bounded diagnostic
//! summary safe to paste directly into Claude Code, Cursor, or Antigravity.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::OnceLock;

use regex::Regex;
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
/// Maximum prefix of a single string scanned before clipping to [`MAX_VALUE_PREVIEW`].
/// Large enough that any token overlapping the visible preview is matched in full,
/// while bounding work to O(1) even on multi-megabyte bodies.
const MAX_STRING_SCAN_BYTES: usize = 1024;
const MAX_INLINE_OBJECT_KEYS: usize = 8;
const MAX_INLINE_ARRAY_ITEMS: usize = 6;
const MAX_JSON_PREVIEW_DEPTH: usize = 2;

/// Field / query parameter names whose values are always masked.
const SENSITIVE_KEYS: &[&str] = &[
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
    "passphrase",
    "auth",
    "authorization",
    "cookie",
    "set-cookie",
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

fn url_userinfo_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)([^/\s@:]+):([^/\s@]+)@").expect("static regex")
    })
}

fn mask_embedded_url_userinfo(text: &str) -> String {
    if !text.contains("://") || !text.contains('@') {
        return text.to_owned();
    }
    url_userinfo_re()
        .replace_all(text, |caps: &regex::Captures| {
            let pass = &caps[3];
            if pass.contains(STARS) || pass.starts_with("{{") || pass.starts_with("${") {
                caps[0].to_owned()
            } else {
                format!("{}{STARS}@", &caps[1])
            }
        })
        .into_owned()
}

fn redact_text(text: &str, masker: &Masker) -> String {
    let url_masked = mask_embedded_url_userinfo(text);
    let first = masker.text(&url_masked);
    rigel_secretscan::mask_credentials(&first, STARS)
}

fn is_sensitive_key(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if SENSITIVE_KEYS.contains(&lower.as_str()) {
        return true;
    }
    let normalized = lower.replace('-', "_");
    if SENSITIVE_KEYS.contains(&normalized.as_str()) {
        return true;
    }
    normalized.contains("secret")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("passphrase")
        || normalized.contains("api_key")
        || normalized.contains("apikey")
        || normalized.contains("private_key")
        || normalized.contains("credential")
        || normalized.contains("cookie")
        || normalized.contains("authorization")
        || normalized.starts_with("auth_")
        || normalized.ends_with("_auth")
        || (normalized.contains("token") && !rigel_secretscan::is_paging_name(&lower))
}

/// Extract the trailing property name from a JSONPath emitted by `diff.rs`
/// (e.g. `$.access_token` -> `"access_token"`, `$.items[id=1]['client_secret']` -> `"client_secret"`,
/// `$.tokens[0]` -> `"tokens"`).
fn last_json_path_key(path: &str) -> Option<String> {
    let mut s = path.trim();
    // Strip trailing array index / id selectors like `[0]` or `[id=4]`.
    while let Some(open) = s.rfind('[') {
        if !s.ends_with(']') {
            break;
        }
        let inner = &s[open + 1..s.len() - 1];
        if (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
            || (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
        {
            let unquoted = &inner[1..inner.len() - 1];
            return Some(unquoted.replace("\\'", "'").replace("\\\\", "\\"));
        }
        if inner.starts_with("id=") || inner.bytes().all(|b| b.is_ascii_digit()) {
            s = &s[..open];
            continue;
        }
        break;
    }
    let (_, tail) = s.rsplit_once('.')?;
    (!tail.is_empty()).then(|| tail.to_owned())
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
                let v_str = if is_sensitive_key(&k_str) {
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

/// Take a valid UTF-8 prefix of at most `max_bytes`, keeping masking bounded on
/// arbitrarily large string leaves.
fn bounded_prefix(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn redact_bounded_string(s: &str, masker: &Masker, max_chars: usize) -> String {
    let (prefix, cut) = bounded_prefix(s, MAX_STRING_SCAN_BYTES);
    let masked = redact_text(prefix, masker);
    let mut clipped = clip_inline(&masked, max_chars);
    if cut && !clipped.ends_with('…') {
        clipped.push('…');
    }
    clipped
}

fn write_json_preview(v: &Value, masker: &Masker, out: &mut String, depth: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let _ = write!(out, "{n}");
        }
        Value::String(s) => {
            let preview = redact_bounded_string(s, masker, MAX_VALUE_PREVIEW);
            let _ = write!(out, "{preview:?}");
        }
        Value::Array(arr) => {
            if depth >= MAX_JSON_PREVIEW_DEPTH || arr.len() > MAX_INLINE_ARRAY_ITEMS {
                let _ = write!(out, "[array, {} items]", arr.len());
                return;
            }
            out.push('[');
            let mut truncated = false;
            for (i, item) in arr.iter().enumerate() {
                if out.chars().count() >= MAX_VALUE_PREVIEW {
                    truncated = true;
                    break;
                }
                if i > 0 {
                    out.push_str(", ");
                }
                write_json_preview(item, masker, out, depth + 1);
            }
            if truncated {
                out.push_str(", …");
            }
            out.push(']');
        }
        Value::Object(map) => {
            if depth >= MAX_JSON_PREVIEW_DEPTH || map.len() > MAX_INLINE_OBJECT_KEYS {
                let _ = write!(out, "{{object, {} keys}}", map.len());
                return;
            }
            out.push('{');
            let mut truncated = false;
            for (i, (k, val)) in map.iter().enumerate() {
                if out.chars().count() >= MAX_VALUE_PREVIEW {
                    truncated = true;
                    break;
                }
                if i > 0 {
                    out.push_str(", ");
                }
                let safe_k = redact_bounded_string(k, masker, 40);
                let _ = write!(out, "{safe_k:?}: ");
                if is_sensitive_key(k) {
                    let _ = write!(out, "{STARS:?}");
                } else {
                    write_json_preview(val, masker, out, depth + 1);
                }
            }
            if truncated {
                out.push_str(", …");
            }
            out.push('}');
        }
    }
}

fn format_json_preview(v: &Value, masker: &Masker) -> String {
    let mut out = String::with_capacity(64);
    write_json_preview(v, masker, &mut out, 0);
    clip_inline(&out, MAX_VALUE_PREVIEW)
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
                let val = if is_sensitive_key(k) {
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

            // Failed assertions (indexed with occurrence count so duplicate assertion names match accurately).
            let mut test_occ: HashMap<&str, usize> = HashMap::new();
            let mut failed_tests: Vec<(usize, &rigel_script::TestResult)> = Vec::new();
            for t in &r.tests {
                let occ = test_occ.entry(t.name.as_str()).or_insert(0);
                let cur = *occ;
                *occ += 1;
                if t.status == TestStatus::Failed {
                    failed_tests.push((cur, t));
                }
            }
            if !failed_tests.is_empty() {
                let _ = writeln!(out, "- **Failed assertions ({}):**", failed_tests.len());
                for (occ, t) in failed_tests.iter().take(MAX_ASSERTIONS_PER_REQ) {
                    let badge = cross_service
                        .and_then(|cs| {
                            cs.assertions
                                .iter()
                                .find(|f| f.key == *key && f.name == t.name && f.occurrence == *occ)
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
                        let sensitive = is_sensitive_key(&pd.evidence_key);
                        let fmt_val = |v: &Option<Value>| {
                            if sensitive {
                                format!("{STARS:?}")
                            } else {
                                v.as_ref().map_or_else(
                                    || "null".into(),
                                    |val| format_json_preview(val, &masker),
                                )
                            }
                        };
                        let val_str = match pd.kind {
                            ChangeKind::Added => format!("+ {}", fmt_val(&pd.new)),
                            ChangeKind::Removed => format!("- {}", fmt_val(&pd.old)),
                            ChangeKind::Changed => {
                                format!("{} -> {}", fmt_val(&pd.old), fmt_val(&pd.new))
                            }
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
                    let sensitive =
                        last_json_path_key(&fc.path).is_some_and(|k| is_sensitive_key(&k));
                    let fmt_val = |v: &Option<Value>| {
                        if sensitive {
                            format!("{STARS:?}")
                        } else {
                            v.as_ref().map_or_else(
                                || "null".into(),
                                |val| format_json_preview(val, &masker),
                            )
                        }
                    };
                    let desc = match fc.kind {
                        ChangeKind::Added => format!("+ {}", fmt_val(&fc.new)),
                        ChangeKind::Removed => format!("- {}", fmt_val(&fc.old)),
                        ChangeKind::Changed => {
                            format!("{} -> {}", fmt_val(&fc.old), fmt_val(&fc.new))
                        }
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

    #[test]
    fn masks_published_evidence_secrets_credential_keys_and_conn_strings() {
        // (i) ctx.secrets inside published, (ii) low-entropy password under a password key
        // with empty ctx.secrets, (iii) connection-string password inside conn, and (iv)
        // round-trip through save_run + load_summary after mask_summary.
        let conn_pw_old = format!("Old{}123!", "Pass");
        let conn_pw_new = format!("Win{}2026!", "ter");
        let conn_key = format!("Pass{}", "word");
        let mut a1 = sample_request("orders/pay.req.toml", "https://api.test/pay", Some(200), 50);
        a1.published.insert("password".into(), json!("cat"));
        a1.published.insert(
            "conn".into(),
            json!(format!(
                "Server=db.internal;Uid=app;{conn_key}={conn_pw_old};Db=prod"
            )),
        );
        a1.published.insert(
            "nested".into(),
            json!({ "db": { "password": "dog" }, "author": "Ada" }),
        );
        a1.published
            .insert("note".into(), json!("known-secret-value-99"));

        let mut b1 = sample_request("orders/pay.req.toml", "https://api.test/pay", Some(500), 60);
        b1.tests.push(TestResult {
            name: "paid".into(),
            status: TestStatus::Failed,
            error: Some("500".into()),
        });
        b1.published.insert("password".into(), json!("hat"));
        b1.published.insert(
            "conn".into(),
            json!(format!(
                "Server=db.internal;Uid=app;{conn_key}={conn_pw_new};Db=prod"
            )),
        );
        b1.published.insert(
            "nested".into(),
            json!({ "db": { "password": "fox" }, "author": "Grace" }),
        );
        b1.published
            .insert("note".into(), json!("other known-secret-value-99"));

        // Case (ii) + (iii): empty ctx.secrets (mimicking desktop when keychain is unavailable).
        let sa = sample_summary(vec![a1.clone()], 50);
        let sb = sample_summary(vec![b1.clone()], 60);
        let cs = diff_summaries(&sa, &sb);
        let md_empty =
            format_failure_packet(&sb, None, Some(&cs), None, &FailurePacketContext::default());
        for leaked in [
            "\"cat\"",
            "\"hat\"",
            "\"dog\"",
            "\"fox\"",
            conn_pw_old.as_str(),
            conn_pw_new.as_str(),
        ] {
            assert!(
                !md_empty.contains(leaked),
                "leaked {leaked} in:\n{md_empty}"
            );
        }
        // Benign `"author"` key is preserved (not false-positived by `"auth"`).
        assert!(md_empty.contains("Grace"), "{md_empty}");

        // Case (i): explicit ctx.secrets masks custom secret in published.
        let secrets = vec!["known-secret-value-99".to_owned()];
        let md_sec = format_failure_packet(
            &sb,
            None,
            Some(&cs),
            None,
            &FailurePacketContext {
                secrets: &secrets,
                ..Default::default()
            },
        );
        assert!(
            !md_sec.contains("known-secret-value-99"),
            "leaked known secret:\n{md_sec}"
        );

        // Case (iv): save_run -> load_summary masks published on disk before packet creation.
        let dir = tempfile::tempdir().unwrap();
        let info = crate::run_store::RunInfo {
            source: "desktop".into(),
            secrets: secrets.clone(),
            ..Default::default()
        };
        let meta_a = crate::run_store::save_run(dir.path(), &sa, &info).unwrap();
        let meta_b = crate::run_store::save_run(dir.path(), &sb, &info).unwrap();
        let loaded_a = crate::run_store::load_summary(dir.path(), &meta_a.id).unwrap();
        let loaded_b = crate::run_store::load_summary(dir.path(), &meta_b.id).unwrap();
        let loaded_cs = diff_summaries(&loaded_a, &loaded_b);
        let md_loaded = format_failure_packet(
            &loaded_b,
            None,
            Some(&loaded_cs),
            None,
            &FailurePacketContext::default(),
        );
        assert!(
            !md_loaded.contains("known-secret-value-99"),
            "loaded summary leaked secret:\n{md_loaded}"
        );
        assert!(
            !md_loaded.contains("Winter2026!"),
            "loaded summary leaked conn password:\n{md_loaded}"
        );
    }

    #[test]
    fn masks_credential_named_body_diff_paths_and_summarizes_large_containers() {
        let mut req = sample_request(
            "auth/refresh.req.toml",
            "https://api.test/refresh",
            Some(401),
            30,
        );
        req.tests.push(TestResult {
            name: "refreshed".into(),
            status: TestStatus::Failed,
            error: Some("401".into()),
        });
        let summary = sample_summary(vec![req], 30);

        let mut big_obj = serde_json::Map::new();
        for i in 0..20 {
            big_obj.insert(format!("field_{i}"), json!("v".repeat(200)));
        }
        let big_arr: Vec<Value> = (0..25).map(|i| json!(i)).collect();

        let rdiff = RunDiff {
            a: "a".into(),
            b: "b".into(),
            requests: vec![RequestDiff {
                key: RequestKey {
                    path: "auth/refresh.req.toml".into(),
                    iteration: 0,
                    occurrence: 0,
                },
                label: "auth/refresh.req.toml".into(),
                method: "POST".into(),
                presence: Presence::Both,
                status: Some((Some(200), Some(401))),
                headers: vec![],
                body: vec![
                    FieldChange {
                        path: "$.access_token".into(),
                        kind: ChangeKind::Changed,
                        old: Some(json!("abc123opaque")),
                        new: Some(json!("xyz789opaque")),
                    },
                    FieldChange {
                        path: "$.nested['client_secret']".into(),
                        kind: ChangeKind::Added,
                        old: None,
                        new: Some(json!("lowentropy")),
                    },
                    FieldChange {
                        path: "$.payload".into(),
                        kind: ChangeKind::Changed,
                        old: Some(Value::Object(big_obj)),
                        new: Some(Value::Array(big_arr)),
                    },
                ],
                more: false,
                notes: vec![],
                time_ms: (10, 30),
            }],
        };

        let md = format_failure_packet(
            &summary,
            None,
            None,
            Some(&rdiff),
            &FailurePacketContext::default(),
        );
        assert!(!md.contains("abc123opaque"), "{md}");
        assert!(!md.contains("xyz789opaque"), "{md}");
        assert!(!md.contains("lowentropy"), "{md}");
        assert!(
            md.contains("Body `$.access_token`: \"***\" -> \"***\""),
            "{md}"
        );
        assert!(md.contains("{object, 20 keys}"), "{md}");
        assert!(md.contains("[array, 25 items]"), "{md}");
    }

    #[test]
    fn duplicate_assertion_names_match_by_occurrence() {
        let mut a1 = sample_request("dup.req.toml", "https://api.test/dup", Some(200), 20);
        a1.tests = vec![
            TestResult {
                name: "check".into(),
                status: TestStatus::Failed,
                error: Some("still broken".into()),
            },
            TestResult {
                name: "check".into(),
                status: TestStatus::Passed,
                error: None,
            },
        ];
        let mut b1 = sample_request("dup.req.toml", "https://api.test/dup", Some(200), 20);
        b1.tests = vec![
            TestResult {
                name: "check".into(),
                status: TestStatus::Failed,
                error: Some("still broken".into()),
            },
            TestResult {
                name: "check".into(),
                status: TestStatus::Failed,
                error: Some("second regressed".into()),
            },
        ];
        let sa = sample_summary(vec![a1], 20);
        let sb = sample_summary(vec![b1], 20);
        let cs = diff_summaries(&sa, &sb);
        let md =
            format_failure_packet(&sb, None, Some(&cs), None, &FailurePacketContext::default());
        assert!(md.contains("  - `check`: still broken\n"), "{md}");
        assert!(
            md.contains("  - `check` `[NEWLY FAILING]`: second regressed\n"),
            "{md}"
        );
    }
}
