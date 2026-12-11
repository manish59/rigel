//! The data behind the Requirements screen: load `requirements.toml` and the project's
//! test items, edit the list, and shape traceability into rows. Pure functions and plain
//! file I/O; the view calls the I/O off the UI thread.

use std::collections::HashMap;
use std::path::Path;

use rigel_assure::trace::{TraceProblem, TraceStatus, Traceability};
use rigel_model::validation::{load_requirements, save_requirements};
use rigel_model::{Requirement, Risk};

/// Where a test item lives: its top-level folder (relative to the project) and its path in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Top-level folder below the project root, `/`-separated (empty: the project root).
    pub folder: String,
    /// Item path inside that folder.
    pub path: String,
}

/// Everything the screen shows, loaded in one go.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The requirements, in file order.
    pub reqs: Vec<Requirement>,
    /// Display name and place of each test item, by its project-relative path.
    pub tests: HashMap<String, (String, Place)>,
    /// The traceability matrix and problems (with the results of the latest run, if any).
    pub trace: Traceability,
    /// Earlier protocol runs, newest first.
    pub runs: Vec<super::evidence::PastRun>,
    /// Which run the results in `trace` come from (`None`: no run yet).
    pub run_label: Option<String>,
    /// `requirements.toml` does not load: the message (nothing is editable then).
    pub error: Option<String>,
}

/// Load the requirements and every test item of the project at `root`.
pub fn load(root: &Path) -> Loaded {
    let reqs = match load_requirements(root) {
        Ok(r) => r,
        Err(e) => {
            return Loaded {
                error: Some(e.to_string()),
                ..Loaded::default()
            };
        }
    };
    let mut items = Vec::new();
    let mut tests = HashMap::new();
    for c in rigel_model::project::find_collections(root) {
        let Ok(coll) = rigel_model::fs::load_collection(&c) else {
            continue;
        };
        let folder = c
            .strip_prefix(root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        for item in rigel_assure::trace::test_items(&coll, &folder) {
            let rel = item
                .path
                .strip_prefix(&format!("{folder}/"))
                .unwrap_or(&item.path)
                .to_owned();
            tests.insert(
                item.path.clone(),
                (
                    item.name.clone(),
                    Place {
                        folder: folder.clone(),
                        path: rel,
                    },
                ),
            );
            items.push(item);
        }
    }
    let (runs, latest) = super::evidence::scan(root);
    Loaded {
        trace: rigel_assure::trace::traceability(
            &reqs,
            &items,
            latest.as_ref().map(|l| &l.results),
        ),
        run_label: latest.map(|l| l.label),
        runs,
        reqs,
        tests,
        error: None,
    }
}

/// One requirement with its coverage, as the screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowVm {
    /// The requirement.
    pub req: Requirement,
    /// Coverage.
    pub status: TraceStatus,
    /// Its tests: project-relative path and display name.
    pub tests: Vec<(String, String)>,
}

