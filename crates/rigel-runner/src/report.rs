//! Run reports uploaded as artifacts: JSON, JUnit XML and a small standalone HTML page.

use rigel_engine::RunSummary;
use rigel_script::TestStatus;

/// Escape text for XML and HTML.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            // Control characters are illegal in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\t' | '\r') => {}
            c => o.push(c),
        }
    }
    o
}

/// JUnit XML: one test case per test, plus one per request that errored without tests.
pub fn junit(s: &RunSummary) -> String {
    let mut cases = String::new();
    let (mut total, mut failures) = (0, 0);
    for r in &s.results {
        let class = esc(&r.path);
        if r.tests.is_empty() {
            total += 1;
            if r.skipped {
                cases.push_str(&format!(
                    "<testcase classname=\"{class}\" name=\"{}\"><skipped/></testcase>\n",
                    esc(&r.name)
                ));
            } else if let Some(e) = &r.error {
                failures += 1;
                cases.push_str(&format!(
                    "<testcase classname=\"{class}\" name=\"{}\"><failure message=\"{}\"/></testcase>\n",
                    esc(&r.name),
                    esc(e)
                ));
            } else {
                cases.push_str(&format!(
                    "<testcase classname=\"{class}\" name=\"{}\"/>\n",
                    esc(&r.name)
                ));
            }
        }
        for t in &r.tests {
            total += 1;
            let head = format!(
                "<testcase classname=\"{class}\" name=\"{}\" time=\"{:.3}\"",
                esc(&t.name),
                r.time_ms as f64 / 1000.0
            );
            match t.status {
                TestStatus::Passed => cases.push_str(&format!("{head}/>\n")),
                TestStatus::Skipped => cases.push_str(&format!("{head}><skipped/></testcase>\n")),
                TestStatus::Failed => {
                    failures += 1;
                    cases.push_str(&format!(
                        "{head}><failure message=\"{}\"/></testcase>\n",
                        esc(t.error.as_deref().unwrap_or("failed"))
                    ));
                }
            }
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n<testsuite name=\"{}\" tests=\"{total}\" failures=\"{failures}\" time=\"{:.3}\">\n{cases}</testsuite>\n</testsuites>\n",
        esc(&s.collection),
        s.duration_ms as f64 / 1000.0
    )
}

/// A self-contained HTML summary (no scripts, no external assets).
pub fn html(s: &RunSummary) -> String {
    let mut rows = String::new();
    for r in &s.results {
        let status = r.status.map_or_else(|| "-".to_string(), |c| c.to_string());
        let verdict = if r.skipped {
            "skipped"
        } else if r.failed() {
            "failed"
        } else {
            "passed"
        };
        rows.push_str(&format!(
            "<tr class=\"{verdict}\"><td>{}</td><td>{}</td><td>{}</td><td>{status}</td><td>{} ms</td><td>{}</td></tr>\n",
            esc(&r.path),
            esc(&r.method),
            esc(&r.url),
            r.time_ms,
            esc(r.error.as_deref().unwrap_or(verdict))
        ));
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{t}</title>\
<style>body{{font:14px system-ui;margin:2rem}}table{{border-collapse:collapse}}td,th{{border:1px solid #ccc;padding:4px 8px}}.failed{{background:#fdd}}.skipped{{color:#888}}</style></head>\
<body><h1>{t}</h1><p>{} requests, {} failed; {} tests passed, {} failed; {} ms</p>\
<table><tr><th>Request</th><th>Method</th><th>URL</th><th>Status</th><th>Time</th><th>Result</th></tr>\n{rows}</table></body></html>\n",
        s.stats.requests,
        s.stats.requests_failed,
        s.stats.tests_passed,
        s.stats.tests_failed,
        s.duration_ms,
        t = esc(&s.collection),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup_and_drops_control_chars() {
        assert_eq!(
            esc("<a href=\"x\">&'\u{1}</a>"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
        );
    }
}
