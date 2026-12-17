//! GitHub-flavoured markdown reporter (job summaries and PR comments).

use std::fmt::Write as _;

use rigel_engine::{RequestResult, RunSummary};
use rigel_script::TestStatus;

/// Hidden marker the GitHub Action uses to find and update its PR comment.
pub const MARKER: &str = "<!-- rigel-report -->";

/// GitHub rejects step summaries over 1 MiB; stay safely below.
pub const DEFAULT_CAP: usize = 1_000_000;

/// Render the run as markdown, capped at [`DEFAULT_CAP`] bytes.
pub fn markdown(s: &RunSummary) -> String {
    markdown_capped(s, DEFAULT_CAP)
}

/// Render the run as markdown, never exceeding `cap` bytes.
pub fn markdown_capped(s: &RunSummary, cap: usize) -> String {
    let st = &s.stats;
    let ok = s.success();
    let mut out = String::new();
    let _ = writeln!(out, "{MARKER}");
    let _ = writeln!(
        out,
        "## {} Rigel: {}\n",
        if ok { "✅" } else { "❌" },
        cell(&s.collection)
    );
    let _ = writeln!(out, "`{}`\n", s.scope_label().replace('`', "'"));
    out.push_str("| | Executed | Failed |\n|---|---:|---:|\n");
    let _ = writeln!(out, "| Iterations | {} | 0 |", st.iterations);
    let _ = writeln!(
        out,
        "| Requests | {} | {} |",
        st.requests, st.requests_failed
    );
    let _ = writeln!(
        out,
        "| Tests | {} | {} |",
        st.tests_passed + st.tests_failed,
        st.tests_failed
    );
    if st.requests_skipped + st.tests_skipped > 0 {
        let _ = writeln!(
            out,
            "\nSkipped: {} requests, {} tests",
            st.requests_skipped, st.tests_skipped
        );
    }
    let _ = writeln!(out, "\nTotal run duration: {} ms\n", s.duration_ms);

    let failed: Vec<&RequestResult> = s.results.iter().filter(|r| r.failed()).collect();
    if !failed.is_empty() {
        out.push_str("### Failures\n\n");
        for (i, r) in failed.iter().enumerate() {
            let block = failure_block(r);
            // Reserve room for the truncation notice and the timing section.
            if out.len() + block.len() + 400 > cap {
                let _ = writeln!(
                    out,
                    "\n_{} more failing request(s) omitted: report size limit._\n",
                    failed.len() - i
                );
                break;
            }
            out.push_str(&block);
        }
    }

    // Timing table: slowest requests first, bounded in rows.
    let mut timed: Vec<&RequestResult> = s.results.iter().filter(|r| !r.skipped).collect();
    timed.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
    if !timed.is_empty() {
        let head = "### Slowest requests\n\n| Request | Status | Time |\n|---|---:|---:|\n";
        if out.len() + head.len() + 200 < cap {
            out.push_str(head);
            for r in timed.iter().take(10) {
                let row = format!(
                    "| {} | {} | {} ms |\n",
                    cell(&path_of(r)),
                    r.status.map_or("-".to_owned(), |c| c.to_string()),
                    r.time_ms
                );
                if out.len() + row.len() + 100 > cap {
                    break;
                }
                out.push_str(&row);
            }
        }
    }
    hard_cap(out, cap)
}

fn path_of(r: &RequestResult) -> String {
    let mut crumbs = r.folders.clone();
    crumbs.push(r.name.clone());
    let mut p = crumbs.join(" / ");
    if r.iteration > 0 {
        let _ = write!(p, " #{}", r.iteration + 1);
    }
    p
}

fn failure_block(r: &RequestResult) -> String {
    let mut b = String::new();
    let status = r.status.map_or("no response".to_owned(), |c| c.to_string());
    let _ = writeln!(
        b,
        "<details><summary>❌ {} ({} {}, {})</summary>\n",
        html(&path_of(r)),
        html(&r.method),
        html(&r.url),
        status
    );
    if let Some(e) = &r.error {
        let _ = writeln!(b, "- Error: {}", line(e));
    }
    for t in r.tests.iter().filter(|t| t.status == TestStatus::Failed) {
        match &t.error {
            Some(e) => {
                let _ = writeln!(b, "- ✗ **{}**: {}", line(&t.name), line(e));
            }
            None => {
                let _ = writeln!(b, "- ✗ **{}**", line(&t.name));
            }
        }
    }
    b.push_str("\n</details>\n\n");
    b
}

