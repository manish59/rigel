//! Text-editing engine: buffer, undo, find/replace, beautify, highlight, folding.
//!
//! Built for 50 MB documents: nothing here does whole-document work per keystroke
//! or per frame. Whole-document actions (beautify, replace-all, JSONPath filter)
//! are explicit and single-undo-step.

#![allow(clippy::collapsible_if)]

pub mod buffer;
pub mod document;
pub mod find;
pub mod fold;
pub mod format;
pub mod highlight;
pub mod history;
pub mod jsonpath;
pub mod selection;

pub use buffer::{Buffer, Position};
pub use document::{Change, Document, LineOp};
pub use find::{FindCursor, FindError, FindOptions, FindQuery, Match, Matcher};
pub use fold::{FoldAnchor, FoldBuilder, FoldIndex, FoldRange, FoldState};
pub use format::FormatError;
pub use highlight::{Highlighter, Token, TokenClass};
pub use history::History;
pub use jsonpath::{JsonPathOutput, filter_document, path_at};
pub use selection::{Movement, Selection, Selections};

/// Language of a document (drives formatting, highlighting and folding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    /// Plain text.
    #[default]
    Text,
    /// JSON (with `{{var}}` placeholders tolerated).
    Json,
    /// XML.
    Xml,
    /// HTML.
    Html,
    /// JavaScript (scripts).
    JavaScript,
    /// GraphQL.
    GraphQl,
    /// Python (scripts).
    Python,
    /// YAML (folds by indentation).
    Yaml,
}

/// Indentation used when beautifying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indent {
    /// N spaces (2 or 4; other values use 4).
    Spaces(u8),
    /// Tabs.
    Tab,
}
