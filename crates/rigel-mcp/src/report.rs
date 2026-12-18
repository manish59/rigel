//! `render_report` (ADR 0045): an agent renders a PDF report of an evidence folder with the
//! same code as `rigel protocol report`. It only adds a PDF through the folder's change
//! history; it never alters a result.

use std::path::{Path, PathBuf};

use rigel_assure::protocol::{ReportOptions, add_report};
use serde_json::{Value, json};

/// Most Typst warnings returned.
const MAX_WARNINGS: usize = 20;

/// `given` (relative to the project root, or absolute) resolved inside `project`, or an error
/// naming `what`.
fn inside(project: &Path, given: &str, what: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(given);
    let p = if p.is_absolute() { p } else { project.join(p) };
    let p = std::fs::canonicalize(&p).map_err(|_| format!("no {what} at `{given}`"))?;
    let base = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_owned());
    if !p.starts_with(&base) {
        return Err(format!("the {what} must be inside the project"));
    }
    Ok(p)
}

/// An agent's template: a `.typ` file under the project's `reports/` folder, the folder a
/// person reviews and the freeze digest covers. Its folder is where the template may read
/// files from, so a template elsewhere could put any project file into the PDF.
fn template_in_reports(project: &Path, given: &str) -> Result<PathBuf, String> {
    let p = inside(project, given, "template")?;
    let reports = std::fs::canonicalize(project.join("reports")).map_err(|_| {
        "templates live in the project's `reports/` folder; it does not exist".to_owned()
    })?;
    if !p.starts_with(&reports) || p.extension().and_then(|e| e.to_str()) != Some("typ") {
        return Err(format!(
            "the template must be a `.typ` file under `reports/` (got `{given}`)"
        ));
    }
    Ok(p)
}

/// Render the report of the evidence folder `evidence` with `template` (a `.typ` file inside
/// the project, normally `reports/<name>.typ`; `None` for the built-in report) and add it to
/// the folder. Blocking.
pub fn render_report(
    project: &Path,
    evidence: &str,
    template: Option<&str>,
    pdfa: bool,
) -> Result<Value, String> {
    let dir = inside(project, evidence, "evidence folder")?;
    let template = template
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| template_in_reports(project, t))
        .transpose()?;
    let out = add_report(&dir, ReportOptions { template, pdfa })?;
    Ok(json!({
        "evidence": evidence,
        "output": out.output,
        "sha256": out.sha256,
        "template": out.template,
        "template_sha256": out.template_sha256,
        "pdfa": out.pdfa,
        "warnings": out.warnings.iter().take(MAX_WARNINGS).collect::<Vec<_>>(),
        "fingerprint": out.fingerprint,
        "note": "The PDF was added to the evidence folder through its change history; no result changed. The folder's fingerprint changed: record the new one outside the folder and check it with verify_evidence.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// A project with one manual step: the run sends nothing.
    async fn evidence(root: &Path) -> String {
        write(root, "rigel-project.toml", "name = \"P\"\n");
        write(root, "rigel.toml", "name = \"c\"\n");
        write(
            root,
            "requirements.toml",
            "[[requirement]]\nid = \"REQ-1\"\ntext = \"A person checks it.\"\nrisk = \"low\"\n",
        );
        write(
            root,
            "01-check.manual.toml",
            "name = \"Check\"\ninstructions = \"Look.\"\n\n[validation]\nverifies = [\"REQ-1\"]\n",
        );
        let mut o = rigel_assure::protocol::ProtocolOptions::new(root, "Ada");
        o.trust = rigel_engine::Trust::Full;
        o.out = Some(root.join("evidence/run-1"));
        rigel_assure::protocol::run_protocol(o).await.unwrap();
        "evidence/run-1".to_owned()
    }

    #[tokio::test]
    async fn renders_into_the_folder_and_stays_inside_the_project() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let ev = evidence(root).await;
        write(
            root,
            "reports/short.typ",
            "#let ev = json(\"evidence.json\")\n= #ev.protocol\n",
        );
        let other = tempfile::tempdir().unwrap();
        write(other.path(), "x.typ", "= x\n");

        let e = render_report(root, "../elsewhere", None, false).unwrap_err();
        assert!(e.contains("no evidence folder"), "{e}");
        let outside = other.path().join("x.typ");
        let e = render_report(root, &ev, Some(outside.to_str().unwrap()), false).unwrap_err();
        assert!(e.contains("inside the project"), "{e}");

        write(root, "notes.typ", "= notes\n");
        write(root, "reports/data.toml", "x = 1\n");
        for t in ["notes.typ", "requirements.toml", "reports/data.toml"] {
            let e = render_report(root, &ev, Some(t), false).unwrap_err();
            assert!(e.contains("under `reports/`"), "{t}: {e}");
        }

        let v = render_report(root, &ev, None, false).unwrap();
        assert_eq!(v["output"], "report.pdf");
        let v = render_report(root, &ev, Some("reports/short.typ"), true).unwrap();
        assert_eq!(v["output"], "report-short.pdf");
        assert_eq!(v["template"], "reports/short.typ");
        let report = rigel_assure::protocol::verify(&root.join(&ev)).unwrap();
        assert!(report.ok(), "{}", report.to_text());
        assert_eq!(report.reports, 2);
    }
}
