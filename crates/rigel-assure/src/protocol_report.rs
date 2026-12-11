//! `report.html` of an evidence folder: self-contained (inline CSS, no external assets),
//! print-friendly, every value HTML-escaped.

use std::fmt::Write as _;

use crate::protocol::{Evidence, StepResult};

/// HTML-escape `s` for text and attribute values.
pub(crate) fn esc(s: &str) -> String {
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

fn result_word(r: StepResult) -> &'static str {
    match r {
        StepResult::Pass => "PASS",
        StepResult::Fail => "FAIL",
        StepResult::Skipped => "SKIPPED",
        StepResult::Pending => "PENDING",
    }
}

fn result_class(r: StepResult) -> &'static str {
    match r {
        StepResult::Pass => "pass",
        StepResult::Fail => "fail",
        StepResult::Skipped | StepResult::Pending => "wait",
    }
}

const CSS: &str = "body{font:14px/1.45 -apple-system,Segoe UI,Helvetica,Arial,sans-serif;color:#111;margin:2rem auto;max-width:1100px;padding:0 1rem}\
h1{font-size:1.6rem;margin:0 0 .25rem}h2{font-size:1.15rem;margin:2rem 0 .5rem;border-bottom:1px solid #999;padding-bottom:.2rem}\
table{border-collapse:collapse;width:100%}th,td{border:1px solid #bbb;padding:.3rem .5rem;text-align:left;vertical-align:top}\
th{background:#eee}td.k{width:11rem;font-weight:600;background:#f6f6f6}\
.banner{border:3px solid #b00020;color:#b00020;font-weight:700;font-size:1.2rem;padding:.6rem 1rem;margin:1rem 0;text-align:center}\
.pass{color:#0a6b2d;font-weight:700}.fail{color:#b00020;font-weight:700}.wait{color:#8a5a00;font-weight:700}\
code,.mono{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:.9em;word-break:break-all}\
pre{white-space:pre-wrap;margin:.2rem 0}\
@media print{body{margin:0;max-width:none}h2{break-after:avoid}tr{break-inside:avoid}a{color:inherit;text-decoration:none}}";

