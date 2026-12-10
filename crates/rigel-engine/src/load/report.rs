//! The load-test report: JSON (schema below), a text summary and a
//! self-contained HTML page (inline CSS and SVG, no scripts, no network).
//!
//! JSON schema, version 1 (`schema` is bumped on breaking changes; unknown
//! fields must be ignored by readers):
//!
//! ```text
//! { schema, name, collection, environment?, started_at (unix s), duration_ms,
//!   seed, cancelled, aborted_by? (threshold expr), passed, hosts[],
//!   profile { ...the load profile as saved... },
//!   stats { elapsed_ms, vus, requests, failed, iterations, dropped_iterations,
//!           rps_now, rps_avg, error_pct, bytes_in,
//!           errors { http, timeout, connect, assertion, other },
//!           latency { count, min_ms, mean_ms, p50_ms, p90_ms, p95_ms, p99_ms, max_ms },
//!           series [ { t, requests, failed, vus, p50_ms, p95_ms, p99_ms,
//!                      max_ms, error_pct, bytes_in } ],
//!           per_request [ { name, path, method, requests, failed, errors,
//!                           bytes_in, latency } ],
//!           thresholds [ { expr, request?, metric, op, limit, value, unit, passed } ],
//!           top_errors [ { key, count, examples [ { name, path, method, url (no query),
//!                          status?, status_text, size, time_ms, iteration, error?,
//!                          failed_tests[], sample? { headers [[name, value]], body,
//!                          body_size, truncated, console[] } } ] } ],
//!           setup_runs, setup_failed } }
//! ```

use std::fmt::Write as _;

use rigel_model::load::LoadProfile;
use serde::{Deserialize, Serialize};

use super::metrics::{ErrorExample, LiveStats, SeriesPoint};
use crate::report_html::esc;

/// Version of the JSON report layout.
pub const REPORT_SCHEMA: u32 = 1;

/// The result of a load test.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoadReport {
    /// Layout version ([`REPORT_SCHEMA`]).
    pub schema: u32,
    /// Profile name.
    pub name: String,
    /// Collection name.
    pub collection: String,
    /// Environment used.
    pub environment: Option<String>,
    /// Start time, seconds since the Unix epoch.
    pub started_at: u64,
    /// Wall time of the run including the drain, in milliseconds.
    pub duration_ms: u64,
    /// Seed of the random streams (faker, think time); reuse it to repeat.
    pub seed: u64,
    /// The run was stopped by the user.
    pub cancelled: bool,
    /// The threshold that aborted the run, if any.
    pub aborted_by: Option<String>,
    /// Every threshold held and the run was not aborted.
    pub passed: bool,
    /// Hosts that were targeted.
    pub hosts: Vec<String>,
    /// The profile that ran.
    pub profile: LoadProfile,
    /// Final numbers.
    pub stats: LiveStats,
    /// Project the collection belongs to (ADR 0030); `None` in reports saved before it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl LoadReport {
    /// `<project> / <environment>` (the collection name when no project is known).
    pub fn scope_label(&self) -> String {
        crate::scope::label(
            self.project.as_deref().unwrap_or(&self.collection),
            self.environment.as_deref(),
        )
    }

    /// Pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Parse a report from JSON.
    pub fn from_json(s: &str) -> Result<Self, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}

/// Bytes as `1.2 MB`.
pub fn human_bytes(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else if b >= 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// Milliseconds with a sensible number of decimals (`0.42ms`, `13.5ms`, `1.20s`).
pub fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else if ms >= 100.0 {
        format!("{ms:.0}ms")
    } else if ms >= 10.0 {
        format!("{ms:.1}ms")
    } else {
        format!("{ms:.2}ms")
    }
}

fn value_text(unit: &str, v: f64) -> String {
    match unit {
        "ms" => fmt_ms(v),
        "%" => format!("{v:.2}%"),
        "req/s" => format!("{v:.1}/s"),
        _ => format!("{v:.0}"),
    }
}

