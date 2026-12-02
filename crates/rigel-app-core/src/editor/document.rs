//! `Document`: buffer + multi-cursor selections + undo history + change log.

use super::buffer::Buffer;
use super::find::{FindError, FindOptions, FindQuery, Match};
use super::format::{self, FormatError};
use super::history::{History, Op, Transaction};
use super::selection::{Movement, Selection, Selections};
use super::{Indent, Language};
use ropey::Rope;
use std::ops::Range;
use std::time::Instant;

/// A buffer mutation, for incremental consumers (highlighter, folds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// First affected line.
    pub start_line: usize,
    /// Lines the removed text spanned (>= 1).
    pub old_lines: usize,
    /// Lines the inserted text spans (>= 1).
    pub new_lines: usize,
    /// Edit touched bracket/quote/comment characters (folds may be stale).
    pub structural: bool,
    /// Whether whole lines were inserted/removed at a line start.
    pub line_op: LineOp,
}

/// Shape of a change with respect to whole lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineOp {
    /// General edit.
    Normal,
    /// Whole lines inserted before `start_line` (existing lines shift down).
    InsertLines,
    /// Whole lines removed starting at `start_line`.
    RemoveLines,
}

fn line_op(buf: &Buffer, at: usize, removed: &str, inserted: &str) -> LineOp {
    if at != buf.line_start(buf.char_to_line(at)) {
        return LineOp::Normal;
    }
    if removed.is_empty() && inserted.ends_with('\n') {
        LineOp::InsertLines
    } else if inserted.is_empty() && removed.ends_with('\n') {
        LineOp::RemoveLines
    } else {
        LineOp::Normal
    }
}

#[derive(Debug, Clone)]
enum Clock {
    System(Instant),
    Manual(u64),
}

/// An editable text document.
#[derive(Debug, Clone)]
pub struct Document {
    buf: Buffer,
    sels: Selections,
    history: History,
    changes: Vec<Change>,
    clock: Clock,
    read_only: bool,
}

fn is_structural(s: &str) -> bool {
    s.bytes().any(|b| {
        matches!(
            b,
            b'{' | b'}'
                | b'['
                | b']'
                | b'('
                | b')'
                | b'<'
                | b'>'
                | b'"'
                | b'\''
                | b'`'
                | b'/'
                | b'*'
        )
    })
}

impl Document {
    /// New document with `text`; caret at the start.
    pub fn new(text: &str) -> Self {
        Self::from_buffer(Buffer::from_str(text))
    }

    /// New document over an existing buffer.
    pub fn from_buffer(buf: Buffer) -> Self {
        Self {
            buf,
            sels: Selections::default(),
            history: History::default(),
            changes: Vec::new(),
            clock: Clock::System(Instant::now()),
            read_only: false,
        }
    }

    /// New read-only document (response viewer, JSONPath results).
    pub fn read_only(text: &str) -> Self {
        let mut d = Self::new(text);
        d.read_only = true;
        d
    }

    /// True for read-only documents; every edit is then a no-op.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Use a manual clock (milliseconds) for deterministic typing coalescing.
    pub fn set_manual_clock(&mut self, ms: u64) {
        self.clock = Clock::Manual(ms);
    }

    fn now(&self) -> u64 {
        match &self.clock {
            Clock::System(t) => t.elapsed().as_millis() as u64,
            Clock::Manual(m) => *m,
        }
    }

    /// The text buffer.
    pub fn buffer(&self) -> &Buffer {
        &self.buf
    }

    /// Current selections.
    pub fn selections(&self) -> &Selections {
        &self.sels
    }

    /// Replace the selections (clamped to the buffer).
    pub fn set_selections(&mut self, mut s: Selections) {
        s.clamp(self.buf.len_chars());
        self.sels = s;
        self.history.seal();
    }

    /// Undo/redo history.
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Take the change log accumulated since the last call.
    pub fn drain_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// Move all cursors; breaks typing coalescing.
    pub fn move_cursors(&mut self, m: Movement, extend: bool) {
        self.sels.apply_motion(&self.buf, m, extend);
        self.history.seal();
    }

