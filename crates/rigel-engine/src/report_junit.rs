//! JUnit XML reporter, shared by the CLI and the desktop app.

use std::time::Duration;

use quick_junit::{NonSuccessKind, Report, TestCase, TestCaseStatus, TestSuite};
use rigel_script::TestStatus;

use crate::RunSummary;

/// One line per e2e step, for JUnit `system-out` and the terminal.
pub fn step_lines(steps: &[crate::Step]) -> String {
    steps
        .iter()
        .map(|s| {
            format!(
                "+{}ms {} {} {} ({} ms) {}: {}",
                s.at_ms,
                s.kind,
                s.name,
                s.target,
                s.duration_ms,
                if s.ok { "ok" } else { "FAILED" },
                s.outcome
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// JUnit XML: one suite per request execution, one case per test.
pub fn junit(s: &RunSummary) -> anyhow::Result<String> {
    // `rigel: <collection> (<project> / <environment>)`: CI shows which app and values ran.
    let mut report = Report::new(format!("rigel: {} ({})", s.collection, s.scope_label()));
    report.set_time(Duration::from_millis(s.duration_ms));
    for r in &s.results {
        let mut crumbs = r.folders.clone();
        crumbs.push(r.name.clone());
        let mut name = crumbs.join(" / ");
        if r.iteration > 0 {
            name.push_str(&format!(" #{}", r.iteration + 1));
        }
        let mut suite = TestSuite::new(name.clone());
        suite.set_time(Duration::from_millis(r.time_ms));
        if let Some(e) = &r.error {
            let mut status = if r.quarantined {
                TestCaseStatus::skipped()
            } else {
                TestCaseStatus::non_success(NonSuccessKind::Error)
            };
            if !r.quarantined {
                status.set_message(e.clone());
            }
            let mut case = TestCase::new("request", status);
            case.set_classname(name.clone());
            suite.add_test_case(case);
        }
        for t in &r.tests {
            let status = match t.status {
                TestStatus::Passed => TestCaseStatus::success(),
                TestStatus::Skipped => TestCaseStatus::skipped(),
                TestStatus::Failed if r.quarantined => TestCaseStatus::skipped(),
                TestStatus::Failed => {
                    let mut st = TestCaseStatus::non_success(NonSuccessKind::Failure);
                    st.set_message(t.error.clone().unwrap_or_default());
                    st
                }
            };
            let mut case = TestCase::new(t.name.clone(), status);
            case.set_classname(name.clone());
            suite.add_test_case(case);
        }
        if !r.steps.is_empty() {
            suite.system_out = Some(step_lines(&r.steps).into());
        }
        report.add_test_suite(suite);
    }
    Ok(report.to_string()?)
}
