//! OpenAPI / Swagger spec tooling: a position-aware model, validation and
//! linting, static documentation generation, and a pure-function backend for
//! the desktop spec editor.
//!
//! The [`model`] and [`validate`]/[`sample`] modules are shared building
//! blocks; spec diffing and test generation build on them.

pub mod contract;
pub mod diag;
pub mod diff;
pub mod docs;
pub mod editor;
pub mod lint;
pub mod model;
pub mod sample;
pub mod source;
pub mod testgen;
pub mod validate;

pub use diag::{Diagnostic, Severity, SpecError, Summary};
pub use lint::{LintConfig, lint, lint_text};
pub use model::{Dialect, Spec};
