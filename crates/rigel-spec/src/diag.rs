//! Diagnostics shared by validation, linting and the editor backend.

use serde::Serialize;

/// How serious a finding is. Ordered from most to least severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The spec is invalid or will misbehave.
    Error,
    /// Likely a mistake or a governance violation.
    Warning,
    /// Worth knowing.
    Info,
    /// A stylistic suggestion.
    Hint,
}

impl Severity {
    /// Lower-case name (`error`, `warning`, `info`, `hint`).
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        }
    }

    /// Parse `error`, `warn`/`warning`, `info` or `hint`.
    pub fn parse(s: &str) -> Option<Severity> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Severity::Error),
            "warn" | "warning" => Some(Severity::Warning),
            "info" => Some(Severity::Info),
            "hint" => Some(Severity::Hint),
            _ => None,
        }
    }
}

/// One finding, located by JSON pointer and by line/column in the source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Rule id, e.g. `operation-summary`.
    pub rule: String,
    /// Severity after configuration was applied.
    pub severity: Severity,
    /// Human-readable message.
    pub message: String,
    /// Source file relative to the spec's directory; empty for the main document.
    pub file: String,
    /// JSON pointer of the offending node.
    pub pointer: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column (characters).
    pub column: u32,
}

/// Counts of diagnostics per severity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// Number of errors.
    pub errors: usize,
    /// Number of warnings.
    pub warnings: usize,
    /// Number of infos.
    pub infos: usize,
    /// Number of hints.
    pub hints: usize,
}

impl Summary {
    /// Count `diags` by severity.
    pub fn of(diags: &[Diagnostic]) -> Summary {
        let mut s = Summary::default();
        for d in diags {
            match d.severity {
                Severity::Error => s.errors += 1,
                Severity::Warning => s.warnings += 1,
                Severity::Info => s.infos += 1,
                Severity::Hint => s.hints += 1,
            }
        }
        s
    }
}

/// Failures that stop a spec operation altogether (as opposed to diagnostics).
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// A file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file involved.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The input is not a usable spec or configuration.
    #[error("{0}")]
    Invalid(String),
}
