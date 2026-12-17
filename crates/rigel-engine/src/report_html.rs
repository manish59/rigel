//! Self-contained HTML reporter: inline CSS, no external assets, readable
//! without JavaScript (a few lines of inline JS add a failures-only filter).

use std::fmt::Write as _;

use crate::{RequestResult, RunSummary};
use rigel_script::TestStatus;

const CSS: &str = "\
:root{--bg:#fff;--fg:#1b1f24;--mut:#667085;--line:#e4e7ec;--card:#f6f8fa;--ok:#067647;--bad:#b42318;--skip:#8a6d00}\
@media(prefers-color-scheme:dark){:root{--bg:#0d1117;--fg:#e6edf3;--mut:#8b949e;--line:#30363d;--card:#161b22;--ok:#3fb950;--bad:#f85149;--skip:#d29922}}\
*{box-sizing:border-box}body{margin:0;padding:24px 16px;background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,sans-serif}\
main{max-width:1000px;margin:0 auto}h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:28px 0 8px}\
.mut{color:var(--mut)}.ok{color:var(--ok)}.bad{color:var(--bad)}.skip{color:var(--skip)}\
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(130px,1fr));gap:8px;margin:16px 0}\
.card{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:10px 12px}\
.card b{display:block;font-size:20px}\
table{width:100%;border-collapse:collapse}th,td{text-align:left;padding:6px 8px;border-bottom:1px solid var(--line);vertical-align:top}\
td.n,th.n{text-align:right;font-variant-numeric:tabular-nums}code{font-family:ui-monospace,monospace;font-size:12px;word-break:break-all}\
details{border:1px solid var(--line);border-radius:8px;margin:6px 0;background:var(--card)}\
summary{cursor:pointer;padding:8px 12px}details>div{padding:0 12px 10px}\
.fail-msg{white-space:pre-wrap;font-family:ui-monospace,monospace;font-size:12px;margin:2px 0 8px}\
.hide-pass tr.pass,.hide-pass details.pass{display:none}label{cursor:pointer}";

const JS: &str = "document.getElementById('f').addEventListener('change',function(e){\
document.body.classList.toggle('hide-pass',e.target.checked)})";

/// Escape text for HTML element content and attribute values.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn size(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else if b >= 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn full_name(r: &RequestResult) -> String {
    let mut parts: Vec<&str> = r.folders.iter().map(String::as_str).collect();
    parts.push(&r.name);
    parts.join(" / ")
}

fn status_cell(r: &RequestResult) -> String {
    if r.skipped {
        return "<span class=\"skip\">skipped</span>".into();
    }
    match r.status {
        Some(s) => {
            let class = if r.failed() { "bad" } else { "ok" };
            format!(
                "<span class=\"{class}\">{s} {}</span>",
                esc(r.status_text.trim_start_matches(&s.to_string()).trim())
            )
        }
        None => "<span class=\"bad\">error</span>".into(),
    }
}

fn row(out: &mut String, r: &RequestResult) {
    let class = if r.failed() { "fail" } else { "pass" };
    let _ = writeln!(
        out,
        "<tr class=\"{class}\"><td>{}</td><td><code>{}</code></td><td>{}</td><td class=\"n\">{} ms</td><td class=\"n\">{}</td></tr>",
        esc(&full_name(r)),
        esc(&r.method),
        status_cell(r),
        r.time_ms,
        size(r.size)
    );
}

fn failure(out: &mut String, r: &RequestResult) {
    let _ = writeln!(
        out,
        "<details open class=\"fail\"><summary><b class=\"bad\">{}</b> <code>{} {}</code></summary><div>",
        esc(&full_name(r)),
        esc(&r.method),
        esc(&r.url)
    );
    if let Some(e) = &r.error {
        let _ = writeln!(out, "<div class=\"fail-msg bad\">{}</div>", esc(e));
    }
    for t in r.tests.iter().filter(|t| t.status == TestStatus::Failed) {
        let _ = writeln!(out, "<div><b>{}</b></div>", esc(&t.name));
        if let Some(e) = &t.error {
            let _ = writeln!(out, "<div class=\"fail-msg\">{}</div>", esc(e));
        }
    }
    out.push_str("</div></details>\n");
}

