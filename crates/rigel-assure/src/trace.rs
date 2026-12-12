//! Traceability: which requirement is verified by which test, and whether it passed.
//!
//! [`traceability`] is a pure function over the requirements and the items that cite them
//! (ADR 0041). [`project_problems`] loads a project from disk and turns the traceability
//! problems into `rigel validate` problems with `file:line`.

use std::collections::BTreeMap;
use std::path::Path;

use rigel_model::{Collection, Phase, Request, RequestKind, Requirement, Risk};
use rigel_workspace::validate::{Level, Problem, Report};
use serde::Serialize;

/// `rigel validate` code: a test cites a requirement id that does not exist.
pub const UNKNOWN_REQUIREMENT: &str = "unknown-requirement";
/// `rigel validate` code: a requirement no test verifies.
pub const UNTESTED_REQUIREMENT: &str = "untested-requirement";
/// `rigel validate` code: a high-risk requirement checked only by manual steps.
pub const MANUAL_ONLY_HIGH_RISK: &str = "manual-only-high-risk";
/// `rigel validate` code: `requirements.toml` does not load.
pub const REQUIREMENTS_FILE_ERROR: &str = "requirements";

/// A test item that carries a `[validation]` table, reduced to what traceability needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestItem {
    /// Path of the item, relative to the project root, `/`-separated.
    pub path: String,
    /// Display name.
    pub name: String,
    /// True for a manual step (`kind = "manual"`).
    pub manual: bool,
    /// Requirement ids it verifies.
    pub verifies: Vec<String>,
    /// Risk of the test.
    pub risk: Option<Risk>,
    /// Qualification phase.
    pub phase: Option<Phase>,
    /// Expected result in plain English.
    pub expected: Option<String>,
}

impl TestItem {
    /// The test view of an item; `None` when it has no `[validation]` table and is not manual.
    pub fn from_request(path: impl Into<String>, r: &Request) -> Option<Self> {
        let manual = r.kind == RequestKind::Manual;
        if r.validation.is_none() && !manual {
            return None;
        }
        let v = r.validation.clone().unwrap_or_default();
        Some(Self {
            path: path.into(),
            name: r.name.clone(),
            manual,
            verifies: v.verifies,
            risk: v.risk,
            phase: v.phase,
            expected: v.expected,
        })
    }
}

/// Every test item of `c`, with paths prefixed by `prefix` (the collection's folder relative
/// to the project root, or empty).
pub fn test_items(c: &Collection, prefix: &str) -> Vec<TestItem> {
    c.flatten()
        .into_iter()
        .filter_map(|(_, item)| {
            let path = if prefix.is_empty() {
                item.path.clone()
            } else {
                format!("{prefix}/{}", item.path)
            };
            TestItem::from_request(path, &item.request)
        })
        .collect()
}

/// The outcome of one test in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TestResult {
    /// Passed.
    Pass,
    /// Failed.
    Fail,
    /// Not run (a manual step nobody did, or a skipped item).
    Skipped,
}

/// How well a requirement is covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceStatus {
    /// No test verifies it.
    Untested,
    /// Tests exist but there is no (complete) result yet.
    NotRun,
    /// Every test passed.
    Pass,
    /// At least one test failed.
    Fail,
}

impl TraceStatus {
    /// The name used in reports and evidence (`untested`, `not-run`, `pass`, `fail`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Untested => "untested",
            Self::NotRun => "not-run",
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

/// One row of the traceability matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TraceRow {
    /// Requirement id.
    pub requirement: String,
    /// Paths of the tests that verify it, in input order.
    pub tests: Vec<String>,
    /// Coverage status.
    pub status: TraceStatus,
}

/// What kind of traceability problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceProblemKind {
    /// A requirement with no test (warning).
    UntestedRequirement,
    /// A test cites an id that is not in `requirements.toml` (error).
    UnknownRequirement,
    /// A high-risk requirement verified only by manual steps (warning).
    ManualOnlyHighRisk,
}

/// One traceability problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TraceProblem {
    /// Kind.
    pub kind: TraceProblemKind,
    /// The requirement id concerned.
    pub requirement: String,
    /// The test path concerned (unknown id, manual-only); `None` for an untested requirement.
    pub test: Option<String>,
    /// Plain-English message.
    pub message: String,
    /// How to fix it.
    pub hint: String,
}

impl TraceProblem {
    /// Error for an unknown id, warning for the others.
    pub fn level(&self) -> Level {
        match self.kind {
            TraceProblemKind::UnknownRequirement => Level::Error,
            _ => Level::Warning,
        }
    }
}

