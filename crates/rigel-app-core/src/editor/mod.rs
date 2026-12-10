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

impl Language {
    /// Guess the language of a response body from its first bytes: JSON, XML, HTML or
    /// YAML; anything else is text.
    pub fn sniff(head: &str) -> Language {
        let t = head.trim_start_matches('\u{feff}').trim_start();
        if t.starts_with('{') || t.starts_with('[') {
            return Language::Json;
        }
        if t.starts_with('<') {
            let l: String = t.chars().take(512).collect::<String>().to_ascii_lowercase();
            return if l.starts_with("<!doctype html") || l.contains("<html") {
                Language::Html
            } else {
                Language::Xml
            };
        }
        let mut yaml_lines = 0;
        for line in t.lines().take(20) {
            let l = line.trim_end();
            if l.is_empty() || l.trim_start().starts_with('#') {
                continue;
            }
            let body = l.trim_start().trim_start_matches("- ");
            let key = body.split_once(':').is_some_and(|(k, rest)| {
                !k.is_empty()
                    && !k.contains(' ')
                    && !k.contains('/')
                    && (rest.is_empty() || rest.starts_with(' '))
            });
            if l == "---" || key || l.trim_start().starts_with("- ") {
                yaml_lines += 1;
            } else {
                return Language::Text;
            }
        }
        if yaml_lines >= 2 {
            Language::Yaml
        } else {
            Language::Text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Language;

    #[test]
    fn sniffs_response_languages() {
        assert_eq!(Language::sniff("  {\"a\":1}"), Language::Json);
        assert_eq!(
            Language::sniff("<?xml version=\"1.0\"?><a/>"),
            Language::Xml
        );
        assert_eq!(Language::sniff("<!DOCTYPE html><html>"), Language::Html);
        assert_eq!(
            Language::sniff("openapi: 3.0.0\ninfo:\n  title: x\n"),
            Language::Yaml
        );
        assert_eq!(Language::sniff("hello world\nsecond"), Language::Text);
        assert_eq!(Language::sniff("time: 12:30 today"), Language::Text);
    }
}

/// Indentation used when beautifying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indent {
    /// N spaces (2 or 4; other values use 4).
    Spaces(u8),
    /// Tabs.
    Tab,
}