/// The live one-line progress (VUs, rps, p95, errors).
pub fn progress_line(s: &LiveStats) -> String {
    format!(
        "{:>5.1}s  vus {:<4} reqs {:<7} rps {:<8.1} p95 {:<9} errors {:.2}%",
        s.elapsed_ms as f64 / 1000.0,
        s.vus,
        s.requests,
        s.rps_now,
        fmt_ms(s.latency.p95_ms),
        s.error_pct
    )
}

/// An error example's request in one line: `POST /orders (Create order)`.
pub fn example_request(e: &ErrorExample) -> String {
    let mut s = format!("{} {}", e.method, e.url);
    if !e.name.is_empty() {
        let _ = write!(s, " ({})", e.name);
    }
    s
}

/// An error example's response in one line: `401 Unauthorized, 52 B`, the
/// transport error, or the failed tests.
pub fn example_response(e: &ErrorExample) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(st) = e.status {
        parts.push(
            format!("{st} {}", e.status_text).trim_end().to_owned()
                + &format!(", {}", human_bytes(e.size)),
        );
    }
    if let Some(err) = &e.error {
        parts.push(err.clone());
    }
    parts.extend(e.failed_tests.iter().cloned());
    if parts.is_empty() {
        "no response".into()
    } else {
        parts.join("; ")
    }
}

/// Everything known about one error example, as plain text: request, response status,
/// headers and body (cut), error with its cause chain or traceback, failed tests and
/// script output. Used by the HTML report and the desktop's Copy.
pub fn example_detail(e: &ErrorExample) -> String {
    let mut s = format!(
        "{}\niteration {}, {} ms\n",
        example_request(e),
        e.iteration,
        e.time_ms
    );
    if let Some(st) = e.status {
        let _ = writeln!(s, "\nHTTP {st} {}", e.status_text.trim_end());
    }
    if let Some(sm) = &e.sample {
        for (k, v) in &sm.headers {
            let _ = writeln!(s, "{k}: {v}");
        }
        if !sm.body.is_empty() {
            let _ = writeln!(s, "\n{}", sm.body);
            if sm.truncated {
                let _ = writeln!(
                    s,
                    "… (first {} of {})",
                    human_bytes(sm.body.len() as u64),
                    human_bytes(sm.body_size)
                );
            }
        }
    }
    if let Some(err) = &e.error {
        let _ = writeln!(s, "\nError:\n{err}");
    }
    if !e.failed_tests.is_empty() {
        let _ = writeln!(s, "\nFailed tests:");
        for t in &e.failed_tests {
            let _ = writeln!(s, "  {t}");
        }
    }
    if let Some(sm) = &e.sample
        && !sm.console.is_empty()
    {
        let _ = writeln!(s, "\nScript output:");
        for l in &sm.console {
            let _ = writeln!(s, "  {l}");
        }
    }
    s
}

