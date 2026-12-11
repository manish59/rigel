//! Validation protocols for agents (ADR 0041): requirements, test cases linked to them,
//! traceability and the compact views of a protocol run and its evidence.
//!
//! Everything here is blocking file work: callers run it on a blocking thread. Nothing is ever
//! deleted (removing a requirement stays a human action), and no text that looks like a
//! credential is written.

use std::path::Path;

use rigel_assure::protocol::{ProtocolRun, StepResult, VerifyReport};
use rigel_assure::trace::{self, TraceStatus};
use rigel_model::validation::{
    Phase, REQUIREMENTS_FILE, Requirement, Risk, Validation, load_requirements, save_requirements,
};
use rigel_workspace::validate::Level;
use serde_json::{Value, json};

use crate::authoring;

/// Requirements listed by one call.
const MAX_REQUIREMENTS: usize = 500;
/// Traceability rows returned by one call.
const MAX_ROWS: usize = 200;
/// Traceability problems returned by one call.
const MAX_PROBLEMS: usize = 100;
/// Deviations returned by `run_protocol`.
const MAX_DEVIATIONS: usize = 20;
/// Manual steps listed by `run_protocol`.
const MAX_PENDING: usize = 50;
/// Entries per list in a verification report.
const MAX_VERIFY: usize = 50;

/// Parse a risk name (`low`, `medium`, `high`, case-insensitive).
pub fn parse_risk(s: &str) -> Result<Risk, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "low" => Ok(Risk::Low),
        "medium" => Ok(Risk::Medium),
        "high" => Ok(Risk::High),
        _ => Err(format!(
            "risk must be one of \"low\", \"medium\", \"high\" (got {s:?})"
        )),
    }
}

/// Parse a phase name (`IQ`, `OQ`, `PQ`, case-insensitive).
pub fn parse_phase(s: &str) -> Result<Phase, String> {
    match s.trim().to_ascii_uppercase().as_str() {
        "IQ" => Ok(Phase::Iq),
        "OQ" => Ok(Phase::Oq),
        "PQ" => Ok(Phase::Pq),
        _ => Err(format!(
            "phase must be one of \"IQ\" (installed/configured), \"OQ\" (works as specified), \
             \"PQ\" (works at real volume); got {s:?}"
        )),
    }
}

/// Refuse text that looks like a credential. The message never quotes the value.
fn clean(what: &str, text: &str) -> Result<(), String> {
    match rigel_secretscan::scan_text(what, text).first() {
        None => Ok(()),
        Some(f) => Err(format!(
            "`{what}` looks like it contains a credential ({} at line {}); nothing was written. \
             Never put secret values in project files: name a {{{{variable}}}} that the \
             environment or vault supplies",
            f.rule, f.line
        )),
    }
}

fn requirement_json(r: &Requirement) -> Value {
    json!({"id": r.id, "text": r.text, "risk": r.risk.as_str(), "source": r.source})
}

fn load(project: &Path) -> Result<Vec<Requirement>, String> {
    load_requirements(project).map_err(|e| e.to_string())
}

/// `list_requirements`: every requirement of the project (capped).
pub fn list_requirements(project: &Path) -> Result<Value, String> {
    let reqs = load(project)?;
    Ok(json!({
        "file": REQUIREMENTS_FILE,
        "total": reqs.len(),
        "truncated": reqs.len() > MAX_REQUIREMENTS,
        "requirements": reqs.iter().take(MAX_REQUIREMENTS).map(requirement_json).collect::<Vec<_>>(),
    }))
}

fn valid_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "requirement id {id:?} must be 1 to 64 letters, digits, `-`, `_` or `.` (e.g. \"REQ-001\")"
        ))
    }
}

