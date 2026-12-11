//! Validation protocols: requirements (`requirements.toml`) and the `[validation]` table an
//! item carries to say which requirements it verifies (ADR 0041).
//!
//! ```toml
//! # requirements.toml (project root)
//! [[requirement]]
//! id = "REQ-001"
//! text = "Orders table never holds two rows with the same order_id."
//! risk = "high"
//! source = "URS v2 §4.1"
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fs::FsError;

/// File name of the requirements list, at the project root.
pub const REQUIREMENTS_FILE: &str = "requirements.toml";

/// How much harm a failure of a requirement could do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Low impact.
    Low,
    /// Medium impact.
    Medium,
    /// High impact: needs an automated test, not only a manual one.
    High,
}

impl Risk {
    /// The name used in files.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Qualification phase of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Phase {
    /// Installation qualification.
    #[serde(rename = "IQ")]
    Iq,
    /// Operational qualification.
    #[serde(rename = "OQ")]
    Oq,
    /// Performance qualification.
    #[serde(rename = "PQ")]
    Pq,
}

impl Phase {
    /// The name used in files and reports.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Iq => "IQ",
            Self::Oq => "OQ",
            Self::Pq => "PQ",
        }
    }
}

/// One requirement a protocol must verify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    /// Stable id (`REQ-001`); tests cite it in `verifies`.
    pub id: String,
    /// What the system must do, in plain words.
    pub text: String,
    /// Risk of failure.
    pub risk: Risk,
    /// Where it comes from (a URS section, a ticket); free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The `[validation]` table of an item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validation {
    /// Requirement ids this item verifies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifies: Vec<String>,
    /// Risk of the test itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<Risk>,
    /// Qualification phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
    /// The expected result, in plain English.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
}

#[derive(Deserialize)]
struct RequirementsFile {
    #[serde(default)]
    requirement: Vec<Requirement>,
}

/// A requirements file problem with its place.
fn problem(path: &Path, line: usize, msg: &str, hint: &str) -> FsError {
    FsError::Invalid(format!("{}:{line}: {msg}\nhint: {hint}", path.display()))
}

fn line_of_offset(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].matches('\n').count() + 1
}

/// Parse the text of a `requirements.toml`. `path` is only used in error messages.
///
/// Errors carry `file:line` and a fix hint; a duplicate id, an empty id or text, and an id
/// with whitespace are errors.
pub fn parse_requirements(path: &Path, text: &str) -> Result<Vec<Requirement>, FsError> {
    let file: RequirementsFile = toml::from_str(text).map_err(|e| {
        let line = e.span().map_or(1, |s| line_of_offset(text, s.start));
        let m = e.message();
        let hint = if m.contains("missing field") {
            "each [[requirement]] needs id, text and risk"
        } else if m.contains("variant") {
            "risk is one of \"low\", \"medium\", \"high\""
        } else {
            "see docs/file-format.md, section Requirements"
        };
        problem(path, line, &format!("invalid requirements file: {m}"), hint)
    })?;
    let mut seen = std::collections::HashSet::new();
    for r in &file.requirement {
        let needle = format!("\"{}\"", r.id);
        let first = text.find(&needle).map_or(1, |o| line_of_offset(text, o));
        if r.id.trim().is_empty() || r.id.chars().any(char::is_whitespace) {
            return Err(problem(
                path,
                first,
                &format!("requirement id {:?} is empty or has spaces", r.id),
                "use ids like \"REQ-001\"",
            ));
        }
        if r.text.trim().is_empty() {
            return Err(problem(
                path,
                first,
                &format!("requirement {} has no text", r.id),
                "say what the system must do in `text`",
            ));
        }
        if !seen.insert(r.id.as_str()) {
            let second = text
                .match_indices(&needle)
                .nth(1)
                .map_or(1, |(o, _)| line_of_offset(text, o));
            return Err(problem(
                path,
                second,
                &format!("duplicate requirement id {}", r.id),
                "ids must be unique; rename one of them",
            ));
        }
    }
    Ok(file.requirement)
}

/// Read `<project_root>/requirements.toml`; an absent file is an empty list.
pub fn load_requirements(project_root: &Path) -> Result<Vec<Requirement>, FsError> {
    let path = project_root.join(REQUIREMENTS_FILE);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    parse_requirements(&path, &crate::fs::read_text(&path)?)
}