/// A browser screenshot step as an inline image (files up to 2 MB), or a path note.
fn screenshot_img(st: &crate::Step) -> Option<String> {
    use base64::Engine as _;
    let path = st.artifact.as_deref().filter(|p| p.ends_with(".png"))?;
    match std::fs::read(path) {
        Ok(b) if b.len() <= 2 * 1024 * 1024 => Some(format!(
            "<img alt=\"screenshot\" style=\"max-width:480px;border:1px solid #888\" src=\"data:image/png;base64,{}\">",
            base64::engine::general_purpose::STANDARD.encode(b)
        )),
        _ => Some(format!(
            "<span class=\"mut\">screenshot: <code>{}</code></span>",
            esc(path)
        )),
    }
}

/// The e2e timeline: per request (and hook), the database, message, mail, probe, storage, log,
/// trace and browser steps.
fn timeline(out: &mut String, s: &RunSummary) {
    let with: Vec<&RequestResult> = s.results.iter().filter(|r| !r.steps.is_empty()).collect();
    let hooks: Vec<_> = s.hooks.iter().filter(|h| !h.steps.is_empty()).collect();
    if with.is_empty() && hooks.is_empty() {
        return;
    }
    out.push_str("<h2>End-to-end timeline</h2>\n");
    let table = |out: &mut String, title: &str, class: &str, steps: &[crate::Step]| {
        let _ = writeln!(
            out,
            "<details open class=\"{class}\"><summary><b>{}</b> <span class=\"mut\">{} step(s)</span></summary><div>",
            esc(title),
            steps.len()
        );
        out.push_str("<table><tr><th class=\"n\">At</th><th>Step</th><th>Target</th><th class=\"n\">Took</th><th>Outcome</th></tr>\n");
        for st in steps {
            let _ = writeln!(
                out,
                "<tr><td class=\"n\">+{} ms</td><td><code>{} {}</code></td><td><code>{}</code></td><td class=\"n\">{} ms</td><td class=\"{}\">{}</td></tr>",
                st.at_ms,
                esc(&st.kind),
                esc(&st.name),
                esc(&st.target),
                st.duration_ms,
                if st.ok { "ok" } else { "bad" },
                esc(&st.outcome)
            );
            if let Some(shot) = screenshot_img(st) {
                let _ = writeln!(out, "<tr><td></td><td colspan=\"4\">{shot}</td></tr>");
            }
        }
        out.push_str("</table></div></details>\n");
    };
    for h in hooks {
        table(
            out,
            &format!("{:?} hook ({})", h.kind, h.scope),
            if h.ok { "pass" } else { "fail" },
            &h.steps,
        );
    }
    for r in with {
        table(
            out,
            &full_name(r),
            if r.failed() { "fail" } else { "pass" },
            &r.steps,
        );
    }
}