/// The next free `REQ-###` id.
fn next_id(reqs: &[Requirement]) -> String {
    let max = reqs
        .iter()
        .filter_map(|r| r.id.strip_prefix("REQ-")?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("REQ-{:03}", max + 1)
}

/// `add_requirement`: append one requirement; the id must be new (omitted: the next `REQ-###`).
pub fn add_requirement(
    project: &Path,
    id: Option<&str>,
    text: &str,
    risk: &str,
    source: Option<&str>,
) -> Result<Value, String> {
    let risk = parse_risk(risk)?;
    if text.trim().is_empty() {
        return Err("`text` must say what the system must do".into());
    }
    clean("text", text)?;
    if let Some(s) = source {
        clean("source", s)?;
    }
    let mut reqs = load(project)?;
    let id = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            valid_id(id)?;
            if reqs.iter().any(|r| r.id == id) {
                return Err(format!(
                    "requirement {id} already exists; use update_requirement to change it"
                ));
            }
            id.to_owned()
        }
        None => next_id(&reqs),
    };
    let r = Requirement {
        id,
        text: text.trim().to_owned(),
        risk,
        source: source
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    reqs.push(r.clone());
    save_requirements(project, &reqs).map_err(|e| e.to_string())?;
    Ok(json!({"added": requirement_json(&r), "total": reqs.len(), "file": REQUIREMENTS_FILE}))
}

/// `update_requirement`: change the text, risk or source of an existing requirement.
pub fn update_requirement(
    project: &Path,
    id: &str,
    text: Option<&str>,
    risk: Option<&str>,
    source: Option<&str>,
) -> Result<Value, String> {
    if text.is_none() && risk.is_none() && source.is_none() {
        return Err("give at least one of `text`, `risk`, `source` to change".into());
    }
    let mut reqs = load(project)?;
    let known: Vec<String> = reqs.iter().map(|r| r.id.clone()).collect();
    let Some(r) = reqs.iter_mut().find(|r| r.id == id) else {
        return Err(format!(
            "no requirement {id}; known ids: {}. Add it with add_requirement",
            if known.is_empty() {
                "none yet".to_owned()
            } else {
                known.join(", ")
            }
        ));
    };
    if let Some(t) = text {
        if t.trim().is_empty() {
            return Err("`text` must not be empty".into());
        }
        clean("text", t)?;
        r.text = t.trim().to_owned();
    }
    if let Some(k) = risk {
        r.risk = parse_risk(k)?;
    }
    if let Some(s) = source {
        clean("source", s)?;
        r.source = Some(s.trim().to_owned()).filter(|s| !s.is_empty());
    }
    let updated = requirement_json(r);
    save_requirements(project, &reqs).map_err(|e| e.to_string())?;
    Ok(json!({"updated": updated, "file": REQUIREMENTS_FILE}))
}

/// What `create_test_case` was given.
#[derive(Debug, Clone, Default)]
pub struct TestCase {
    /// Name of a manual step.
    pub name: Option<String>,
    /// Steps of a manual test (makes it a manual step).
    pub instructions: Option<String>,
    /// An automated item as TOML text.
    pub toml: Option<String>,
    /// An automated item as a JSON object.
    pub item: Option<Value>,
    /// Requirement ids it verifies (at least one).
    pub verifies: Vec<String>,
    /// `IQ`, `OQ` or `PQ`.
    pub phase: String,
    /// What a pass looks like, in plain English.
    pub expected: String,
    /// Risk of the test itself (optional).
    pub risk: Option<String>,
}

/// The file text of a test case and whether it is a manual step.
#[derive(Debug, Clone)]
pub struct BuiltTestCase {
    /// Complete `*.req.toml` / `*.manual.toml` text, `[validation]` table included.
    pub text: String,
    /// True for a `*.manual.toml` step.
    pub manual: bool,
    /// Display name, for the file name.
    pub name: Option<String>,
}