/// Escape for a table cell.
fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// Escape for inline HTML context (summary tag).
fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(['\n', '\r'], " ")
}

/// Single-line, length-bounded, HTML-escaped text.
fn line(s: &str) -> String {
    let flat = html(s);
    if flat.chars().count() > 500 {
        let cut: String = flat.chars().take(500).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

/// Final guard: truncate on a char boundary if still over the cap.
fn hard_cap(mut s: String, cap: usize) -> String {
    if s.len() <= cap {
        return s;
    }
    let note = "\n\n_Report truncated._\n";
    let mut end = cap.saturating_sub(note.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str(note);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_engine::RunStats;
    use rigel_script::TestResult;

    fn result(name: &str, tests: Vec<TestResult>, error: Option<&str>) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: name.into(),
            name: name.into(),
            folders: vec!["Users".into()],
            method: "GET".into(),
            url: "https://x.test/a?b=<1>".into(),
            status: Some(200),
            status_text: "OK".into(),
            time_ms: 42,
            time_us: 0,
            size: 10,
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

    fn t(name: &str, status: TestStatus, err: Option<&str>) -> TestResult {
        TestResult {
            name: name.into(),
            status,
            error: err.map(str::to_owned),
        }
    }

    fn summary(results: Vec<RequestResult>) -> RunSummary {
        let failed = results.iter().filter(|r| r.failed()).count();
        let count = |st: TestStatus| {
            results
                .iter()
                .flat_map(|r| &r.tests)
                .filter(|t| t.status == st)
                .count()
        };
        RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "Demo | API".into(),
            environment: Some("dev".into()),
            stats: RunStats {
                iterations: 1,
                requests: results.len(),
                requests_failed: failed,
                tests_passed: count(TestStatus::Passed),
                tests_failed: count(TestStatus::Failed),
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
    fn passing_snapshot() {
        let s = summary(vec![result(
            "list",
            vec![t("ok", TestStatus::Passed, None)],
            None,
        )]);
        let expected = "<!-- rigel-report -->\n\
## ✅ Rigel: Demo \\| API\n\n\
`Demo | API / dev`\n\n\
| | Executed | Failed |\n|---|---:|---:|\n\
| Iterations | 1 | 0 |\n| Requests | 1 | 0 |\n| Tests | 1 | 0 |\n\n\
Total run duration: 123 ms\n\n\
### Slowest requests\n\n| Request | Status | Time |\n|---|---:|---:|\n\
| Users / list | 200 | 42 ms |\n";
        assert_eq!(markdown(&s), expected);
    }

    #[test]
    fn failure_snapshot() {
        let s = summary(vec![result(
            "create",
            vec![
                t(
                    "status is 201",
                    TestStatus::Failed,
                    Some("expected 200 to equal 201"),
                ),
                t("fine", TestStatus::Passed, None),
            ],
            None,
        )]);
        let md = markdown(&s);
        assert!(md.contains("## ❌ Rigel"));
        assert!(md.contains("### Failures"));
        assert!(md.contains(
            "<summary>❌ Users / create (GET https://x.test/a?b=&lt;1&gt;, 200)</summary>"
        ));
        assert!(md.contains("- ✗ **status is 201**: expected 200 to equal 201"));
        assert!(!md.contains("fine"));
    }

    #[test]
    fn request_error_listed() {
        let mut r = result("down", vec![], Some("connection refused"));
        r.status = None;
        let md = markdown(&summary(vec![r]));
        assert!(md.contains("no response"));
        assert!(md.contains("- Error: connection refused"));
    }

    #[test]
    fn size_cap_holds() {
        let results: Vec<_> = (0..5000)
            .map(|i| {
                result(
                    &format!("req{i}"),
                    vec![t("t", TestStatus::Failed, Some(&"x".repeat(400)))],
                    None,
                )
            })
            .collect();
        let s = summary(results);
        let md = markdown(&s);
        assert!(md.len() <= DEFAULT_CAP, "{}", md.len());
        assert!(md.contains("more failing request(s) omitted"));
        let small = markdown_capped(&s, 2000);
        assert!(small.len() <= 2000);
        assert!(small.starts_with(MARKER));
    }

    #[test]
    fn hard_cap_respects_char_boundary() {
        let out = hard_cap("é".repeat(100), 51);
        assert!(out.len() <= 51);
    }
}