/// The traceability matrix and its problems.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Traceability {
    /// One row per requirement, in `requirements.toml` order.
    pub rows: Vec<TraceRow>,
    /// Problems, requirements first then tests.
    pub problems: Vec<TraceProblem>,
}

/// Compute the traceability of `requirements` over `items`.
///
/// `results` maps an item path to its outcome in a run; without it the status of a tested
/// requirement is `not-run`. A requirement passes when every test has a `Pass`, fails when
/// any test failed, and is `not-run` otherwise (some test skipped or missing).
pub fn traceability(
    requirements: &[Requirement],
    items: &[TestItem],
    results: Option<&BTreeMap<String, TestResult>>,
) -> Traceability {
    let mut out = Traceability::default();
    let known: std::collections::HashSet<&str> =
        requirements.iter().map(|r| r.id.as_str()).collect();
    for r in requirements {
        let tests: Vec<&TestItem> = items
            .iter()
            .filter(|t| t.verifies.iter().any(|v| v == &r.id))
            .collect();
        let status = status_of(&tests, results);
        if tests.is_empty() {
            out.problems.push(TraceProblem {
                kind: TraceProblemKind::UntestedRequirement,
                requirement: r.id.clone(),
                test: None,
                message: format!("requirement {} has no test", r.id),
                hint: format!(
                    "add `verifies = [\"{}\"]` to a test's [validation] table",
                    r.id
                ),
            });
        } else if r.risk == Risk::High && tests.iter().all(|t| t.manual) {
            out.problems.push(TraceProblem {
                kind: TraceProblemKind::ManualOnlyHighRisk,
                requirement: r.id.clone(),
                test: Some(tests[0].path.clone()),
                message: format!(
                    "high-risk requirement {} is checked only by manual steps",
                    r.id
                ),
                hint: "add an automated test for it, or accept the risk in review".into(),
            });
        }
        out.rows.push(TraceRow {
            requirement: r.id.clone(),
            tests: tests.iter().map(|t| t.path.clone()).collect(),
            status,
        });
    }
    for t in items {
        for id in &t.verifies {
            if !known.contains(id.as_str()) {
                out.problems.push(TraceProblem {
                    kind: TraceProblemKind::UnknownRequirement,
                    requirement: id.clone(),
                    test: Some(t.path.clone()),
                    message: format!("the test cites unknown requirement {id}"),
                    hint: "fix the id, or add it to requirements.toml".into(),
                });
            }
        }
    }
    out
}

fn status_of(tests: &[&TestItem], results: Option<&BTreeMap<String, TestResult>>) -> TraceStatus {
    if tests.is_empty() {
        return TraceStatus::Untested;
    }
    let Some(results) = results else {
        return TraceStatus::NotRun;
    };
    let got: Vec<Option<TestResult>> = tests
        .iter()
        .map(|t| results.get(&t.path).copied())
        .collect();
    if got.contains(&Some(TestResult::Fail)) {
        TraceStatus::Fail
    } else if got.iter().all(|g| *g == Some(TestResult::Pass)) {
        TraceStatus::Pass
    } else {
        TraceStatus::NotRun
    }
}

/// 1-based line of the first occurrence of `"id"` in `text`.
fn line_of_id(text: &str, id: &str) -> Option<usize> {
    let at = text.find(&format!("\"{id}\""))?;
    Some(text[..at].matches('\n').count() + 1)
}