    /// Add a caret (multi-cursor).
    pub fn add_cursor(&mut self, at: usize) {
        self.sels
            .add(Selection::caret(at.min(self.buf.len_chars())));
        self.history.seal();
    }

    /// Select the whole document.
    pub fn select_all(&mut self) {
        self.sels = Selections::single(Selection::new(0, self.buf.len_chars()));
        self.history.seal();
    }

    /// Add a caret on the line above/below each primary caret (column-aware).
    pub fn add_cursor_vertical(&mut self, down: bool) {
        let p = self.sels.primary();
        let pos = self.buf.position(p.head);
        let line = if down {
            pos.line + 1
        } else if pos.line == 0 {
            return;
        } else {
            pos.line - 1
        };
        if line >= self.buf.len_lines() {
            return;
        }
        let off = self.buf.offset(super::buffer::Position {
            line,
            col: p.goal_col.unwrap_or(pos.col),
        });
        self.add_cursor(off);
    }

    // ---- editing -------------------------------------------------------

    /// Core: apply ascending, non-overlapping `(range, replacement)` edits.
    fn apply_edits(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        typing: bool,
        sels_after_override: Option<Selections>,
    ) {
        if self.read_only || edits.is_empty() {
            return;
        }
        let sel_before = self.sels.clone();
        let mut new_sels = Vec::with_capacity(edits.len());
        let mut delta: isize = 0;
        for (r, t) in &edits {
            let ins = t.chars().count();
            let pos = (r.start as isize + delta) as usize + ins;
            new_sels.push(Selection::caret(pos));
            delta += ins as isize - (r.end - r.start) as isize;
        }
        let mut ops = Vec::with_capacity(edits.len());
        for (r, t) in edits.into_iter().rev() {
            let removed = self.buf.slice_string(r.clone());
            let start_line = self.buf.char_to_line(r.start);
            self.changes.push(Change {
                start_line,
                old_lines: removed.matches('\n').count() + 1,
                new_lines: t.matches('\n').count() + 1,
                structural: is_structural(&removed) || is_structural(&t),
                line_op: line_op(&self.buf, r.start, &removed, &t),
            });
            self.buf.remove(r.clone());
            self.buf.insert(r.start, &t);
            ops.push(Op::Edit {
                at: r.start,
                removed,
                inserted: t,
            });
        }
        let n = new_sels.len();
        self.sels.replace_all(new_sels, n - 1);
        if let Some(s) = sels_after_override {
            self.sels = s;
        }
        let tx = Transaction {
            ops,
            sel_before,
            sel_after: self.sels.clone(),
            typing,
            last_ms: self.now(),
        };
        self.history.record(tx);
    }

    /// Insert text at every cursor, replacing selections. A single plain char is
    /// "typing" (coalesces); anything else (paste, newline) is its own step.
    pub fn insert(&mut self, text: &str) {
        let typing = {
            let mut it = text.chars();
            matches!((it.next(), it.next()), (Some(c), None) if c != '\n')
        };
        let edits = self
            .sels
            .all()
            .iter()
            .map(|s| (s.start()..s.end(), text.to_string()))
            .collect();
        self.apply_edits(edits, typing, None);
    }

    /// Backspace: delete the selection or the previous grapheme at each cursor.
    pub fn delete_backward(&mut self) {
        let edits: Vec<_> = self
            .sels
            .all()
            .iter()
            .filter_map(|s| {
                if !s.is_caret() {
                    Some((s.start()..s.end(), String::new()))
                } else if s.head > 0 {
                    Some((self.buf.prev_grapheme(s.head)..s.head, String::new()))
                } else {
                    None
                }
            })
            .collect();
        self.apply_edits(dedup(edits), true, None);
    }