/// Render the run as one self-contained HTML document.
pub fn html(s: &RunSummary) -> String {
    let st = &s.stats;
    let ok = s.success();
    let mut out = String::with_capacity(4096 + s.results.len() * 256);
    let _ = write!(
        out,
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Rigel report: {name}</title><style>{CSS}</style></head><body><main>\n",
        name = esc(&s.collection)
    );
    let _ = writeln!(
        out,
        "<h1><span class=\"{}\">{}</span> {}</h1>",
        if ok { "ok" } else { "bad" },
        if ok { "Passed" } else { "Failed" },
        esc(&s.collection)
    );
    // `<project> / <environment>`: which app and which values the run used (ADR 0030).
    let _ = writeln!(
        out,
        "<div class=\"mut\" id=\"scope\"><code>{}</code> &middot; {} ms total</div>",
        esc(&s.scope_label()),
        s.duration_ms
    );
    let card = |label: &str, value: String, class: &str| {
        format!(
            "<div class=\"card\"><span class=\"mut\">{label}</span><b class=\"{class}\">{value}</b></div>"
        )
    };
    out.push_str("<div class=\"cards\">");
    out.push_str(&card("Iterations", st.iterations.to_string(), ""));
    out.push_str(&card("Requests", st.requests.to_string(), ""));
    out.push_str(&card(
        "Requests failed",
        st.requests_failed.to_string(),
        if st.requests_failed > 0 { "bad" } else { "ok" },
    ));
    out.push_str(&card("Tests passed", st.tests_passed.to_string(), "ok"));
    out.push_str(&card(
        "Tests failed",
        st.tests_failed.to_string(),
        if st.tests_failed > 0 { "bad" } else { "ok" },
    ));
    if st.requests_skipped + st.tests_skipped > 0 {
        out.push_str(&card(
            "Skipped",
            format!("{} req / {} tests", st.requests_skipped, st.tests_skipped),
            "skip",
        ));
    }
    out.push_str("</div>\n");

    // "What this tests": the plain-English summary of the collection (no AI).
    if !s.plain_summary.is_empty() {
        out.push_str("<details id=\"what\" open><summary><b>What this tests</b></summary><pre>");
        for line in &s.plain_summary {
            out.push_str(&esc(line));
            out.push('\n');
        }
        out.push_str("</pre></details>\n");
    }

    let failed: Vec<&RequestResult> = s.results.iter().filter(|r| r.failed()).collect();
    if !failed.is_empty() {
        out.push_str("<h2>Failures</h2>\n");
        for r in &failed {
            failure(&mut out, r);
        }
    }

    // Slowest requests.
    let mut timed: Vec<&RequestResult> = s.results.iter().filter(|r| !r.skipped).collect();
    timed.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
    if !timed.is_empty() {
        out.push_str("<h2>Slowest requests</h2>\n<table><tr><th>Request</th><th>Status</th><th class=\"n\">Time</th></tr>\n");
        for r in timed.iter().take(5) {
            let _ = writeln!(
                out,
                "<tr><td>{}</td><td>{}</td><td class=\"n\">{} ms</td></tr>",
                esc(&full_name(r)),
                status_cell(r),
                r.time_ms
            );
        }
        out.push_str("</table>\n");
    }

    out.push_str(
        "<h2>Requests</h2>\n<label><input type=\"checkbox\" id=\"f\"> Show failures only</label>\n",
    );
    let mut iterations: Vec<u32> = s.results.iter().map(|r| r.iteration).collect();
    iterations.sort_unstable();
    iterations.dedup();
    let grouped = iterations.len() > 1;
    for it in iterations {
        let rows: Vec<&RequestResult> = s.results.iter().filter(|r| r.iteration == it).collect();
        if grouped {
            let bad = rows.iter().filter(|r| r.failed()).count();
            let _ = writeln!(
                out,
                "<details open class=\"{}\"><summary><b>Iteration {}</b> <span class=\"mut\">{} request(s), {} failed</span></summary><div>",
                if bad > 0 { "fail" } else { "pass" },
                it + 1,
                rows.len(),
                bad
            );
        }
        out.push_str("<table><tr><th>Request</th><th>Method</th><th>Status</th><th class=\"n\">Time</th><th class=\"n\">Size</th></tr>\n");
        for r in rows {
            row(&mut out, r);
        }
        out.push_str("</table>\n");
        if grouped {
            out.push_str("</div></details>\n");
        }
    }
    timeline(&mut out, s);
    let _ = writeln!(out, "<script>{JS}</script></main></body></html>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunStats;
    use rigel_script::TestResult;

    fn result(
        name: &str,
        iteration: u32,
        tests: Vec<TestResult>,
        error: Option<&str>,
    ) -> RequestResult {
        RequestResult {
            iteration,
            path: name.into(),
            name: name.into(),
            folders: vec!["Users".into()],
            method: "GET".into(),
            url: "https://x.test/a?b=<1>".into(),
            status: Some(200),
            status_text: "OK".into(),
            time_ms: 42,
            time_us: 0,
            size: 2048,
            tests,
            console: vec![],
            error: error.map(str::to_owned),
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

    fn summary(results: Vec<RequestResult>) -> RunSummary {
        let failed = results.iter().filter(|r| r.failed()).count();
        RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "Demo <b>API</b>".into(),
            environment: Some("dev\"x".into()),
            stats: RunStats {
                iterations: 1,
                requests: results.len(),
                requests_failed: failed,
                ..Default::default()
            },
            results,
            duration_ms: 123,
            variables: Default::default(),
            seed: 0,
            run_id: String::new(),
            hooks: vec![],
            cancelled: false,
        }
    }

    #[test]
    fn passing_run() {
        let h = html(&summary(vec![result("List", 0, vec![], None)]));
        assert!(h.starts_with("<!doctype html>"));
        assert!(h.contains("<span class=\"ok\">Passed</span>"));
        assert!(h.contains("<td>Users / List</td>"));
        assert!(h.contains("2.0 KB"));
        assert!(h.contains("prefers-color-scheme:dark"));
        assert!(!h.contains("Failures"));
        assert!(!h.contains("http://") || !h.contains("src="));
    }

    #[test]
    fn failure_is_expandable_with_messages() {
        let t = TestResult {
            name: "status is 200".into(),
            status: TestStatus::Failed,
            error: Some("expected 500 to equal 200".into()),
        };
        let h = html(&summary(vec![result("Get", 0, vec![t], None)]));
        assert!(h.contains("<h2>Failures</h2>"));
        assert!(h.contains("<details open class=\"fail\">"));
        assert!(h.contains("expected 500 to equal 200"));
        assert!(h.contains("<span class=\"bad\">Failed</span>"));
    }

    #[test]
    fn hostile_names_are_escaped() {
        let evil = "<script>alert(1)</script>\"'&";
        let mut r = result(evil, 0, vec![], Some("<img src=x onerror=alert(1)>"));
        r.url = "javascript:\"><svg>".into();
        let h = html(&summary(vec![r]));
        assert!(!h.contains("<script>alert"));
        assert!(!h.contains("<img src=x"));
        assert!(!h.contains("<svg>"));
        assert!(!h.contains("<b>API</b>"));
        assert!(h.contains("&lt;script&gt;alert(1)&lt;/script&gt;&quot;&#39;&amp;"));
        assert!(h.contains("Demo &lt;b&gt;API&lt;/b&gt;"));
        assert!(h.contains("dev&quot;x"));
        // The only <script> is our own.
        assert_eq!(h.matches("<script").count(), 1);
    }

    #[test]
    fn header_names_project_and_environment_and_shows_the_plain_summary() {
        let mut s = summary(vec![result("List", 0, vec![], None)]);
        s.project = Some("Shop".into());
        s.environment = Some("staging".into());
        s.plain_summary = vec!["1. List: GET {{base_url}}/users".into(), "   ✓ <ok>".into()];
        let h = html(&s);
        assert!(h.contains("<code>Shop / staging</code>"), "{h}");
        assert!(h.contains("What this tests"));
        assert!(h.contains("1. List: GET {{base_url}}/users"));
        assert!(h.contains("✓ &lt;ok&gt;"));
        // Without a project or environment: the collection and "no environment".
        s.project = None;
        s.environment = None;
        s.plain_summary.clear();
        let h = html(&s);
        assert!(h.contains("Demo &lt;b&gt;API&lt;/b&gt; / no environment"));
        assert!(!h.contains("What this tests"));
    }

    #[test]
    fn iterations_are_grouped() {
        let h = html(&summary(vec![
            result("A", 0, vec![], None),
            result("A", 1, vec![], Some("boom")),
        ]));
        assert!(h.contains("Iteration 1"));
        assert!(h.contains("Iteration 2"));
        assert!(h.contains("1 request(s), 1 failed"));
    }

    #[test]
    fn slowest_sorted() {
        let mut slow = result("Slow", 0, vec![], None);
        slow.time_ms = 900;
        let h = html(&summary(vec![result("Fast", 0, vec![], None), slow]));
        let s = h.split("Slowest requests").nth(1).unwrap();
        assert!(s.find("Slow").unwrap() < s.find("Fast").unwrap());
    }
}