/// `n` with thousands separators (`9,812`).
pub fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The final summary table as plain text.
pub fn summary_text(r: &LoadReport) -> String {
    let s = &r.stats;
    let mut o = String::new();
    let verdict = if r.passed { "PASSED" } else { "FAILED" };
    let _ = writeln!(
        o,
        "load test: {}  [{}]  {} ({}) on {}",
        if r.name.is_empty() {
            &r.collection
        } else {
            &r.name
        },
        verdict,
        r.collection,
        r.scope_label(),
        r.hosts.join(", ")
    );
    let _ = writeln!(
        o,
        "  duration {:.1}s   vus peak {}   iterations {}   seed {}",
        r.duration_ms as f64 / 1000.0,
        s.series.iter().map(|p| p.vus).max().unwrap_or(s.vus),
        s.iterations,
        r.seed
    );
    let _ = writeln!(
        o,
        "  requests {}   rps {:.1}   failed {} ({:.2}%)   data in {}",
        s.requests,
        s.rps_avg,
        s.failed,
        s.error_pct,
        human_bytes(s.bytes_in)
    );
    if s.dropped_iterations > 0 {
        let _ = writeln!(
            o,
            "  dropped iterations {} (max_vus reached)",
            s.dropped_iterations
        );
    }
    let l = &s.latency;
    let _ = writeln!(
        o,
        "  latency  min {}  mean {}  p50 {}  p90 {}  p95 {}  p99 {}  max {}",
        fmt_ms(l.min_ms),
        fmt_ms(l.mean_ms),
        fmt_ms(l.p50_ms),
        fmt_ms(l.p90_ms),
        fmt_ms(l.p95_ms),
        fmt_ms(l.p99_ms),
        fmt_ms(l.max_ms)
    );
    let e = &s.errors;
    if e.total() > 0 {
        let _ = writeln!(
            o,
            "  errors   http {}  timeout {}  connect {}  assertion {}  other {}",
            e.http, e.timeout, e.connect, e.assertion, e.other
        );
    }
    if !s.per_request.is_empty() {
        let _ = writeln!(
            o,
            "\n  {:<28} {:>8} {:>7} {:>9} {:>9} {:>9}",
            "request", "count", "fail", "p50", "p95", "p99"
        );
        for q in &s.per_request {
            let name: String = q.name.chars().take(28).collect();
            let _ = writeln!(
                o,
                "  {:<28} {:>8} {:>7} {:>9} {:>9} {:>9}",
                name,
                q.requests,
                q.failed,
                fmt_ms(q.latency.p50_ms),
                fmt_ms(q.latency.p95_ms),
                fmt_ms(q.latency.p99_ms)
            );
        }
    }
    if !s.top_errors.is_empty() {
        let _ = writeln!(o, "\n  top errors");
        for t in &s.top_errors {
            let Some(e) = t.example() else { continue };
            let _ = writeln!(
                o,
                "  {} x {}   e.g. {} -> {}",
                t.key,
                thousands(t.count),
                example_request(e),
                example_response(e)
            );
        }
    }
    if !s.thresholds.is_empty() {
        let _ = writeln!(o, "\n  thresholds");
        for t in &s.thresholds {
            let _ = writeln!(
                o,
                "  {} {:<28} {} {} {} (measured {})",
                if t.passed { "pass" } else { "FAIL" },
                t.expr,
                t.metric,
                t.op,
                value_text(&t.unit, t.limit),
                value_text(&t.unit, t.value)
            );
        }
    }
    if let Some(a) = &r.aborted_by {
        let _ = writeln!(o, "\n  aborted: threshold {a} failed");
    }
    if r.cancelled {
        let _ = writeln!(o, "\n  stopped by the user");
    }
    o
}

const CSS: &str = "\
:root{--bg:#fff;--fg:#1b1f24;--mut:#667085;--line:#e4e7ec;--card:#f6f8fa;--ok:#067647;--bad:#b42318;--c1:#2563eb;--c2:#d97706;--c3:#c026d3;--c4:#0f766e}\
@media(prefers-color-scheme:dark){:root{--bg:#0d1117;--fg:#e6edf3;--mut:#8b949e;--line:#30363d;--card:#161b22;--ok:#3fb950;--bad:#f85149;--c1:#58a6ff;--c2:#e3b341;--c3:#d2a8ff;--c4:#56d4c4}}\
*{box-sizing:border-box}body{margin:0;padding:24px 16px;background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,sans-serif}\
main{max-width:1000px;margin:0 auto}h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:28px 0 8px}\
.mut{color:var(--mut)}.ok{color:var(--ok)}.bad{color:var(--bad)}\
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(120px,1fr));gap:8px;margin:16px 0}\
.card{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:10px 12px}.card b{display:block;font-size:20px}\
.chart{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:8px 10px;margin:8px 0}\
.chart svg{width:100%;height:auto;display:block}.chart .t{font-size:12px;color:var(--mut)}\
.lg{display:flex;gap:14px;font-size:12px;color:var(--mut)}.lg i{display:inline-block;width:10px;height:3px;margin-right:5px;vertical-align:middle}\
table{width:100%;border-collapse:collapse}th,td{text-align:left;padding:6px 8px;border-bottom:1px solid var(--line)}\
td.n,th.n{text-align:right;font-variant-numeric:tabular-nums}code{font-family:ui-monospace,monospace;font-size:12px}\
details{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:6px 12px;margin:6px 0}summary{cursor:pointer}h3{font-size:13px;margin:10px 0 4px}\
pre{white-space:pre-wrap;word-break:break-all;font:12px/1.4 ui-monospace,monospace;margin:0;max-height:420px;overflow:auto}";