    /// Delete key: delete the selection or the next grapheme at each cursor.
    pub fn delete_forward(&mut self) {
        let n = self.buf.len_chars();
        let edits: Vec<_> = self
            .sels
            .all()
            .iter()
            .filter_map(|s| {
                if !s.is_caret() {
                    Some((s.start()..s.end(), String::new()))
                } else if s.head < n {
                    Some((s.head..self.buf.next_grapheme(s.head), String::new()))
                } else {
                    None
                }
            })
            .collect();
        self.apply_edits(dedup(edits), true, None);
    }

    /// Delete the previous word at each cursor (or the selection).
    pub fn delete_word_backward(&mut self) {
        let edits: Vec<_> = self
            .sels
            .all()
            .iter()
            .filter_map(|s| {
                if !s.is_caret() {
                    Some((s.start()..s.end(), String::new()))
                } else if s.head > 0 {
                    Some((self.buf.prev_word(s.head)..s.head, String::new()))
                } else {
                    None
                }
            })
            .collect();
        self.apply_edits(dedup(edits), false, None);
    }

    /// Replace an explicit char range (single step), e.g. for programmatic edits.
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) {
        let n = self.buf.len_chars();
        let r = range.start.min(n)..range.end.min(n);
        self.apply_edits(vec![(r, text.to_string())], false, None);
    }

    /// Replace the whole text as one undo step (O(1) memory via rope sharing).
    pub fn set_text(&mut self, text: &str) {
        self.swap_rope(Rope::from_str(text));
    }

    fn swap_rope(&mut self, after: Rope) {
        if self.read_only {
            return;
        }
        let before = self.buf.snapshot();
        let sel_before = self.sels.clone();
        let (ol, nl) = (before.len_lines(), after.len_lines());
        self.buf.set_rope(after.clone());
        let mut s = self.sels.clone();
        s.clamp(self.buf.len_chars());
        self.sels = s;
        self.changes.push(Change {
            start_line: 0,
            old_lines: ol,
            new_lines: nl,
            structural: true,
            line_op: LineOp::Normal,
        });
        self.history.record(Transaction {
            ops: vec![Op::Swap { before, after }],
            sel_before,
            sel_after: self.sels.clone(),
            typing: false,
            last_ms: self.now(),
        });
    }

    /// Undo one step; restores the selections from before it.
    pub fn undo(&mut self) -> bool {
        let Some(tx) = self.history.undo.pop() else {
            return false;
        };
        for op in tx.ops.iter().rev() {
            self.apply_inverse(op);
        }
        self.sels = tx.sel_before.clone();
        self.sels.clamp(self.buf.len_chars());
        self.history.redo.push(tx);
        self.history.seal();
        true
    }

    /// Redo one step; restores the selections from after it.
    pub fn redo(&mut self) -> bool {
        let Some(tx) = self.history.redo.pop() else {
            return false;
        };
        for op in tx.ops.iter() {
            self.apply_forward(op);
        }
        self.sels = tx.sel_after.clone();
        self.sels.clamp(self.buf.len_chars());
        self.history.undo.push(tx);
        self.history.seal();
        true
    }

    fn apply_inverse(&mut self, op: &Op) {
        match op {
            Op::Edit {
                at,
                removed,
                inserted,
            } => self.raw_replace(*at, inserted.chars().count(), removed, inserted),
            Op::Swap { before, after } => self.raw_swap(before, after),
        }
    }

    fn apply_forward(&mut self, op: &Op) {
        match op {
            Op::Edit {
                at,
                removed,
                inserted,
            } => self.raw_replace(*at, removed.chars().count(), inserted, removed),
            Op::Swap { before, after } => self.raw_swap(after, before),
        }
    }

    fn raw_replace(&mut self, at: usize, remove_chars: usize, insert: &str, removed_text: &str) {
        self.changes.push(Change {
            start_line: self.buf.char_to_line(at),
            old_lines: removed_text.matches('\n').count() + 1,
            new_lines: insert.matches('\n').count() + 1,
            structural: is_structural(removed_text) || is_structural(insert),
            line_op: line_op(&self.buf, at, removed_text, insert),
        });
        self.buf.remove(at..at + remove_chars);
        self.buf.insert(at, insert);
    }

    fn raw_swap(&mut self, to: &Rope, from: &Rope) {
        self.changes.push(Change {
            start_line: 0,
            old_lines: from.len_lines(),
            new_lines: to.len_lines(),
            structural: true,
            line_op: LineOp::Normal,
        });
        self.buf.set_rope(to.clone());
    }

    // ---- find / replace -----------------------------------------------

    /// Build a query; `in_selection` captures the current non-empty selections.
    pub fn find_query(&self, pattern: &str, opts: FindOptions) -> Result<FindQuery, FindError> {
        let scope = self.sels.all().iter().map(|s| s.start()..s.end()).collect();
        FindQuery::new(pattern, opts, Some(scope))
    }

    /// Select the next match after the primary selection (wraps around).
    pub fn find_next(&mut self, q: &FindQuery) -> Option<Match> {
        let from = self.sels.primary().end();
        let m = q.next(&self.buf, from, true)?;
        self.select_match(m);
        Some(m)
    }

    /// Select the previous match before the primary selection (wraps around).
    pub fn find_prev(&mut self, q: &FindQuery) -> Option<Match> {
        let from = self.sels.primary().start();
        let m = q.prev(&self.buf, from, true)?;
        self.select_match(m);
        Some(m)
    }

    fn select_match(&mut self, m: Match) {
        self.sels = Selections::single(Selection::new(m.start, m.end));
        self.history.seal();
    }

    /// Replace the match under the primary selection (if any), then select the next.
    pub fn replace_next(&mut self, q: &FindQuery, replacement: &str) -> bool {
        let p = self.sels.primary();
        let cur = Match {
            start: p.start(),
            end: p.end(),
        };
        let at_match = q
            .next(&self.buf, cur.start, false)
            .is_some_and(|m| m == cur);
        if !at_match {
            return self.find_next(q).is_some();
        }
        let rep = q.replacement_for(&self.buf, cur, replacement);
        let n = rep.chars().count();
        self.apply_edits(vec![(cur.start..cur.end, rep)], false, None);
        // Caret is now just after the replacement; select the next match from there.
        let from = cur.start + n;
        if let Some(m) = q.next(&self.buf, from, true) {
            self.select_match(m);
        }
        true
    }

    /// Replace every match as ONE undo step. Returns the count replaced.
    pub fn replace_all(&mut self, q: &FindQuery, replacement: &str) -> usize {
        if self.read_only {
            return 0;
        }
        let Some((text, count)) = q.replace_all_text(&self.buf, replacement) else {
            return 0;
        };
        self.swap_rope(Rope::from_str(&text));
        count
    }

    // ---- formatting ----------------------------------------------------

    /// Beautify the whole document (one undo step). Text is untouched on error.
    pub fn beautify(&mut self, lang: Language, indent: Indent) -> Result<(), FormatError> {
        let text = self.buf.to_text();
        let out = format::beautify(lang, &text, indent)?;
        drop(text);
        self.swap_rope(Rope::from_str(&out));
        Ok(())
    }

    /// Minify the whole document (one undo step). Text is untouched on error.
    pub fn minify(&mut self, lang: Language) -> Result<(), FormatError> {
        let text = self.buf.to_text();
        let out = format::minify(lang, &text)?;
        drop(text);
        self.swap_rope(Rope::from_str(&out));
        Ok(())
    }
}

fn dedup(mut v: Vec<(Range<usize>, String)>) -> Vec<(Range<usize>, String)> {
    // Adjacent carets can produce overlapping deletes; keep them disjoint.
    v.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out: Vec<(Range<usize>, String)> = Vec::with_capacity(v.len());
    for (r, t) in v {
        if let Some((last, _)) = out.last_mut() {
            if r.start < last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        out.push((r, t));
    }
    out
}