/// Render the report for `ev`; `evidence_sha` is the SHA-256 of `evidence.json`.
pub(crate) fn render(ev: &Evidence, evidence_sha: &str) -> String {
    let mut h = String::with_capacity(16 * 1024);
    let _ = write!(
        h,
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Validation evidence: {}</title><style>{CSS}</style></head><body>\n",
        esc(&ev.protocol)
    );
    let _ = writeln!(h, "<h1>Validation evidence: {}</h1>", esc(&ev.protocol));
    if ev.dry_run {
        h.push_str(
            "<div class=\"banner\">DRY RUN &mdash; NOT EVIDENCE (uncommitted changes)</div>\n",
        );
    }
    let passed = ev
        .steps
        .iter()
        .filter(|s| s.result == StepResult::Pass)
        .count();
    let pending = ev
        .steps
        .iter()
        .filter(|s| s.result == StepResult::Pending)
        .count();
    let verdict = if !ev.deviations.is_empty() {
        "<span class=\"fail\">DEVIATIONS FOUND</span>"
    } else if pending > 0 {
        "<span class=\"wait\">INCOMPLETE: manual steps pending</span>"
    } else {
        "<span class=\"pass\">NO DEVIATIONS</span>"
    };
    h.push_str("<table>\n");
    let row = |h: &mut String, k: &str, v: &str| {
        let _ = writeln!(h, "<tr><td class=\"k\">{}</td><td>{v}</td></tr>", esc(k));
    };
    row(&mut h, "Protocol", &esc(&ev.protocol));
    row(
        &mut h,
        "Commit",
        &ev.commit
            .as_deref()
            .map_or("none (not a git repository)".to_owned(), |c| {
                format!("<span class=\"mono\">{}</span>", esc(c))
            }),
    );
    row(
        &mut h,
        "Working tree",
        if ev.clean_tree {
            "clean"
        } else {
            "NOT clean (or no git)"
        },
    );
    row(
        &mut h,
        "Environment",
        &esc(ev.environment.as_deref().unwrap_or("(none)")),
    );
    row(&mut h, "Tester", &esc(&ev.tester));
    row(&mut h, "Started (UTC)", &esc(&ev.started));
    row(&mut h, "Ended (UTC)", &esc(&ev.ended));
    row(&mut h, "Rigel version", &esc(&ev.tool_version));
    row(
        &mut h,
        "Result",
        &format!(
            "{verdict}: {passed} of {} steps passed, {} deviation(s), {pending} pending",
            ev.steps.len(),
            ev.deviations.len()
        ),
    );
    h.push_str("</table>\n");

    h.push_str(
        "<h2>Traceability matrix</h2>\n<table><tr><th>Requirement</th><th>Text</th><th>Risk</th>\
         <th>Tests</th><th>Status</th></tr>\n",
    );
    for t in &ev.traceability {
        let req = ev.requirements.iter().find(|r| r.id == t.requirement);
        let class = match t.status.as_str() {
            "pass" => "pass",
            "fail" => "fail",
            _ => "wait",
        };
        let _ = writeln!(
            h,
            "<tr><td class=\"mono\">{}</td><td>{}</td><td>{}</td><td class=\"mono\">{}</td>\
             <td class=\"{class}\">{}</td></tr>",
            esc(&t.requirement),
            esc(req.map_or("", |r| r.text.as_str())),
            esc(req.map_or("", |r| r.risk.as_str())),
            t.tests
                .iter()
                .map(|p| esc(p))
                .collect::<Vec<_>>()
                .join("<br>"),
            esc(&t.status.to_ascii_uppercase())
        );
    }
    h.push_str("</table>\n");

    h.push_str(
        "<h2>Steps</h2>\n<table><tr><th>#</th><th>Step</th><th>Kind</th><th>Phase</th>\
         <th>Verifies</th><th>Expected</th><th>Result</th><th>Actual</th></tr>\n",
    );
    for (i, s) in ev.steps.iter().enumerate() {
        let mut actual = format!("<pre>{}</pre>", esc(&s.actual));
        for c in &s.captures {
            let _ = write!(
                actual,
                "<div><a class=\"mono\" href=\"{0}\">{0}</a></div>",
                esc(c)
            );
        }
        if let Some(m) = &s.manual {
            let _ = write!(
                actual,
                "<div>Signed by {} at {} (UTC)</div>",
                esc(&m.tester),
                esc(&m.at)
            );
            if let Some(c) = &m.comment {
                let _ = write!(actual, "<div>Comment: {}</div>", esc(c));
            }
            if let Some(p) = &m.screenshot {
                let _ = write!(
                    actual,
                    "<div>Screenshot: <a class=\"mono\" href=\"{0}\">{0}</a></div>",
                    esc(p)
                );
            }
        }
        let mut expected = esc(s.expected.as_deref().unwrap_or(""));
        if let Some(ins) = &s.instructions {
            let _ = write!(expected, "<pre>{}</pre>", esc(ins));
        }
        let _ = writeln!(
            h,
            "<tr><td>{}</td><td>{}<br><span class=\"mono\">{}</span></td><td>{}</td><td>{}</td>\
             <td class=\"mono\">{}</td><td>{expected}</td><td class=\"{}\">{}</td><td>{actual}</td></tr>",
            i + 1,
            esc(&s.name),
            esc(&s.path),
            esc(&s.kind),
            esc(s.phase.map_or("", |p| p.as_str())),
            esc(&s.verifies.join(", ")),
            result_class(s.result),
            result_word(s.result),
        );
    }
    h.push_str("</table>\n<h2>Deviations</h2>\n");
    if ev.deviations.is_empty() {
        h.push_str("<p>None.</p>\n");
    } else {
        h.push_str("<table><tr><th>Step</th><th>Kind</th><th>Detail</th></tr>\n");
        for d in &ev.deviations {
            let _ = writeln!(
                h,
                "<tr><td class=\"mono\">{}</td><td>{}</td><td><pre>{}</pre></td></tr>",
                esc(&d.step),
                esc(&d.kind),
                esc(&d.detail)
            );
        }
        h.push_str("</table>\n");
    }
    let _ = write!(
        h,
        "<h2>Manifest</h2>\n<p>SHA-256 of <code>evidence.json</code>: <span class=\"mono\">{}</span></p>\n\
         <p>Every file of this folder is listed in <code>SHA256SUMS</code> (check with \
         <code>rigel protocol verify</code> or <code>sha256sum -c SHA256SUMS</code>).</p>\n</body></html>\n",
        esc(evidence_sha)
    );
    h
}

#[cfg(test)]
mod tests {
    use super::esc;

    #[test]
    fn escapes_markup() {
        assert_eq!(
            esc("<script>\"a\" & 'b'</script>"),
            "&lt;script&gt;&quot;a&quot; &amp; &#39;b&#39;&lt;/script&gt;"
        );
    }
}