struct Line<'a> {
    label: &'a str,
    color: &'a str,
    values: Vec<f64>,
}

/// An inline SVG line chart over `points` (x = seconds).
fn chart(title: &str, unit: &str, xs: &[f64], lines: &[Line<'_>]) -> String {
    let (w, h, ml, mr, mt, mb) = (900.0, 220.0, 56.0, 12.0, 10.0, 24.0);
    let xmax = xs.last().copied().unwrap_or(1.0).max(1.0);
    let ymax = lines
        .iter()
        .flat_map(|l| l.values.iter().copied())
        .fold(0.0f64, f64::max);
    let ymax = nice(ymax.max(1e-9));
    let px = |x: f64| ml + (x / xmax) * (w - ml - mr);
    let py = |y: f64| mt + (1.0 - y / ymax) * (h - mt - mb);
    let mut o = String::new();
    let _ = write!(
        o,
        "<div class=chart><div class=lg><b style='color:var(--fg)'>{}</b>",
        esc(title)
    );
    for l in lines {
        let _ = write!(
            o,
            "<span><i style='background:{}'></i>{}</span>",
            l.color,
            esc(l.label)
        );
    }
    let _ = write!(
        o,
        "</div><svg viewBox='0 0 {w} {h}' role=img aria-label='{}'>",
        esc(title)
    );
    for i in 0..=4 {
        let v = ymax * f64::from(i) / 4.0;
        let y = py(v);
        let _ = write!(
            o,
            "<line x1='{ml}' x2='{}' y1='{y:.1}' y2='{y:.1}' stroke='var(--line)'/>\
             <text x='{}' y='{:.1}' text-anchor='end' font-size='11' fill='var(--mut)'>{}</text>",
            w - mr,
            ml - 6.0,
            y + 4.0,
            axis_num(v, unit)
        );
    }
    for i in 0..=4 {
        let x = xmax * f64::from(i) / 4.0;
        let _ = write!(
            o,
            "<text x='{:.1}' y='{}' text-anchor='middle' font-size='11' fill='var(--mut)'>{:.0}s</text>",
            px(x),
            h - 6.0,
            x
        );
    }
    for l in lines {
        if xs.is_empty() {
            continue;
        }
        let mut d = String::new();
        for (i, (x, v)) in xs.iter().zip(&l.values).enumerate() {
            let _ = write!(
                d,
                "{}{:.1},{:.1} ",
                if i == 0 { "M" } else { "L" },
                px(*x),
                py(*v)
            );
        }
        let _ = write!(
            o,
            "<path d='{d}' fill='none' stroke='{}' stroke-width='2' stroke-linejoin='round'/>",
            l.color
        );
    }
    o.push_str("</svg></div>");
    o
}

fn nice(v: f64) -> f64 {
    let mag = 10f64.powf(v.log10().floor());
    let n = v / mag;
    let step = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * mag
}

fn axis_num(v: f64, unit: &str) -> String {
    let n = if v >= 10.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    format!("{n}{unit}")
}

type SeriesSpec<'a> = (&'a str, &'a str, fn(&SeriesPoint) -> f64);

fn series_lines<'a>(pts: &[SeriesPoint], spec: &[SeriesSpec<'a>]) -> Vec<Line<'a>> {
    spec.iter()
        .map(|(label, color, f)| Line {
            label,
            color,
            values: pts.iter().map(f).collect(),
        })
        .collect()
}