/// One row per requirement, tests named.
pub fn rows(l: &Loaded) -> Vec<RowVm> {
    l.reqs
        .iter()
        .map(|r| {
            let row = l.trace.rows.iter().find(|t| t.requirement == r.id);
            RowVm {
                req: r.clone(),
                status: row.map_or(TraceStatus::Untested, |t| t.status),
                tests: row
                    .map(|t| {
                        t.tests
                            .iter()
                            .map(|p| {
                                let name =
                                    l.tests.get(p).map_or_else(|| p.clone(), |t| t.0.clone());
                                (p.clone(), name)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// Plain label of a status.
pub fn status_label(s: TraceStatus) -> &'static str {
    match s {
        TraceStatus::Untested => "Untested",
        TraceStatus::NotRun => "Not run",
        TraceStatus::Pass => "Passed",
        TraceStatus::Fail => "Failed",
    }
}

/// Plain label of a risk.
pub fn risk_label(r: Risk) -> &'static str {
    match r {
        Risk::Low => "Low",
        Risk::Medium => "Medium",
        Risk::High => "High",
    }
}

/// Short title of a problem.
pub fn problem_label(p: &TraceProblem) -> &'static str {
    use rigel_assure::trace::TraceProblemKind as K;
    match p.kind {
        K::UnknownRequirement => "Unknown id",
        K::UntestedRequirement => "Untested",
        K::ManualOnlyHighRisk => "Manual only, high risk",
    }
}

/// The next free `REQ-NNN` id.
pub fn next_id(reqs: &[Requirement]) -> String {
    let max = reqs
        .iter()
        .filter_map(|r| r.id.strip_prefix("REQ-")?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("REQ-{:03}", max + 1)
}

/// Check one requirement before it is saved: id without spaces, text given, id unique when new.
pub fn check(reqs: &[Requirement], r: &Requirement, new: bool) -> Result<(), String> {
    if r.id.trim().is_empty() || r.id.chars().any(char::is_whitespace) {
        return Err("The id is empty or has spaces. Use an id like REQ-001.".into());
    }
    if r.text.trim().is_empty() {
        return Err("Say what the system must do.".into());
    }
    if new && reqs.iter().any(|x| x.id == r.id) {
        return Err(format!("{} already exists. Ids must be unique.", r.id));
    }
    Ok(())
}

/// Add `r` to the project's `requirements.toml`.
pub fn add(root: &Path, r: Requirement) -> Result<(), String> {
    let mut reqs = load_requirements(root).map_err(|e| e.to_string())?;
    check(&reqs, &r, true)?;
    reqs.push(r);
    save_requirements(root, &reqs).map_err(|e| e.to_string())
}

/// Replace the requirement with the same id.
pub fn update(root: &Path, r: Requirement) -> Result<(), String> {
    let mut reqs = load_requirements(root).map_err(|e| e.to_string())?;
    check(&reqs, &r, false)?;
    let slot = reqs
        .iter_mut()
        .find(|x| x.id == r.id)
        .ok_or_else(|| format!("{} is no longer in requirements.toml", r.id))?;
    *slot = r;
    save_requirements(root, &reqs).map_err(|e| e.to_string())
}

/// Remove the requirement `id` (tests that cite it will show an unknown id).
pub fn delete(root: &Path, id: &str) -> Result<(), String> {
    let mut reqs = load_requirements(root).map_err(|e| e.to_string())?;
    let before = reqs.len();
    reqs.retain(|x| x.id != id);
    if reqs.len() == before {
        return Err(format!("{id} is no longer in requirements.toml"));
    }
    save_requirements(root, &reqs).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_assure::trace::{TestItem, TraceProblemKind};

    fn trace_of(reqs: &[Requirement], items: &[TestItem]) -> Traceability {
        rigel_assure::trace::traceability(reqs, items, None)
    }
    use rigel_model::{Request, RequestKind, Validation};

    fn req(id: &str, risk: Risk) -> Requirement {
        Requirement {
            id: id.into(),
            text: format!("{id} text"),
            risk,
            source: None,
        }
    }

    #[test]
    fn crud_round_trips_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), req("REQ-001", Risk::High)).unwrap();
        add(dir.path(), req("REQ-002", Risk::Low)).unwrap();
        assert!(add(dir.path(), req("REQ-001", Risk::Low)).is_err());
        let mut r = req("REQ-002", Risk::Medium);
        r.source = Some("URS 4.1".into());
        update(dir.path(), r.clone()).unwrap();
        let got = load_requirements(dir.path()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], r);
        delete(dir.path(), "REQ-001").unwrap();
        assert_eq!(load_requirements(dir.path()).unwrap(), vec![r]);
        assert!(delete(dir.path(), "REQ-001").is_err());
    }

    #[test]
    fn check_rejects_bad_input() {
        let ok = req("REQ-001", Risk::Low);
        assert!(check(&[], &ok, true).is_ok());
        assert!(check(std::slice::from_ref(&ok), &ok, true).is_err());
        assert!(check(std::slice::from_ref(&ok), &ok, false).is_ok());
        assert!(check(&[], &req("A B", Risk::Low), true).is_err());
        let mut blank = ok.clone();
        blank.text = "  ".into();
        assert!(check(&[], &blank, true).is_err());
    }

    #[test]
    fn next_id_follows_the_highest() {
        assert_eq!(next_id(&[]), "REQ-001");
        let reqs = [req("REQ-002", Risk::Low), req("X-9", Risk::Low)];
        assert_eq!(next_id(&reqs), "REQ-003");
    }

    #[test]
    fn view_model_names_tests_and_status() {
        let reqs = vec![req("REQ-001", Risk::High), req("REQ-002", Risk::Low)];
        let mut r = Request::of_kind("Dashboard totals", RequestKind::Manual);
        r.validation = Some(Validation {
            verifies: vec!["REQ-001".into(), "REQ-404".into()],
            ..Validation::default()
        });
        let item = TestItem::from_request("collections/api/a.manual.toml", &r).unwrap();
        let mut l = Loaded {
            trace: trace_of(&reqs, std::slice::from_ref(&item)),
            reqs,
            ..Loaded::default()
        };
        l.tests.insert(
            item.path.clone(),
            (
                item.name.clone(),
                Place {
                    folder: "collections/api".into(),
                    path: "a.manual.toml".into(),
                },
            ),
        );
        let rows = rows(&l);
        assert_eq!(rows[0].status, TraceStatus::NotRun);
        assert_eq!(rows[0].tests[0].1, "Dashboard totals");
        assert_eq!(rows[1].status, TraceStatus::Untested);
        let kinds: Vec<_> = l.trace.problems.iter().map(|p| p.kind).collect();
        assert!(kinds.contains(&TraceProblemKind::UnknownRequirement));
        assert!(kinds.contains(&TraceProblemKind::UntestedRequirement));
        assert!(kinds.contains(&TraceProblemKind::ManualOnlyHighRisk));
    }

    #[test]
    fn load_reads_project_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let coll = root.join("collections").join("api");
        std::fs::create_dir_all(&coll).unwrap();
        std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        std::fs::write(coll.join("rigel.toml"), "name = \"api\"\nformat = 1\n").unwrap();
        add(root, req("REQ-001", Risk::Low)).unwrap();
        let mut r = Request::of_kind("Check", RequestKind::Manual);
        r.validation = Some(Validation {
            verifies: vec!["REQ-001".into()],
            ..Validation::default()
        });
        rigel_model::fs::save_request(&coll.join("check.manual.toml"), &r).unwrap();
        let l = load(root);
        assert_eq!(l.error, None);
        assert_eq!(l.reqs.len(), 1);
        let place = &l.tests["collections/api/check.manual.toml"].1;
        assert_eq!(place.folder, "collections/api");
        assert_eq!(place.path, "check.manual.toml");
        assert_eq!(rows(&l)[0].status, TraceStatus::NotRun);
    }

    #[test]
    fn a_broken_file_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("requirements.toml"), "[[requirement]]\nid=").unwrap();
        let l = load(dir.path());
        assert!(l.error.is_some());
        assert!(add(dir.path(), req("REQ-001", Risk::Low)).is_err());
    }
}
