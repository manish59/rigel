//! Error marks for the code editor: where an error sits in the text and the
//! plain message to show on hover. Pure (no gpui) so the mapping is testable.

use rigel_app_core::editor::FormatError;

/// One red mark in the editor: a span on a single line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diag {
    /// 0-based line.
    pub line: usize,
    /// 0-based start column in chars.
    pub col: usize,
    /// Width in chars (at least 1 when drawn).
    pub len: usize,
    /// Message shown on hover and under the editor.
    pub message: String,
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn line_chars(text: &str, line: usize) -> Option<usize> {
    text.split('\n')
        .nth(line)
        .map(|l| l.trim_end_matches('\r').chars().count())
}

/// Clamp a (line, col, len) into the text so the mark always lands on a real
/// character of its line (the last one when the position is past the end).
fn clamp(text: &str, line: usize, col: usize, len: usize, message: String) -> Option<Diag> {
    let n = line_chars(text, line)?;
    let col = col.min(n.saturating_sub(1));
    let len = len.max(1).min(n.saturating_sub(col).max(1));
    Some(Diag {
        line,
        col,
        len,
        message,
    })
}

/// The mark for a positioned formatter/JSON error (1-based line and column).
pub fn from_format_error(text: &str, e: &FormatError) -> Option<Diag> {
    clamp(
        text,
        e.line.saturating_sub(1),
        e.column.saturating_sub(1),
        1,
        capitalize(&e.message),
    )
}

/// (0-based line, 0-based char column) of a char index into `text`.
fn pos_of_char(text: &str, ch: usize) -> (usize, usize) {
    let mut line = 0;
    let mut col = 0;
    for (i, c) in text.chars().enumerate() {
        if i == ch {
            return (line, col);
        }
        if c == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// Length of the word (or one symbol) starting at char `col` of `line`.
fn token_len(text: &str, line: usize, col: usize) -> usize {
    let l = text.split('\n').nth(line).unwrap_or("");
    let rest: Vec<char> = l.chars().skip(col).collect();
    match rest.first() {
        None => 1,
        Some(c) if c.is_alphanumeric() || *c == '_' => rest
            .iter()
            .take_while(|c| c.is_alphanumeric() || **c == '_')
            .count(),
        Some(_) => 1,
    }
}

/// Number after `marker` in `s` (digits only), e.g. `at line 3`.
fn number_after(s: &str, marker: &str) -> Option<usize> {
    let rest = &s[s.find(marker)? + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Where a database error points in the editor text.
///
/// `text` is the whole editor text, `stmt_start` the byte offset where the failed
/// statement begins in it (positions in the message are relative to the statement), and
/// `message` the driver's error text. Understands Postgres (`at character N`), MySQL
/// (`near '...' at line N`) and SQLite (`near "token": syntax error`). `None` when the
/// message carries no position.
pub fn from_sql_error(text: &str, stmt_start: usize, message: &str) -> Option<Diag> {
    if stmt_start > text.len() || !text.is_char_boundary(stmt_start) {
        return None;
    }
    let first = message.lines().next().unwrap_or(message).trim().to_owned();
    let stmt = &text[stmt_start..];
    let base_chars = text[..stmt_start].chars().count();
    if let Some(n) = number_after(message, "at character ").filter(|n| *n > 0) {
        let (line, col) = pos_of_char(text, base_chars + n - 1);
        let len = token_len(text, line, col);
        return clamp(text, line, col, len, first);
    }
    if let Some(n) = number_after(message, " at line ").filter(|n| *n > 0) {
        let (base_line, _) = pos_of_char(text, base_chars);
        let line = base_line + n - 1;
        let l = text.split('\n').nth(line)?;
        let col = l.chars().take_while(|c| c.is_whitespace()).count();
        let len = l.trim().chars().count();
        return clamp(text, line, col, len, first);
    }
    // SQLite: near "FROM": syntax error
    let near = message
        .split("near \"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .filter(|t| !t.is_empty())?;
    let at = stmt.find(near)?;
    let (line, col) = pos_of_char(text, base_chars + stmt[..at].chars().count());
    clamp(text, line, col, near.chars().count(), first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fe(line: usize, column: usize, message: &str) -> FormatError {
        FormatError {
            line,
            column,
            message: message.into(),
        }
    }

    #[test]
    fn json_error_maps_to_one_char() {
        let t = "{\n  \"a\": 1,,\n}";
        let d = from_format_error(t, &fe(2, 10, "unexpected ','")).unwrap();
        assert_eq!((d.line, d.col, d.len), (1, 9, 1));
        assert_eq!(d.message, "Unexpected ','");
    }

    #[test]
    fn json_error_past_line_end_lands_on_last_char() {
        let d = from_format_error("{\"a\":", &fe(1, 99, "x")).unwrap();
        assert_eq!((d.line, d.col, d.len), (0, 4, 1));
        assert!(from_format_error("{}", &fe(9, 1, "x")).is_none());
    }

    #[test]
    fn real_json_errors_map_and_placeholders_are_not_flagged() {
        use crate::panels::request::body::plan::raw_error;
        use rigel_app_core::state::RawLanguage::Json;
        let bad = "{\n  \"a\": 1,,\n}";
        let e = raw_error(Json, bad).unwrap();
        let d = from_format_error(bad, &e).unwrap();
        assert_eq!(d.line, 1);
        assert!(raw_error(Json, "{\"a\": {{n}}, \"b\": \"x{{y}}z\"}").is_none());
        assert!(raw_error(Json, "{\"a\": 1}").is_none());
        assert!(raw_error(Json, "").is_none());
    }

    #[test]
    fn postgres_position_is_relative_to_the_statement() {
        let text = "select 1;\nselect * frm t";
        let start = text.find("select *").unwrap();
        let msg = "syntax error at or near \"frm\" (at character 10) [42601]";
        let d = from_sql_error(text, start, msg).unwrap();
        assert_eq!((d.line, d.col, d.len), (1, 9, 3));
        assert!(d.message.starts_with("syntax error"));
    }

    #[test]
    fn mysql_line_marks_the_whole_line() {
        let text = "select 1\n  from\n  where x ==";
        let msg = "You have an error in your SQL syntax near '==' at line 3";
        let d = from_sql_error(text, 0, msg).unwrap();
        assert_eq!((d.line, d.col, d.len), (2, 2, 10));
    }

    #[test]
    fn sqlite_near_token_is_found_in_the_statement() {
        let text = "select a FROM\nwhere";
        let d = from_sql_error(text, 0, "near \"where\": syntax error").unwrap();
        assert_eq!((d.line, d.col, d.len), (1, 0, 5));
    }

    #[test]
    fn no_position_no_mark_and_bad_offsets_are_safe() {
        assert!(from_sql_error("select 1", 0, "connection refused").is_none());
        assert!(from_sql_error("é", 1, "at character 1").is_none());
        assert!(from_sql_error("select", 99, "at character 1").is_none());
    }
}