/// A self-contained HTML report (inline CSS and SVG; works offline).
pub fn to_html(r: &LoadReport) -> String {
    let s = &r.stats;
    let pts = &s.series;
    let xs: Vec<f64> = pts.iter().map(|p| f64::from(p.t)).collect();
    let mut o = String::new();
    let _ = write!(
        o,
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content='width=device-width,initial-scale=1'>\
         <title>Load test: {}</title><style>{CSS}</style></head><body><main>",
        esc(&r.name)
    );
    let _ = write!(
        o,
        "<h1>{} <span class='{}'>{}</span></h1><div class=mut>{} · <code>{}</code> · {} · {:.1}s · seed {}</div>",
        esc(if r.name.is_empty() {
            &r.collection
        } else {
            &r.name
        }),
        if r.passed { "ok" } else { "bad" },
        if r.passed { "passed" } else { "failed" },
        esc(&r.collection),
        esc(&r.scope_label()),
        esc(&r.hosts.join(", ")),
        r.duration_ms as f64 / 1000.0,
        r.seed
    );
    let l = &s.latency;
    o.push_str("<div class=cards>");
    for (k, v) in [
        ("Requests", s.requests.to_string()),
        ("Requests/s", format!("{:.1}", s.rps_avg)),
        ("p50", fmt_ms(l.p50_ms)),
        ("p95", fmt_ms(l.p95_ms)),
        ("p99", fmt_ms(l.p99_ms)),
        ("Max", fmt_ms(l.max_ms)),
        ("Errors", format!("{:.2}%", s.error_pct)),
        ("Data in", human_bytes(s.bytes_in)),
    ] {
        let _ = write!(
            o,
            "<div class=card><span class=mut>{k}</span><b>{}</b></div>",
            esc(&v)
        );
    }
    o.push_str("</div>");

    if !s.thresholds.is_empty() {
        o.push_str("<h2>Thresholds</h2><table><tr><th>Result<th>Rule<th class=n>Measured<th class=n>Limit</tr>");
        for t in &s.thresholds {
            let _ = write!(
                o,
                "<tr><td class='{}'>{}<td><code>{}</code><td class=n>{}<td class=n>{} {}</tr>",
                if t.passed { "ok" } else { "bad" },
                if t.passed { "pass" } else { "FAIL" },
                esc(&t.expr),
                esc(&value_text(&t.unit, t.value)),
                esc(&t.op),
                esc(&value_text(&t.unit, t.limit))
            );
        }
        o.push_str("</table>");
    }

    o.push_str("<h2>Over time</h2>");
    o.push_str(&chart(
        "Requests per second",
        "",
        &xs,
        &series_lines(
            pts,
            &[
                ("requests/s", "var(--c1)", |p| p.requests as f64),
                ("virtual users", "var(--c2)", |p| f64::from(p.vus)),
            ],
        ),
    ));
    o.push_str(&chart(
        "Latency",
        "ms",
        &xs,
        &series_lines(
            pts,
            &[
                ("p50", "var(--c4)", |p| p.p50_ms),
                ("p95", "var(--c2)", |p| p.p95_ms),
                ("p99", "var(--c3)", |p| p.p99_ms),
            ],
        ),
    ));
    o.push_str(&chart(
        "Error rate",
        "%",
        &xs,
        &series_lines(pts, &[("errors %", "var(--bad)", |p| p.error_pct)]),
    ));

    o.push_str("<h2>Requests</h2><table><tr><th>Request<th class=n>Count<th class=n>Failed<th class=n>p50<th class=n>p95<th class=n>p99<th class=n>Max</tr>");
    for q in &s.per_request {
        let _ = write!(
            o,
            "<tr><td>{} <span class=mut>{}</span><td class=n>{}<td class=n>{}<td class=n>{}<td class=n>{}<td class=n>{}<td class=n>{}</tr>",
            esc(&q.name),
            esc(&q.method),
            q.requests,
            q.failed,
            fmt_ms(q.latency.p50_ms),
            fmt_ms(q.latency.p95_ms),
            fmt_ms(q.latency.p99_ms),
            fmt_ms(q.latency.max_ms)
        );
    }
    o.push_str("</table>");
    let e = &s.errors;
    let _ = write!(
        o,
        "<h2>Errors</h2><p>HTTP ≥ 400: {} · timeouts: {} · connect: {} · assertions: {} · other: {}</p>",
        e.http, e.timeout, e.connect, e.assertion, e.other
    );
    if s.setup_runs > 0 {
        let _ = write!(
            o,
            "<p>Setup steps: {} run, {} failed</p>",
            s.setup_runs, s.setup_failed
        );
    }
    if !s.top_errors.is_empty() {
        o.push_str("<h2>Top errors</h2><table><tr><th class=n>Count<th>Error<th>Example request<th>Example response</tr>");
        for t in &s.top_errors {
            let Some(e) = t.example() else { continue };
            let _ = write!(
                o,
                "<tr><td class=n>{}<td>{}<td>{}<td>{}</tr>",
                t.count,
                esc(&t.key),
                esc(&example_request(e)),
                esc(&example_response(e))
            );
        }
        o.push_str("</table>");
        if s.top_errors.iter().any(|t| !t.examples.is_empty()) {
            o.push_str("<h2>Error examples</h2>");
            for t in &s.top_errors {
                let _ = write!(
                    o,
                    "<details><summary>{} &times; {}</summary>",
                    esc(&t.key),
                    thousands(t.count)
                );
                for (i, e) in t.examples.iter().enumerate() {
                    let _ = write!(
                        o,
                        "<h3>Example {}</h3><pre>{}</pre>",
                        i + 1,
                        esc(&example_detail(e))
                    );
                }
                o.push_str("</details>");
            }
        }
    }
    o.push_str("</main></body></html>");
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::metrics::{LatencySummary, RequestStats};
    use crate::load::threshold::ThresholdResult;

    fn sample() -> LoadReport {
        LoadReport {
            schema: REPORT_SCHEMA,
            name: "Smoke <load>".into(),
            collection: "Shop".into(),
            hosts: vec!["127.0.0.1:80".into()],
            passed: false,
            stats: LiveStats {
                requests: 100,
                series: (0..5)
                    .map(|t| SeriesPoint {
                        t,
                        requests: 20,
                        p95_ms: 10.0 + f64::from(t),
                        ..Default::default()
                    })
                    .collect(),
                per_request: vec![RequestStats {
                    name: "Get <x>".into(),
                    latency: LatencySummary::default(),
                    ..Default::default()
                }],
                thresholds: vec![ThresholdResult {
                    expr: "p95<5ms".into(),
                    unit: "ms".into(),
                    value: 14.0,
                    limit: 5.0,
                    op: "<".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn json_round_trip() {
        let r = sample();
        let back = LoadReport::from_json(&r.to_json()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn html_is_self_contained_and_escaped() {
        let h = to_html(&sample());
        assert!(h.contains("<svg"));
        assert!(!h.contains("<script") && !h.contains("http://") && !h.contains("https://"));
        assert!(h.contains("Smoke &lt;load&gt;") && h.contains("Get &lt;x&gt;"));
        assert!(h.contains("FAIL"));
    }

    #[test]
    fn summary_and_html_name_project_and_environment() {
        let mut r = sample();
        r.project = Some("Shop".into());
        r.environment = Some("staging".into());
        assert!(summary_text(&r).contains("(Shop / staging)"));
        assert!(to_html(&r).contains("<code>Shop / staging</code>"));
        assert_eq!(
            LoadReport::from_json(&r.to_json())
                .unwrap()
                .project
                .as_deref(),
            Some("Shop")
        );
        // A report saved before the field: the collection stands in.
        r.project = None;
        r.environment = None;
        assert_eq!(r.scope_label(), "Shop / no environment");
    }

    #[test]
    fn summary_mentions_verdict() {
        let t = summary_text(&sample());
        assert!(t.contains("FAILED") && t.contains("p95<5ms"));
    }
}