/// Check a test case against the project's requirements and build its file text.
pub fn build_test_case(project: &Path, tc: &TestCase) -> Result<BuiltTestCase, String> {
    if tc.verifies.is_empty() {
        return Err("`validation.verifies` must list at least one requirement id".into());
    }
    let phase = parse_phase(&tc.phase)?;
    if tc.expected.trim().is_empty() {
        return Err("`validation.expected` must say what a pass looks like".into());
    }
    clean("validation.expected", &tc.expected)?;
    let risk = tc.risk.as_deref().map(parse_risk).transpose()?;
    let reqs = load(project)?;
    let unknown: Vec<&str> = tc
        .verifies
        .iter()
        .map(String::as_str)
        .filter(|id| !reqs.iter().any(|r| r.id == *id))
        .collect();
    if !unknown.is_empty() {
        let known: Vec<&str> = reqs.iter().take(30).map(|r| r.id.as_str()).collect();
        return Err(format!(
            "unknown requirement id(s): {}. {} Nothing was written.",
            unknown.join(", "),
            if known.is_empty() {
                "The project has no requirements yet: add them with add_requirement first."
                    .to_owned()
            } else {
                format!(
                    "Known ids: {}. Add a missing one with add_requirement first.",
                    known.join(", ")
                )
            }
        ));
    }
    let validation = Validation {
        verifies: tc.verifies.clone(),
        risk,
        phase: Some(phase),
        expected: Some(tc.expected.trim().to_owned()),
    };
    let table = toml::to_string(&validation).map_err(|e| e.to_string())?;

    let (mut text, manual, name) = if let Some(instr) = &tc.instructions {
        if tc.toml.is_some() || tc.item.is_some() {
            return Err(
                "give `instructions` (a manual step) or `toml`/`item` (an automated test), not both"
                    .into(),
            );
        }
        let name = tc
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or("a manual step needs a `name`")?;
        if instr.trim().is_empty() {
            return Err("`instructions` must list the steps a person follows".into());
        }
        clean("instructions", instr)?;
        clean("name", name)?;
        let mut t = toml::Table::new();
        t.insert("kind".into(), "manual".into());
        t.insert("name".into(), name.into());
        t.insert("instructions".into(), instr.trim_end().into());
        (
            toml::to_string_pretty(&t).map_err(|e| e.to_string())?,
            true,
            Some(name.to_owned()),
        )
    } else {
        let text = authoring::item_text(tc.toml.as_deref(), tc.item.as_ref())?;
        let parsed: toml::Table = text
            .parse()
            .map_err(|e: toml::de::Error| format!("the item is not valid TOML: {}", e.message()))?;
        if parsed.contains_key("validation") {
            return Err(
                "the item already has a [validation] table; give the links only in the \
                 `validation` argument"
                    .into(),
            );
        }
        let manual = parsed.get("kind").and_then(|k| k.as_str()) == Some("manual");
        if manual && let Some(i) = parsed.get("instructions").and_then(|v| v.as_str()) {
            clean("instructions", i)?;
        }
        let name = parsed
            .get("name")
            .and_then(|n| n.as_str())
            .map(str::to_owned);
        (text, manual, name)
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("\n[validation]\n");
    text.push_str(&table);
    Ok(BuiltTestCase { text, manual, name })
}

/// `traceability`: rows and problems of the project, capped.
pub fn trace_view(project: &Path) -> Result<Value, String> {
    let reqs = load(project)?;
    let mut items = Vec::new();
    let mut load_errors = Vec::new();
    for c in rigel_model::project::find_collections(project) {
        match rigel_model::fs::load_collection(&c) {
            Ok(coll) => {
                let prefix = authoring_rel(project, &c);
                items.extend(trace::test_items(&coll, &prefix));
            }
            Err(e) => load_errors.push(authoring::load_error(&e)),
        }
    }
    let t = trace::traceability(&reqs, &items, None);
    let risk_of = |id: &str| {
        reqs.iter()
            .find(|r| r.id == id)
            .map(|r| r.risk.as_str())
            .unwrap_or("")
    };
    let rows: Vec<Value> = t
        .rows
        .iter()
        .take(MAX_ROWS)
        .map(|r| {
            json!({
                "requirement": r.requirement,
                "risk": risk_of(&r.requirement),
                "tests": r.tests,
                "status": r.status.as_str(),
            })
        })
        .collect();
    let problems: Vec<Value> = t
        .problems
        .iter()
        .take(MAX_PROBLEMS)
        .map(|p| {
            json!({
                "level": if matches!(p.level(), Level::Error) { "error" } else { "warning" },
                "requirement": p.requirement,
                "test": p.test,
                "message": p.message,
                "hint": p.hint,
            })
        })
        .collect();
    let covered = t
        .rows
        .iter()
        .filter(|r| r.status != TraceStatus::Untested)
        .count();
    Ok(json!({
        "requirements": reqs.len(),
        "tests": items.len(),
        "covered": covered,
        "clean": t.problems.is_empty() && load_errors.is_empty(),
        "rows": rows,
        "rows_truncated": t.rows.len() > MAX_ROWS,
        "problems": problems,
        "problems_total": t.problems.len(),
        "problems_truncated": t.problems.len() > MAX_PROBLEMS,
        "load_errors": load_errors,
    }))
}

fn authoring_rel(project: &Path, p: &Path) -> String {
    rigel_assure::author::rel(project, p)
}

/// The compact result of a protocol run: verdict, counts, capped deviations and pending
/// manual steps, the evidence folder and its fingerprint (never the whole evidence).
pub fn protocol_view(run: &ProtocolRun, project: &Path, refused: &[String]) -> Value {
    let ev = &run.evidence;
    let count = |r: StepResult| ev.steps.iter().filter(|s| s.result == r).count();
    let pending = ev.pending();
    let verdict = if !ev.ok() || !refused.is_empty() {
        "fail"
    } else if pending > 0 {
        "incomplete"
    } else {
        "pass"
    };
    let pending_steps: Vec<Value> = ev
        .steps
        .iter()
        .filter(|s| s.result == StepResult::Pending)
        .take(MAX_PENDING)
        .map(|s| json!({"path": s.path, "name": s.name, "verifies": s.verifies}))
        .collect();
    json!({
        "verdict": verdict,
        "dry_run": ev.dry_run,
        "dry_run_reason": ev.dry_run_reason,
        "note": if ev.dry_run {
            "DRY RUN: NOT EVIDENCE. Commit the project (clean git tree, no personal overlay) and run again for a record a reviewer can rely on."
        } else {
            "Manual steps are completed by a person (`rigel protocol sign-step` or the Rigel app); pass/fail of the whole protocol is final only then."
        },
        "environment": ev.environment,
        "tester": ev.tester,
        "executed_via": ev.executed_via,
        "commit": ev.commit,
        "steps": {
            "total": ev.steps.len(),
            "pass": count(StepResult::Pass),
            "fail": count(StepResult::Fail),
            "skipped": count(StepResult::Skipped),
            "pending_manual": pending,
        },
        "deviations_total": ev.deviations.len(),
        "deviations": ev.deviations.iter().take(MAX_DEVIATIONS).collect::<Vec<_>>(),
        "pending_manual_steps": pending_steps,
        "policy_refused": refused.iter().take(MAX_DEVIATIONS).collect::<Vec<_>>(),
        "evidence": authoring_rel(project, &run.dir),
        "fingerprint": run.fingerprint,
        "next": "Record the fingerprint outside the folder. Check it later with verify_evidence.",
    })
}

/// The compact result of `verify_evidence`.
pub fn verify_view(report: &VerifyReport, evidence: &str) -> Value {
    let cap = |v: &[String]| v.iter().take(MAX_VERIFY).cloned().collect::<Vec<_>>();
    json!({
        "evidence": evidence,
        "result": if report.ok() { "OK" } else { "MISMATCH" },
        "checked": report.checked,
        "mismatched": cap(&report.mismatched),
        "missing": cap(&report.missing),
        "extra": cap(&report.extra),
        "unsafe_entries": cap(&report.unsafe_entries),
        "errors": cap(&report.errors),
        "fingerprint": report.fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn requirements_round_trip_and_guard_ids() {
        let d = project();
        let a = add_requirement(d.path(), None, "Orders are unique.", "high", None).unwrap();
        assert_eq!(a["added"]["id"], "REQ-001");
        let b = add_requirement(
            d.path(),
            None,
            "Totals reconcile.",
            "Medium",
            Some("URS 4.2"),
        )
        .unwrap();
        assert_eq!(b["added"]["id"], "REQ-002");
        let dup = add_requirement(d.path(), Some("REQ-001"), "x", "low", None).unwrap_err();
        assert!(dup.contains("already exists"), "{dup}");
        assert!(add_requirement(d.path(), Some("REQ 3"), "x", "low", None).is_err());
        assert!(add_requirement(d.path(), None, "x", "severe", None).is_err());
        let u = update_requirement(d.path(), "REQ-002", None, Some("high"), None).unwrap();
        assert_eq!(u["updated"]["risk"], "high");
        assert!(update_requirement(d.path(), "REQ-009", Some("x"), None, None).is_err());
        assert!(update_requirement(d.path(), "REQ-002", None, None, None).is_err());
        let l = list_requirements(d.path()).unwrap();
        assert_eq!(l["total"], 2);
    }

    #[test]
    fn requirement_text_with_a_credential_is_refused() {
        let d = project();
        let e = add_requirement(
            d.path(),
            None,
            "Use key AKIAIOSFODNN7REALKEY to read the bucket.",
            "low",
            None,
        );
        assert!(e.is_err());
        assert!(!d.path().join(REQUIREMENTS_FILE).exists());
    }

    fn tc(verifies: &[&str]) -> TestCase {
        TestCase {
            verifies: verifies.iter().map(|s| s.to_string()).collect(),
            phase: "oq".into(),
            expected: "No duplicates.".into(),
            ..Default::default()
        }
    }

    #[test]
    fn test_case_builds_validation_table_and_refuses_unknown_ids() {
        let d = project();
        add_requirement(d.path(), None, "Unique orders.", "high", None).unwrap();
        let mut a = tc(&["REQ-001"]);
        a.toml = Some("name = \"Dupes\"\nmethod = \"GET\"\nurl = \"{{base_url}}/x\"\n".into());
        let b = build_test_case(d.path(), &a).unwrap();
        assert!(!b.manual);
        let r: rigel_model::Request = toml::from_str(&b.text).unwrap();
        let v = r.validation.unwrap();
        assert_eq!(v.verifies, ["REQ-001"]);
        assert_eq!(v.phase, Some(Phase::Oq));

        let mut m = tc(&["REQ-001"]);
        m.name = Some("Check dashboard".into());
        m.instructions = Some("1. Open it.\n2. Compare.\n".into());
        let b = build_test_case(d.path(), &m).unwrap();
        assert!(b.manual);
        let r: rigel_model::Request = toml::from_str(&b.text).unwrap();
        assert_eq!(r.kind, rigel_model::RequestKind::Manual);
        assert!(r.instructions.unwrap().contains("Compare"));

        let e = build_test_case(d.path(), &tc(&["REQ-404"])).unwrap_err();
        assert!(e.contains("REQ-404") && e.contains("REQ-001"), "{e}");
        let mut both = a.clone();
        both.instructions = Some("x".into());
        assert!(build_test_case(d.path(), &both).is_err());
        let mut own = a.clone();
        own.toml = Some(
            "name = \"x\"\nmethod = \"GET\"\nurl = \"u\"\n[validation]\nverifies = []\n".into(),
        );
        assert!(build_test_case(d.path(), &own).is_err());
        let mut noexp = a;
        noexp.expected = " ".into();
        assert!(build_test_case(d.path(), &noexp).is_err());
    }
}
