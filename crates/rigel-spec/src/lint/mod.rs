//! Spec validation and linting: structural checks plus a Spectral-inspired
//! rule set, configurable per rule through `.rigel-lint.toml`.

mod config;
mod example;
mod output;
mod structure;
mod style;

use std::path::Path;

pub use config::{CONFIG_FILE, LintConfig, RuleSetting, discover_config};
pub use output::{render_human, render_json, render_sarif};

use crate::diag::{Diagnostic, Severity};
use crate::model::Spec;
use crate::source::parse_document;

/// Static description of one rule.
#[derive(Debug, Clone, Copy)]
pub struct RuleInfo {
    /// Stable id used in output and configuration.
    pub id: &'static str,
    /// Severity when not overridden.
    pub severity: Severity,
    /// Whether the rule runs by default.
    pub enabled: bool,
    /// What the rule checks.
    pub summary: &'static str,
}

const fn r(id: &'static str, severity: Severity, enabled: bool, summary: &'static str) -> RuleInfo {
    RuleInfo {
        id,
        severity,
        enabled,
        summary,
    }
}

use Severity::{Error as E, Hint as H, Info as I, Warning as W};

/// Every rule, in documentation order.
pub static RULES: &[RuleInfo] = &[
    r(
        "parse-error",
        E,
        true,
        "The document is valid JSON or YAML.",
    ),
    r(
        "spec-version",
        E,
        true,
        "`openapi` (3.x) or `swagger` (2.0) is present and supported.",
    ),
    r(
        "required-field",
        E,
        true,
        "Fields the specification requires are present.",
    ),
    r(
        "invalid-type",
        E,
        true,
        "Fields have the type the specification requires.",
    ),
    r("path-format", E, true, "Paths start with `/`."),
    r(
        "duplicate-path",
        E,
        true,
        "No two paths differ only in their parameter names.",
    ),
    r(
        "unknown-path-item-key",
        W,
        true,
        "Path items contain only known keys.",
    ),
    r(
        "unresolved-ref",
        E,
        true,
        "Every `$ref` resolves (local, or a file inside the spec directory).",
    ),
    r("ref-alias-cycle", E, true, "`$ref` aliases do not loop."),
    r(
        "circular-ref",
        I,
        true,
        "Recursive schemas are reported for awareness.",
    ),
    r(
        "duplicate-operation-id",
        E,
        true,
        "`operationId` values are unique.",
    ),
    r(
        "path-param-undeclared",
        E,
        true,
        "Every `{param}` in a path is declared as a path parameter.",
    ),
    r(
        "path-param-not-in-template",
        E,
        true,
        "Declared path parameters appear in the path template.",
    ),
    r(
        "path-param-required",
        E,
        true,
        "Path parameters are `required: true`.",
    ),
    r(
        "duplicate-parameter",
        E,
        true,
        "A parameter is not declared twice with the same name and location.",
    ),
    r(
        "invalid-parameter-location",
        E,
        true,
        "`in` is a valid parameter location.",
    ),
    r(
        "invalid-response-code",
        E,
        true,
        "Response keys are status codes, `1XX`-`5XX` ranges or `default`.",
    ),
    r(
        "component-name",
        E,
        true,
        "Component names use only `A-Za-z0-9._-`.",
    ),
    r(
        "security-scheme-undefined",
        E,
        true,
        "Security requirements name declared security schemes.",
    ),
    r("duplicate-tag", W, true, "Global tag names are unique."),
    r("operation-summary", W, true, "Operations have a summary."),
    r(
        "operation-description",
        W,
        true,
        "Operations have a description.",
    ),
    r(
        "operation-operationId",
        W,
        true,
        "Operations have an operationId.",
    ),
    r(
        "operation-tags",
        W,
        true,
        "Operations have at least one tag.",
    ),
    r(
        "operation-tag-defined",
        W,
        true,
        "Operation tags are defined in the global `tags`.",
    ),
    r(
        "operation-success-response",
        W,
        true,
        "Operations define a 2xx or 3xx response.",
    ),
    r(
        "parameter-description",
        W,
        true,
        "Parameters have a description.",
    ),
    r(
        "info-description",
        I,
        true,
        "`info.description` is present.",
    ),
    r("info-contact", I, true, "`info.contact` is present."),
    r(
        "servers-not-empty",
        W,
        true,
        "`servers` is not an empty list.",
    ),
    r(
        "unused-component",
        W,
        true,
        "Every component is referenced.",
    ),
    r(
        "example-schema-mismatch",
        W,
        true,
        "Examples validate against their schema.",
    ),
    r(
        "path-case",
        H,
        false,
        "Path segments follow a naming style (option `style`, default kebab).",
    ),
    r(
        "operation-id-case",
        H,
        false,
        "operationIds follow a naming style (option `style`, default camel).",
    ),
];