/// Write the requirements list to `<project_root>/requirements.toml`.
pub fn save_requirements(project_root: &Path, reqs: &[Requirement]) -> Result<(), FsError> {
    #[derive(Serialize)]
    struct Out<'a> {
        requirement: &'a [Requirement],
    }
    let path = project_root.join(REQUIREMENTS_FILE);
    let text = toml::to_string_pretty(&Out { requirement: reqs }).map_err(|source| {
        FsError::Serialize {
            what: path.display().to_string(),
            source,
        }
    })?;
    crate::fs::write_text(&path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
[[requirement]]
id = "REQ-001"
text = "No duplicate order ids."
risk = "high"
source = "URS v2"

[[requirement]]
id = "REQ-002"
text = "Totals match."
risk = "low"
"#;

    #[test]
    fn parses_and_round_trips() {
        let p = Path::new("requirements.toml");
        let reqs = parse_requirements(p, OK).unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].risk, Risk::High);
        assert_eq!(reqs[1].source, None);
        let dir = tempfile::tempdir().unwrap();
        save_requirements(dir.path(), &reqs).unwrap();
        assert_eq!(load_requirements(dir.path()).unwrap(), reqs);
    }

    #[test]
    fn absent_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_requirements(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn duplicate_id_reports_second_line() {
        let text =
            format!("{OK}\n[[requirement]]\nid = \"REQ-001\"\ntext = \"x\"\nrisk = \"low\"\n");
        let e = parse_requirements(Path::new("requirements.toml"), &text)
            .unwrap_err()
            .to_string();
        assert!(e.contains("duplicate requirement id REQ-001"), "{e}");
        assert!(e.contains("requirements.toml:14"), "{e}");
        assert!(e.contains("hint:"), "{e}");
    }

    #[test]
    fn bad_risk_and_missing_fields_have_line_and_hint() {
        let e = parse_requirements(
            Path::new("r.toml"),
            "[[requirement]]\nid = \"A\"\ntext = \"t\"\nrisk = \"huge\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("r.toml:4"), "{e}");
        assert!(e.contains("low"), "{e}");
        let e = parse_requirements(Path::new("r.toml"), "[[requirement]]\nid = \"A\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("needs id, text and risk"), "{e}");
    }

    #[test]
    fn empty_or_spaced_id_is_an_error() {
        let e = parse_requirements(
            Path::new("r.toml"),
            "[[requirement]]\nid = \"A B\"\ntext = \"t\"\nrisk = \"low\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("spaces"), "{e}");
    }

    #[test]
    fn validation_table_survives_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"c\"\n").unwrap();
        std::fs::write(dir.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
        let mut r = crate::Request::new("check", "GET", "http://x");
        r.validation = Some(Validation {
            verifies: vec!["REQ-001".into()],
            risk: Some(Risk::High),
            phase: Some(Phase::Oq),
            expected: Some("zero rows".into()),
        });
        let p = dir.path().join("a.req.toml");
        crate::fs::save_request(&p, &r).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            text.contains("[validation]") && text.contains("phase = \"OQ\""),
            "{text}"
        );
        let c = crate::fs::load_collection(dir.path()).unwrap();
        assert_eq!(c.flatten()[0].1.request.validation, r.validation);
    }

    #[test]
    fn manual_item_loads_without_kind_and_keeps_instructions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"c\"\n").unwrap();
        std::fs::write(dir.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
        std::fs::write(
            dir.path().join("05-check.manual.toml"),
            "name = \"Check\"\ninstructions = \"\"\"\n1. Look.\n\"\"\"\n\n[validation]\nverifies = [\"R\"]\nphase = \"PQ\"\n",
        )
        .unwrap();
        let c = crate::fs::load_collection(dir.path()).unwrap();
        let (_, item) = &c.flatten()[0];
        assert_eq!(item.request.kind, crate::RequestKind::Manual);
        assert_eq!(item.path, "05-check.manual.toml");
        assert!(
            item.request
                .instructions
                .as_deref()
                .unwrap()
                .contains("Look")
        );
        // Saving keeps the kind and the table.
        crate::fs::save_request(&dir.path().join(&item.path), &item.request).unwrap();
        let again = crate::fs::load_collection(dir.path()).unwrap();
        assert_eq!(again.flatten()[0].1.request, item.request);
    }
}
