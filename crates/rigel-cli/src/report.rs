//! Terminal and JUnit reporters.

use std::time::Duration;

use quick_junit::{NonSuccessKind, Report, TestCase, TestCaseStatus, TestSuite};
use rigel_engine::{RequestResult, RunSummary};
use rigel_script::TestStatus;

pub struct CliPrinter {
    pub color: bool,
    pub verbose: bool,
}

impl CliPrinter {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }
    fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn yellow(&self, s: &str) -> String {
        self.paint("33", s)
    }

    pub fn header(&self, collection: &str, environment: Option<&str>) {
        let env = environment
            .map(|e| format!(" · env: {e}"))
            .unwrap_or_default();
        println!(
            "{}{}\n",
            self.bold(&format!("Rigel · {collection}")),
            self.dim(&env)
        );
    }

    pub fn result(&self, r: &RequestResult) {
        let mut crumbs = r.folders.clone();
        crumbs.push(r.name.clone());
        let iter = if r.iteration > 0 {
            format!(" (iteration {})", r.iteration + 1)
        } else {
            String::new()
        };
        let mut notes = String::new();
        if r.attempts > 1 {
            notes.push_str(&format!(" (attempt {})", r.attempts));
        }
        if r.flaky {
            notes.push_str(" flaky: passed after retry");
        }
        if r.quarantined {
            notes.push_str(" quarantined: failure does not fail the run");
        }
        println!(
            "→ {}{}{}",
            crumbs.join(" / "),
            self.dim(&iter),
            self.yellow(&notes)
        );

        if r.skipped {
            println!("  {}", self.yellow("skipped"));
        } else if r.method == "TEST" {
            // A code-first test file: its tests are the content.
        } else {
            let status = match r.status {
                Some(code) => {
                    let s = format!("{code} {}", r.status_text);
                    if code < 400 {
                        self.green(&s)
                    } else {
                        self.red(&s)
                    }
                }
                None => self.red("no response"),
            };
            let meta = self.dim(&format!(", {}, {} ms]", human_size(r.size), r.time_ms));
            println!("  {} {} {}{status}{meta}", r.method, r.url, self.dim("["));
        }
        for t in &r.tests {
            match t.status {
                TestStatus::Passed => println!("  {} {}", self.green("✓"), t.name),
                TestStatus::Skipped => println!("  {} {}", self.yellow("-"), self.dim(&t.name)),
                TestStatus::Failed => {
                    println!("  {} {}", self.red("✗"), t.name);
                    if let Some(e) = &t.error {
                        println!("    {}", self.red(e));
                    }
                }
            }
        }
        if let Some(e) = &r.error {
            println!("  {} {}", self.red("error:"), e);
        }
        for st in &r.steps {
            let line = format!(
                "{} {} {} ({} ms): {}",
                st.kind, st.name, st.target, st.duration_ms, st.outcome
            );
            if st.ok {
                println!("  {} {}", self.dim("·"), self.dim(&line));
            } else {
                println!("  {} {}", self.red("✗"), line);
            }
        }
        if self.verbose {
            for line in &r.console {
                println!(
                    "  {} {}",
                    self.dim(&format!("[{}]", line.level)),
                    line.message
                );
            }
        }
        println!();
    }

    pub fn summary(&self, s: &RunSummary) {
        let st = &s.stats;
        let row = |label: &str, total: usize, failed: usize| {
            let f = if failed > 0 {
                self.red(&format!("{failed:>8}"))
            } else {
                format!("{failed:>8}")
            };
            println!("  {label:<12}{total:>10}{f}");
        };
        println!("  {:<12}{:>10}{:>8}", "", "executed", "failed");
        row("iterations", st.iterations as usize, 0);
        row("requests", st.requests, st.requests_failed);
        row("tests", st.tests_passed + st.tests_failed, st.tests_failed);
        if st.requests_skipped + st.tests_skipped > 0 {
            println!(
                "  {}",
                self.dim(&format!(
                    "skipped: {} requests, {} tests",
                    st.requests_skipped, st.tests_skipped
                ))
            );
        }
        if st.requests_flaky + st.requests_quarantined > 0 {
            println!(
                "  {}",
                self.yellow(&format!(
                    "flaky (passed after retry): {}, quarantined failures: {}",
                    st.requests_flaky, st.requests_quarantined
                ))
            );
        }
        for h in &s.hooks {
            if !h.ok {
                println!(
                    "  {} {:?} hook ({}): {}",
                    self.red("hook failed:"),
                    h.kind,
                    h.scope,
                    h.error.as_deref().unwrap_or("")
                );
            } else if self.verbose {
                println!(
                    "  {}",
                    self.dim(&format!("hook ok: {:?} ({})", h.kind, h.scope))
                );
            }
            if self.verbose {
                for line in &h.console {
                    println!(
                        "  {} {}",
                        self.dim(&format!("[{}]", line.level)),
                        line.message
                    );
                }
            }
        }
        if s.cancelled {
            println!("  {}", self.yellow("run was cancelled"));
        }
        println!("\n  total run duration: {} ms", s.duration_ms);
        println!(
            "  {}",
            self.dim(&format!("seed: {} · run id: {}", s.seed, s.run_id))
        );
        if s.success() {
            println!("  {}", self.green("✓ all passed"));
        } else {
            println!("  {}", self.red("✗ failures"));
        }
    }
}

impl CliPrinter {
    /// Slow and flaky requests found by comparing with the run history.
    pub fn history(&self, rep: &rigel_engine::history::HistoryReport) {
        for s in &rep.slow {
            println!(
                "  {}",
                self.yellow(&format!(
                    "slower than usual: {} took {} ms (median {} ms)",
                    s.path, s.time_ms, s.median_ms
                ))
            );
        }
        for f in &rep.flaky {
            println!(
                "  {}",
                self.yellow(&format!(
                    "flaky: {} needed a retry in {} of {} runs{}",
                    f.path,
                    f.runs_flaky,
                    f.runs,
                    if f.this_run {
                        " (including this one)"
                    } else {
                        ""
                    }
                ))
            );
        }
    }
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

/// One line per e2e step, for JUnit `system-out` and the terminal.
pub fn step_lines(steps: &[rigel_engine::Step]) -> String {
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
    let mut report = Report::new(format!("rigel: {}", s.collection));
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
