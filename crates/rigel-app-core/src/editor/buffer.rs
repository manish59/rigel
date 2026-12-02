//! Rope-backed text buffer with byte/char/line conversions and grapheme-aware motion.
//!
//! Positions are **char offsets** (Unicode scalar values) unless a method name says
//! `byte`. Line breaks are `\n` and `\r\n` only. The line index is the rope's own
//! per-node line counts: built in O(n) with the rope and updated incrementally
//! (O(log n)) per edit.

use ropey::{Rope, RopeSlice};
use std::borrow::Cow;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// A line/column position (both 0-based; column counted in chars).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Position {
    /// 0-based line.
    pub line: usize,
    /// 0-based column in chars.
    pub col: usize,
}

/// Rope-backed text with cheap conversions. Cloning is O(1) (structural sharing).
#[derive(Debug, Clone, Default)]
pub struct Buffer {
    rope: Rope,
    rev: u64,
}

impl Buffer {
    /// Empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from text; builds the line index in the same O(n) pass.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            rev: 0,
        }
    }

    /// Wrap an existing rope.
    pub fn from_rope(rope: Rope) -> Self {
        Self { rope, rev: 0 }
    }

    /// Borrow the underlying rope.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// O(1) snapshot of the current text.
    pub fn snapshot(&self) -> Rope {
        self.rope.clone()
    }

    /// Replace the entire content with a rope.
    pub fn set_rope(&mut self, rope: Rope) {
        self.rev += 1;
        self.rope = rope;
    }

    /// Monotonic revision, bumped by every mutation.
    pub fn revision(&self) -> u64 {
        self.rev
    }

    /// Round a byte offset down to a char boundary.
    pub fn floor_boundary(&self, b: usize) -> usize {
        self.char_to_byte(self.byte_to_char(b))
    }

    /// Length in bytes.
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Length in chars.
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Number of lines (a trailing newline yields a final empty line).
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// True when the buffer holds no text.
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    /// Insert text at a char offset (raw; no undo bookkeeping).
    pub fn insert(&mut self, at: usize, text: &str) {
        self.rev += 1;
        self.rope.insert(at.min(self.rope.len_chars()), text);
    }

    /// Remove a char range (raw; no undo bookkeeping).
    pub fn remove(&mut self, range: Range<usize>) {
        let n = self.rope.len_chars();
        let (s, e) = (range.start.min(n), range.end.min(n));
        if s < e {
            self.rev += 1;
            self.rope.remove(s..e);
        }
    }

    /// Char offset -> byte offset.
    pub fn char_to_byte(&self, c: usize) -> usize {
        self.rope.char_to_byte(c.min(self.rope.len_chars()))
    }

    /// Byte offset -> char offset (rounds down inside a char).
    pub fn byte_to_char(&self, b: usize) -> usize {
        self.rope.byte_to_char(b.min(self.rope.len_bytes()))
    }

    /// Char offset -> line.
    pub fn char_to_line(&self, c: usize) -> usize {
        self.rope.char_to_line(c.min(self.rope.len_chars()))
    }

    /// Char offset of the first char of `line` (clamped to the last line).
    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line.min(self.len_lines() - 1))
    }

    /// Char offset of the end of `line`, before its line break.
    pub fn line_end(&self, line: usize) -> usize {
        let line = line.min(self.len_lines() - 1);
        self.line_start(line) + self.line_len_chars(line)
    }

    /// Length of `line` in chars, excluding the line break.
    pub fn line_len_chars(&self, line: usize) -> usize {
        let l = self.rope.line(line.min(self.len_lines() - 1));
        trim_eol(l).len_chars()
    }

    /// Text of `line` without its line break (borrowed when it sits in one chunk).
    pub fn line_text(&self, line: usize) -> Cow<'_, str> {
        let l = self.rope.line(line.min(self.len_lines() - 1));
        slice_cow(trim_eol(l))
    }

    /// Byte offset of the start of `line`.
    pub fn line_start_byte(&self, line: usize) -> usize {
        self.rope.line_to_byte(line.min(self.len_lines() - 1))
    }

    /// Char offset -> line/column.
    pub fn position(&self, c: usize) -> Position {
        let c = c.min(self.len_chars());
        let line = self.rope.char_to_line(c);
        Position {
            line,
            col: c - self.rope.line_to_char(line),
        }
    }

    /// Line/column -> char offset (column clamped to the line length).
    pub fn offset(&self, p: Position) -> usize {
        let line = p.line.min(self.len_lines() - 1);
        self.line_start(line) + p.col.min(self.line_len_chars(line))
    }

    /// Copy a char range into a `String`.
    pub fn slice_string(&self, range: Range<usize>) -> String {
        let n = self.len_chars();
        let (s, e) = (range.start.min(n), range.end.min(n));
        if s >= e {
            return String::new();
        }
        self.rope.slice(s..e).to_string()
    }

    /// Whole document as a `String` (explicit whole-document actions only).
    pub fn to_text(&self) -> String {
        self.rope.to_string()
    }

    /// Copy a byte range into a `String` (range must lie on char boundaries).
    pub fn byte_slice_string(&self, range: Range<usize>) -> String {
        self.rope.byte_slice(range).to_string()
    }

    /// Char at an offset.
    pub fn char_at(&self, c: usize) -> Option<char> {
        self.rope.get_char(c)
    }

    // ---- motion -------------------------------------------------------

    /// Offset after the grapheme cluster starting at `c`.
    pub fn next_grapheme(&self, c: usize) -> usize {
        let n = self.len_chars();
        if c >= n {
            return n;
        }
        let s = self.slice_string(c..(c + 64).min(n));
        match s.graphemes(true).next() {
            Some(g) => c + g.chars().count(),
            None => c,
        }
    }

    /// Offset of the start of the grapheme cluster before `c`.
    pub fn prev_grapheme(&self, c: usize) -> usize {
        if c == 0 {
            return 0;
        }
        let s = self.slice_string(c.saturating_sub(64)..c);
        match s.graphemes(true).next_back() {
            Some(g) => c - g.chars().count(),
            None => c - 1,
        }
    }

    /// Start of the next word (skips the rest of the current word, then spaces).
    pub fn next_word(&self, c: usize) -> usize {
        let n = self.len_chars();
        let mut i = c;
        let Some(first) = self.char_at(i) else {
            return n;
        };
        let class = char_class(first);
        if class != CharClass::Space {
            while i < n && self.char_at(i).map(char_class) == Some(class) {
                i += 1;
            }
        }
        while i < n && self.char_at(i).map(char_class) == Some(CharClass::Space) {
            i += 1;
        }
        i
    }

    /// Start of the previous word.
    pub fn prev_word(&self, c: usize) -> usize {
        let mut i = c.min(self.len_chars());
        while i > 0 && self.char_at(i - 1).map(char_class) == Some(CharClass::Space) {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let class = self.char_at(i - 1).map(char_class);
        while i > 0 && self.char_at(i - 1).map(char_class) == class {
            i -= 1;
        }
        i
    }

    /// Word range around `c` (for double-click select); empty when on whitespace.
    pub fn word_at(&self, c: usize) -> Range<usize> {
        let n = self.len_chars();
        let c = c.min(n);
        let class = self.char_at(c).map(char_class).or_else(|| {
            c.checked_sub(1)
                .and_then(|p| self.char_at(p))
                .map(char_class)
        });
        let Some(class) = class else { return c..c };
        if class == CharClass::Space {
            return c..c;
        }
        let mut s = c;
        while s > 0 && self.char_at(s - 1).map(char_class) == Some(class) {
            s -= 1;
        }
        let mut e = c;
        while e < n && self.char_at(e).map(char_class) == Some(class) {
            e += 1;
        }
        s..e
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum CharClass {
    Word,
    Space,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Space
    } else {
        CharClass::Punct
    }
}

fn trim_eol(l: RopeSlice<'_>) -> RopeSlice<'_> {
    let n = l.len_chars();
    if n > 0 && l.char(n - 1) == '\n' {
        if n > 1 && l.char(n - 2) == '\r' {
            l.slice(..n - 2)
        } else {
            l.slice(..n - 1)
        }
    } else {
        l
    }
}

/// Borrow a slice as `&str` when it is contiguous, otherwise copy.
pub(crate) fn slice_cow(l: RopeSlice<'_>) -> Cow<'_, str> {
    match l.as_str() {
        Some(s) => Cow::Borrowed(s),
        None => Cow::Owned(l.to_string()),
    }
}