/// Load the project at `root` and return its traceability problems as `rigel validate`
/// problems (file relative to `root`, with a line where known). Empty when `root` has
/// neither `requirements.toml` nor any item with a `[validation]` table.
pub fn project_problems(root: &Path) -> Vec<Problem> {
    let req_path = root.join(rigel_model::validation::REQUIREMENTS_FILE);
    let mut out = Vec::new();
    let requirements = match rigel_model::validation::load_requirements(root) {
        Ok(r) => r,
        Err(e) => {
            let msg = e.to_string();
            let (line, message, hint) = split_error(&msg);
            out.push(Problem {
                level: Level::Error,
                code: REQUIREMENTS_FILE_ERROR,
                file: rigel_model::validation::REQUIREMENTS_FILE.into(),
                line,
                message,
                hint,
            });
            return out;
        }
    };
    let mut items = Vec::new();
    for c in rigel_model::project::find_collections(root) {
        let Ok(coll) = rigel_model::fs::load_collection(&c) else {
            continue;
        };
        let prefix = c
            .strip_prefix(root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        items.extend(test_items(&coll, &prefix));
    }
    let t = traceability(&requirements, &items, None);
    let req_text = std::fs::read_to_string(&req_path).unwrap_or_default();
    for p in &t.problems {
        let (file, line) = match (&p.kind, &p.test) {
            (TraceProblemKind::UntestedRequirement, _) => (
                rigel_model::validation::REQUIREMENTS_FILE.to_owned(),
                line_of_id(&req_text, &p.requirement),
            ),
            (_, Some(test)) => {
                let text = std::fs::read_to_string(root.join(test)).unwrap_or_default();
                (test.clone(), line_of_id(&text, &p.requirement))
            }
            (_, None) => (rigel_model::validation::REQUIREMENTS_FILE.to_owned(), None),
        };
        out.push(Problem {
            level: p.level(),
            code: match p.kind {
                TraceProblemKind::UntestedRequirement => UNTESTED_REQUIREMENT,
                TraceProblemKind::UnknownRequirement => UNKNOWN_REQUIREMENT,
                TraceProblemKind::ManualOnlyHighRisk => MANUAL_ONLY_HIGH_RISK,
            },
            file,
            line,
            message: p.message.clone(),
            hint: p.hint.clone(),
        });
    }
    out
}

/// Add the traceability problems of the project at `path` to a `rigel validate` report.
/// Does nothing unless `path` is a project root (a folder with `rigel-project.toml`).
pub fn extend_report(report: &mut Report, path: &Path) {
    if !path.join(rigel_model::project::PROJECT_FILE).is_file() {
        return;
    }
    report.problems.extend(project_problems(path));
    report
        .problems
        .sort_by(|a, b| (&a.file, a.line, b.level).cmp(&(&b.file, b.line, a.level)));
    report.problems.dedup();
    report.errors = report
        .problems
        .iter()
        .filter(|p| p.level == Level::Error)
        .count();
    report.warnings = report.problems.len() - report.errors;
}

/// Split `path:LINE: message\nhint: text` (a requirements error) into its parts.
fn split_error(msg: &str) -> (Option<usize>, String, String) {
    let (head, hint) = msg.split_once("\nhint: ").unwrap_or((msg, ""));
    // `<path>:<line>: <message>`. The path may hold colons itself (`C:\…` on Windows), so
    // take the first `:<digits>:`, not the first two colons.
    let found = head.match_indices(':').find_map(|(i, _)| {
        let rest = &head[i + 1..];
        let (num, after) = rest.split_once(':')?;
        let line = num.trim().parse::<usize>().ok()?;
        Some((line, after.trim()))
    });
    let (line, message) = match found {
        Some((line, m)) => (Some(line), m.to_owned()),
        None => (None, head.to_owned()),
    };
    (line, message, hint.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::Validation;

    fn req(id: &str, risk: Risk) -> Requirement {
        Requirement {
            id: id.into(),
            text: "t".into(),
            risk,
            source: None,
        }
    }

    fn item(path: &str, manual: bool, ids: &[&str]) -> TestItem {
        TestItem {
            path: path.into(),
            name: path.into(),
            manual,
            verifies: ids.iter().map(|s| (*s).to_owned()).collect(),
            risk: None,
            phase: None,
            expected: None,
        }
    }

    #[test]
    fn statuses_without_results() {
        let reqs = [req("A", Risk::Low), req("B", Risk::Low)];
        let t = traceability(&reqs, &[item("a.req.toml", false, &["A"])], None);
        assert_eq!(t.rows[0].status, TraceStatus::NotRun);
        assert_eq!(t.rows[0].tests, ["a.req.toml"]);
        assert_eq!(t.rows[1].status, TraceStatus::Untested);
        assert_eq!(t.problems.len(), 1);
        assert_eq!(t.problems[0].kind, TraceProblemKind::UntestedRequirement);
        assert_eq!(t.problems[0].level(), Level::Warning);
    }

    #[test]
    fn statuses_with_results() {
        let reqs = [
            req("A", Risk::Low),
            req("B", Risk::Low),
            req("C", Risk::Low),
        ];
        let items = [
            item("1", false, &["A", "B"]),
            item("2", false, &["B"]),
            item("3", true, &["C"]),
        ];
        let mut res = BTreeMap::new();
        res.insert("1".to_owned(), TestResult::Pass);
        res.insert("2".to_owned(), TestResult::Fail);
        res.insert("3".to_owned(), TestResult::Skipped);
        let t = traceability(&reqs, &items, Some(&res));
        assert_eq!(t.rows[0].status, TraceStatus::Pass);
        assert_eq!(t.rows[1].status, TraceStatus::Fail);
        assert_eq!(t.rows[2].status, TraceStatus::NotRun);
        res.remove("1");
        let t = traceability(&reqs, &items, Some(&res));
        assert_eq!(t.rows[0].status, TraceStatus::NotRun);
    }

    #[test]
    fn unknown_id_is_an_error() {
        let t = traceability(
            &[req("A", Risk::Low)],
            &[item("x", false, &["A", "NOPE"])],
            None,
        );
        assert_eq!(t.problems.len(), 1);
        let p = &t.problems[0];
        assert_eq!(p.kind, TraceProblemKind::UnknownRequirement);
        assert_eq!(p.level(), Level::Error);
        assert_eq!(p.test.as_deref(), Some("x"));
    }

    #[test]
    fn high_risk_manual_only_warns() {
        let reqs = [req("H", Risk::High), req("M", Risk::Medium)];
        let items = [item("m1", true, &["H", "M"])];
        let t = traceability(&reqs, &items, None);
        assert_eq!(t.problems.len(), 1);
        assert_eq!(t.problems[0].kind, TraceProblemKind::ManualOnlyHighRisk);
        let items = [item("m1", true, &["H"]), item("a1", false, &["H"])];
        assert!(traceability(&reqs[..1], &items, None).problems.is_empty());
    }

    #[test]
    fn from_request_needs_validation_or_manual() {
        let mut r = Request::new("n", "GET", "u");
        assert!(TestItem::from_request("p", &r).is_none());
        r.validation = Some(Validation {
            verifies: vec!["A".into()],
            ..Default::default()
        });
        let t = TestItem::from_request("p", &r).unwrap();
        assert!(!t.manual && t.verifies == ["A"]);
        let m = Request::of_kind("m", RequestKind::Manual);
        assert!(TestItem::from_request("p", &m).unwrap().manual);
    }

    #[test]
    fn project_problems_have_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("rigel-project.toml"), "name = \"P\"\n").unwrap();
        std::fs::write(
            root.join("requirements.toml"),
            "[[requirement]]\nid = \"R1\"\ntext = \"a\"\nrisk = \"low\"\n\n\
             [[requirement]]\nid = \"R2\"\ntext = \"b\"\nrisk = \"low\"\n",
        )
        .unwrap();
        let c = root.join("collections/api");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("rigel.toml"), "name = \"api\"\n").unwrap();
        std::fs::write(
            c.join("a.req.toml"),
            "name = \"a\"\nmethod = \"GET\"\nurl = \"http://x\"\n\n[validation]\nverifies = [\"R1\", \"R9\"]\n",
        )
        .unwrap();
        std::fs::write(
            c.join("b.manual.toml"),
            "name = \"b\"\ninstructions = \"do it\"\n\n[validation]\nverifies = [\"R1\"]\n",
        )
        .unwrap();
        let p = project_problems(root);
        let unknown = p.iter().find(|p| p.code == UNKNOWN_REQUIREMENT).unwrap();
        assert_eq!(unknown.level, Level::Error);
        assert_eq!(unknown.file, "collections/api/a.req.toml");
        assert_eq!(unknown.line, Some(6));
        let untested = p.iter().find(|p| p.code == UNTESTED_REQUIREMENT).unwrap();
        assert_eq!(untested.file, "requirements.toml");
        assert_eq!(untested.line, Some(7));
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn split_error_reads_the_line_after_a_windows_drive() {
        let (line, msg, hint) =
            split_error("C:\\p\\requirements.toml:4: unknown risk `huge`\nhint: use low");
        assert_eq!(line, Some(4));
        assert_eq!(msg, "unknown risk `huge`");
        assert_eq!(hint, "use low");
        let (line, msg, _) = split_error("/p/requirements.toml:12: bad: value");
        assert_eq!((line, msg.as_str()), (Some(12), "bad: value"));
        assert_eq!(split_error("no line here").0, None);
    }

    #[test]
    fn bad_requirements_file_is_one_error_with_line() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("requirements.toml"),
            "[[requirement]]\nid = \"A\"\ntext = \"t\"\nrisk = \"huge\"\n",
        )
        .unwrap();
        let p = project_problems(dir.path());
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].line, Some(4));
        assert!(!p[0].hint.is_empty());
    }
}