/// Look up a rule by id.
pub fn rule(id: &str) -> Option<&'static RuleInfo> {
    RULES.iter().find(|r| r.id == id)
}

/// Shared state while running rules.
pub(crate) struct Ctx<'a> {
    pub spec: &'a Spec,
    pub cfg: &'a LintConfig,
    pub out: Vec<Diagnostic>,
}

impl Ctx<'_> {
    /// Report a finding, honouring enable/disable and severity overrides.
    pub fn report(
        &mut self,
        rule_id: &'static str,
        file: &str,
        pointer: &str,
        message: impl Into<String>,
    ) {
        let Some(severity) = self.cfg.effective(rule_id) else {
            return;
        };
        let pos = self
            .spec
            .doc(file)
            .map(|d| d.map.pos_or_ancestor(pointer))
            .unwrap_or_default();
        self.out.push(Diagnostic {
            rule: rule_id.to_owned(),
            severity,
            message: message.into(),
            file: file.to_owned(),
            pointer: pointer.to_owned(),
            line: pos.line.max(1),
            column: pos.column.max(1),
        });
    }

    /// True when the rule would report anything (lets rules skip work).
    pub fn enabled(&self, rule_id: &str) -> bool {
        self.cfg.effective(rule_id).is_some()
    }
}

/// Run every enabled rule over `spec`.
pub fn lint(spec: &Spec, cfg: &LintConfig) -> Vec<Diagnostic> {
    let mut cx = Ctx {
        spec,
        cfg,
        out: Vec::new(),
    };
    structure::run(&mut cx);
    style::run(&mut cx);
    if cx.enabled("example-schema-mismatch") {
        example::run(&mut cx);
    }
    finish(cx.out)
}

/// Sort by location and drop exact duplicates.
fn finish(mut out: Vec<Diagnostic>) -> Vec<Diagnostic> {
    out.sort_by(|a, b| {
        (&a.file, a.line, a.column, &a.rule, &a.message)
            .cmp(&(&b.file, b.line, b.column, &b.rule, &b.message))
    });
    out.dedup_by(|a, b| {
        a.rule == b.rule && a.file == b.file && a.pointer == b.pointer && a.message == b.message
    });
    out
}

/// Parse `text` and lint it; parse failures become a `parse-error` diagnostic.
/// File `$ref`s are followed (confined) only when `base_dir` is given.
pub fn lint_text(text: &str, base_dir: Option<&Path>, cfg: &LintConfig) -> Vec<Diagnostic> {
    match Spec::from_text(text, base_dir) {
        Ok(spec) => lint(&spec, cfg),
        Err(e) => {
            let mut out = Vec::new();
            if let Some(sev) = cfg.effective("parse-error") {
                out.push(Diagnostic {
                    rule: "parse-error".into(),
                    severity: sev,
                    message: e.message,
                    file: String::new(),
                    pointer: String::new(),
                    line: e.pos.line,
                    column: e.pos.column,
                });
            }
            out
        }
    }
}

/// Check `text` parses at all (cheap pre-flight for callers).
pub fn parses(text: &str) -> bool {
    parse_document(text).is_ok()
}
