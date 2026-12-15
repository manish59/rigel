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

/// A link to a file of the evidence folder, only when the path is a plain
/// `captures/` or `screenshots/` file name; anything else is shown as text.
fn file_link(path: &str) -> String {
    let plain = path
        .split_once('/')
        .filter(|(dir, name)| {
            matches!(*dir, "captures" | "screenshots")
                && !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
        .is_some();
    if plain {
        format!("<a class=\"mono\" href=\"{0}\">{0}</a>", esc(path))
    } else {
        format!("<span class=\"mono\">{}</span>", esc(path))
    }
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
.frozen{border-color:#0a6b2d;color:#0a6b2d}.notfrozen{border-color:#8a5a00;color:#8a5a00;font-size:1rem}\
.pass{color:#0a6b2d;font-weight:700}.fail{color:#b00020;font-weight:700}.wait{color:#8a5a00;font-weight:700}\
code,.mono{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:.9em;word-break:break-all}\
pre{white-space:pre-wrap;margin:.2rem 0}\
@media print{body{margin:0;max-width:none}h2{break-after:avoid}tr{break-inside:avoid}a{color:inherit;text-decoration:none}}";

/// The freeze banner: the tag this commit carries, or that it carries none (with the latest
/// tag and the protocol files changed since it).
fn freeze_banner(h: &mut String, ev: &Evidence) {
    if ev.frozen_tag.is_some() {
        let (ok, line) = ev.freeze_line();
        let class = if ok {
            "banner frozen"
        } else {
            "banner notfrozen"
        };
        let _ = writeln!(h, "<div class=\"{class}\">{}</div>", esc(&line));
        return;
    }
    let _ = write!(
        h,
        "<div class=\"banner notfrozen\">Not frozen: this commit has no freeze tag"
    );
    if let Some(l) = &ev.latest_freeze_tag {
        let _ = write!(h, "<br>Latest freeze tag before it: {}", esc(l));
        if !ev.changed_since_freeze.is_empty() {
            let _ = write!(
                h,
                "<br>Changed since then: {}",
                esc(&ev.changed_since_freeze.join(", "))
            );
        }
    }
    let _ = writeln!(h, "</div>");
}

/// Render the report for `ev`; `evidence_sha` is the SHA-256 of `evidence.json`.
pub(crate) fn render(ev: &Evidence, evidence_sha: &str) -> String {
    let mut h = String::with_capacity(16 * 1024);
    let _ = write!(
        h,
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src 'self'\">\
         <title>Validation evidence: {}</title><style>{CSS}</style></head><body>\n",
        esc(&ev.protocol)
    );
    let _ = writeln!(h, "<h1>Validation evidence: {}</h1>", esc(&ev.protocol));
    if ev.dry_run {
        let _ = writeln!(
            h,
            "<div class=\"banner\">DRY RUN &mdash; NOT EVIDENCE ({})</div>",
            esc(ev
                .dry_run_reason
                .as_deref()
                .unwrap_or("uncommitted changes"))
        );
    }
    freeze_banner(&mut h, ev);
    let passed = ev
        .steps
        .iter()
        .filter(|s| s.result == StepResult::Pass)
        .count();
    let pending = ev.pending();
    let mut parts = Vec::new();
    if !ev.deviations.is_empty() {
        parts.push("<span class=\"fail\">DEVIATIONS FOUND</span>".to_owned());
    }
    if pending > 0 {
        parts.push(format!(
            "<span class=\"wait\">INCOMPLETE: {pending} manual step(s) pending</span>"
        ));
    }
    let untested = ev.untested();
    if !untested.is_empty() {
        parts.push(format!(
            "<span class=\"wait\">INCOMPLETE: requirement(s) not tested by this run: {}</span>",
            esc(&untested.join(", "))
        ));
    }
    if let Some(f) = &ev.scope {
        parts.push(format!(
            "<span class=\"wait\">INCOMPLETE: partial run, only items below {}</span>",
            esc(f)
        ));
    }
    let verdict = if parts.is_empty() {
        "<span class=\"pass\">NO DEVIATIONS</span>".to_owned()
    } else {
        parts.join(" / ")
    };
    h.push_str("<table>\n");
    let row = |h: &mut String, k: &str, v: &str| {
        let _ = writeln!(h, "<tr><td class=\"k\">{}</td><td>{v}</td></tr>", esc(k));
    };
    row(&mut h, "Protocol", &esc(&ev.protocol));
    row(&mut h, "Scope", &esc(&ev.scope_text()));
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
    row(
        &mut h,
        "Personal overlay",
        if ev.personal_overlay {
            "APPLIED (environments/.local)"
        } else {
            "none"
        },
    );
    row(
        &mut h,
        "Policy file",
        &ev.policy_file.as_ref().map_or("none".to_owned(), |p| {
            format!(
                "{} <span class=\"mono\">{}</span>",
                esc(&p.path),
                esc(&p.sha256)
            )
        }),
    );
    row(&mut h, "Tester", &esc(&ev.tester));
    if let Some(via) = &ev.executed_via {
        row(&mut h, "Executed via", &esc(via));
    }
    row(&mut h, "Started (UTC)", &esc(&ev.started));
    row(&mut h, "Ended (UTC)", &esc(&ev.ended));
    row(&mut h, "Rigel version", &esc(&ev.tool_version));
    if let Some(b) = &ev.tool_build {
        row(
            &mut h,
            "Rigel build",
            &format!("<span class=\"mono\">{}</span>", esc(b)),
        );
    }
    if let Some(x) = &ev.executable_sha256 {
        row(
            &mut h,
            "Executable SHA-256",
            &format!("<span class=\"mono\">{}</span>", esc(x)),
        );
    }
    if !ev.targets.is_empty() {
        row(
            &mut h,
            "Targets",
            &ev.targets
                .iter()
                // `host:port (scheme)`: the report holds no URL (nothing to follow).
                .map(|t| {
                    let shown = t
                        .split_once("://")
                        .map_or(t.clone(), |(sc, rest)| format!("{rest} ({sc})"));
                    format!("<span class=\"mono\">{}</span>", esc(&shown))
                })
                .collect::<Vec<_>>()
                .join("<br>"),
        );
    }
    if let Some(x) = &ev.environment_sha256 {
        row(
            &mut h,
            "Environment SHA-256",
            &format!("<span class=\"mono\">{}</span>", esc(x)),
        );
    }
    if ev.os_user.is_some() || ev.host.is_some() {
        row(
            &mut h,
            "OS user @ host",
            &esc(&format!(
                "{}@{}",
                ev.os_user.as_deref().unwrap_or("?"),
                ev.host.as_deref().unwrap_or("?")
            )),
        );
    }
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
                .enumerate()
                .map(|(i, p)| match t.phases.get(i).filter(|ph| !ph.is_empty()) {
                    Some(ph) => format!("[{}] {}", esc(ph), esc(p)),
                    None => esc(p),
                })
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
    // Display IQ, OQ, PQ, then unphased; numbers keep the run order.
    let mut order: Vec<usize> = (0..ev.steps.len()).collect();
    order.sort_by_key(|&i| ev.steps[i].phase.map_or(u8::MAX, |p| p as u8));
    for i in order {
        let s = &ev.steps[i];
        let mut actual = format!("<pre>{}</pre>", esc(&s.actual));
        for c in &s.captures {
            let _ = write!(actual, "<div>{}</div>", file_link(c));
        }
        if let Some(m) = &s.manual {
            let _ = write!(
                actual,
                "<div>Recorded by {} (name as typed; not an electronic signature) at {} (UTC)</div>",
                esc(&m.tester),
                esc(&m.at)
            );
            if let Some(c) = &m.comment {
                let _ = write!(actual, "<div>Comment: {}</div>", esc(c));
            }
            if let Some(p) = &m.screenshot {
                let _ = write!(actual, "<div>Screenshot: {}</div>", file_link(p));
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
    h.push_str("</table>\n");
    if !ev.setup.is_empty() {
        h.push_str(
            "<h2>Setup steps</h2>\n<p>Items without a validation table that ran to prepare \
             the steps (logins, fixtures).</p>\n<table><tr><th>Item</th><th>Status</th>\
             <th>Detail</th></tr>\n",
        );
        for s in &ev.setup {
            let class = match s.status.as_str() {
                "pass" => "pass",
                "fail" => "fail",
                _ => "wait",
            };
            let _ = writeln!(
                h,
                "<tr><td class=\"mono\">{}</td><td class=\"{class}\">{}</td><td><pre>{}</pre></td></tr>",
                esc(&s.path),
                esc(&s.status.to_ascii_uppercase()),
                esc(&s.detail)
            );
        }
        h.push_str("</table>\n");
    }
    h.push_str("<h2>Deviations</h2>\n");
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
         <p>Every file of this folder is listed in <code>SHA256SUMS</code>; \
         <code>rigel protocol verify</code> checks the files and also finds extra ones. The \
         hashes detect accidental or naive changes, not deliberate tampering by someone with \
         write access: record the SHA-256 of <code>SHA256SUMS</code> outside this folder.</p>\n</body></html>\n",
        esc(evidence_sha)
    );
    h
}

#[cfg(test)]
mod tests {
    use super::{esc, file_link};

    #[test]
    fn only_plain_evidence_paths_are_linked() {
        assert!(file_link("captures/01-a.json").contains("href=\"captures/01-a.json\""));
        assert!(file_link("screenshots/01-x.png").contains("<a "));
        for bad in [
            "javascript:alert(1)",
            "captures/../x",
            "captures/a b.json",
            "http://evil/captures/a.json",
            "captures/\"onmouseover=x",
            "other/a.json",
        ] {
            assert!(!file_link(bad).contains("href"), "{bad}");
        }
    }

    #[test]
    fn escapes_markup() {
        assert_eq!(
            esc("<script>\"a\" & 'b'</script>"),
            "&lt;script&gt;&quot;a&quot; &amp; &#39;b&#39;&lt;/script&gt;"
        );
    }
}
