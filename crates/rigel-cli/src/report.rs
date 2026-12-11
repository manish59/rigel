//! Terminal and JUnit reporters.

use rigel_engine::{RequestResult, RunSummary};
use rigel_script::TestStatus;

/// The header line of a CLI run (see [`CliPrinter::header`]).
fn header_line(
    p: &CliPrinter,
    collection: &str,
    dir: &std::path::Path,
    environment: Option<&str>,
) -> String {
    let scope = rigel_engine::scope::label(&rigel_engine::scope::project_name(dir), environment);
    format!(
        "{}{}",
        p.bold(&format!("Rigel · {collection}")),
        p.dim(&format!(" · {scope}"))
    )
}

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

    /// `Rigel · <collection> · <project> / <environment>` (`dir`: the collection folder).
    pub fn header(&self, collection: &str, dir: &std::path::Path, environment: Option<&str>) {
        println!("{}\n", header_line(self, collection, dir, environment));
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
            let why = if r.status_text.is_empty() {
                "skipped"
            } else {
                r.status_text.as_str()
            };
            println!("  {}", self.yellow(why));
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
            if st.ok || caught_refusal(st, r.failed()) {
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
        self.summary_with(s, true);
    }

    /// Like [`Self::summary`]; `baseline_ok` false (a `--against-baseline`
    /// difference) makes the run end as failing even when every test passed.
    pub fn summary_with(&self, s: &RunSummary, baseline_ok: bool) {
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
            self.dim(&format!(
                "{} · seed: {} · run id: {}",
                s.scope_label(),
                s.seed,
                s.run_id
            ))
        );
        match verdict(s.success(), baseline_ok) {
            (true, line) => println!("  {}", self.green(line)),
            (false, line) => println!("  {}", self.red(line)),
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

/// The run's last line: whether it passed, and the text.
fn verdict(success: bool, baseline_ok: bool) -> (bool, &'static str) {
    match (success, baseline_ok) {
        (true, true) => (true, "✓ all passed"),
        (true, false) => (false, "✗ differs from baseline"),
        (false, _) => (false, "✗ failures"),
    }
}

/// A step refused by a safety guard (read-only connection, untrusted
/// workspace) that the script caught: the request neither errored nor failed
/// a test, so the refusal was expected and is not a failure.
fn caught_refusal(st: &rigel_engine::steps::Step, request_failed: bool) -> bool {
    !request_failed && st.outcome.contains("refused")
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

pub use rigel_engine::report_junit::junit;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_difference_is_a_failing_verdict() {
        assert_eq!(verdict(true, true), (true, "✓ all passed"));
        assert_eq!(verdict(true, false), (false, "✗ differs from baseline"));
        assert_eq!(verdict(false, false), (false, "✗ failures"));
    }

    fn step(outcome: &str) -> rigel_engine::steps::Step {
        rigel_engine::steps::Step {
            kind: "db".into(),
            name: "exec".into(),
            target: "main".into(),
            at_ms: 0,
            duration_ms: 1,
            ok: false,
            outcome: outcome.into(),
            artifact: None,
        }
    }

    #[test]
    fn caught_refusals_are_neutral() {
        let refused = step("refused: write; this connection is read-only");
        assert!(caught_refusal(&refused, false));
        assert!(!caught_refusal(&step("syntax error"), false));
        // Uncaught: the script failed, so the refusal stays red.
        assert!(!caught_refusal(&refused, true));
    }
}
