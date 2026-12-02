//! Lint output formats: human text, JSON and SARIF 2.1.0.

use std::fmt::Write as _;

use serde_json::{Value, json};

use super::RULES;
use crate::diag::{Diagnostic, Severity, Summary};

fn display_path(spec_path: &str, d: &Diagnostic) -> String {
    if d.file.is_empty() {
        spec_path.to_owned()
    } else {
        join_dir(spec_path, &d.file)
    }
}

fn join_dir(spec_path: &str, file: &str) -> String {
    let norm = spec_path.replace('\\', "/");
    match norm.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{file}"),
        None => file.to_owned(),
    }
}

/// One line per finding (`file:line:col  severity  rule  message`) and a summary.
pub fn render_human(spec_path: &str, diags: &[Diagnostic]) -> String {
    let mut out = String::new();
    for d in diags {
        let _ = writeln!(
            out,
            "{}:{}:{}  {:<7} {:<26} {}",
            display_path(spec_path, d),
            d.line,
            d.column,
            d.severity.as_str(),
            d.rule,
            d.message
        );
    }
    let s = Summary::of(diags);
    if diags.is_empty() {
        let _ = writeln!(out, "{spec_path}: no problems found");
    } else {
        let _ = writeln!(
            out,
            "\n{} problem(s): {} error(s), {} warning(s), {} info, {} hint(s)",
            diags.len(),
            s.errors,
            s.warnings,
            s.infos,
            s.hints
        );
    }
    out
}

/// The `--json` payload: file, summary and diagnostics.
pub fn render_json(spec_path: &str, diags: &[Diagnostic]) -> Value {
    json!({
        "file": spec_path,
        "summary": Summary::of(diags),
        "diagnostics": diags,
    })
}

fn level(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info | Severity::Hint => "note",
    }
}

/// SARIF 2.1.0 for GitHub code scanning. `spec_path` should be repository-relative.
pub fn render_sarif(spec_path: &str, diags: &[Diagnostic]) -> String {
    let rules: Vec<Value> = RULES
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "shortDescription": { "text": r.summary },
                "defaultConfiguration": { "level": level(r.severity) },
            })
        })
        .collect();
    let results: Vec<Value> = diags
        .iter()
        .map(|d| {
            let mut res = json!({
                "ruleId": d.rule,
                "level": level(d.severity),
                "message": { "text": d.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": display_path(spec_path, d).replace('\\', "/") },
                        "region": { "startLine": d.line, "startColumn": d.column },
                    }
                }],
            });
            if let Some(i) = RULES.iter().position(|r| r.id == d.rule) {
                res["ruleIndex"] = json!(i);
            }
            res
        })
        .collect();
    let doc = json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": "rigel-lint",
                "informationUri": "https://github.com/manish59/rigel",
                "rules": rules,
            }},
            "results": results,
        }],
    });
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}
