//! Code folding: a fold index (built once, resumable, shifted per edit) and the
//! collapsed-state mapping between visible rows and buffer lines.
//!
//! A fold `{ start_line, end_line }` hides lines `start_line+1 ..= end_line`
//! when collapsed; the start line stays visible and shows an ellipsis.

use super::Language;
use super::buffer::Buffer;
use super::document::{Change, LineOp};
use super::highlight::{TokenClass, lex_line};
use std::ops::Range;

/// A foldable region (multi-line only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRange {
    /// Line holding the opener.
    pub start_line: usize,
    /// Line holding the closer.
    pub end_line: usize,
}

/// Resumable builder so huge documents can be indexed in slices off the UI thread.
#[derive(Debug, Clone)]
pub struct FoldBuilder {
    lang: Language,
    next_line: usize,
    state: u32,
    stack: Vec<(u8, usize)>,
    xml_stack: Vec<(String, usize)>,
    ranges: Vec<FoldRange>,
}

impl FoldBuilder {
    /// Start indexing from line 0.
    pub fn new(lang: Language) -> Self {
        Self {
            lang,
            next_line: 0,
            state: 0,
            stack: Vec::new(),
            xml_stack: Vec::new(),
            ranges: Vec::new(),
        }
    }

    /// Process up to `max_lines` lines; true when the document is fully indexed.
    pub fn step(&mut self, buf: &Buffer, max_lines: usize) -> bool {
        let total = buf.len_lines();
        let end = (self.next_line + max_lines).min(total);
        for l in self.next_line..end {
            let text = buf.line_text(l);
            self.line(l, &text);
        }
        self.next_line = end;
        end >= total
    }

    /// Finish into an index (call after `step` returned true).
    pub fn finish(mut self) -> FoldIndex {
        self.ranges.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then(b.end_line.cmp(&a.end_line))
        });
        FoldIndex {
            lang: self.lang,
            ranges: self.ranges,
            stale: false,
        }
    }

    fn close(&mut self, ch: u8, line: usize) {
        let want = match ch {
            b'}' => b'{',
            b']' => b'[',
            _ => b'(',
        };
        if let Some(pos) = self.stack.iter().rposition(|&(c, _)| c == want) {
            let (_, sl) = self.stack[pos];
            self.stack.truncate(pos);
            if line > sl {
                self.ranges.push(FoldRange {
                    start_line: sl,
                    end_line: line,
                });
            }
        }
    }

    fn line(&mut self, l: usize, text: &str) {
        let b = text.as_bytes();
        match self.lang {
            Language::Json => {
                let mut i = 0;
                while i < b.len() {
                    match b[i] {
                        b'"' => {
                            i += 1;
                            while i < b.len() && b[i] != b'"' {
                                if b[i] == b'\\' {
                                    i += 1;
                                }
                                i += 1;
                            }
                        }
                        c @ (b'{' | b'[') => self.stack.push((c, l)),
                        c @ (b'}' | b']') => self.close(c, l),
                        _ => {}
                    }
                    i += 1;
                }
            }
            Language::JavaScript | Language::Python => {
                let mut order: Vec<(usize, u8)> = Vec::new();
                let mut sink = |s: usize, e: usize, c: TokenClass| {
                    if c == TokenClass::Punct && e == s + 1 {
                        let ch = b[s];
                        if matches!(ch, b'{' | b'[' | b'(' | b'}' | b']' | b')') {
                            order.push((s, ch));
                        }
                    }
                };
                self.state = lex_line(self.lang, self.state, text, &mut sink);
                for (_, ch) in order {
                    match ch {
                        b'{' | b'[' | b'(' => self.stack.push((ch, l)),
                        _ => self.close(ch, l),
                    }
                }
            }
            Language::Xml | Language::Html => {
                let mut evs: Vec<(u8, String)> = Vec::new();
                let mut last_punct_close = false;
                let mut pending: Option<String> = None;
                let mut sink = |s: usize, e: usize, c: TokenClass| match c {
                    TokenClass::Punct => {
                        let t = &text[s..e];
                        match t {
                            "</" => last_punct_close = true,
                            "<" => last_punct_close = false,
                            ">" => {
                                if let Some(n) = pending.take() {
                                    evs.push((b'o', n));
                                }
                            }
                            "/>" => pending = None,
                            _ => {}
                        }
                    }
                    TokenClass::Tag => {
                        let name = text[s..e].to_string();
                        if last_punct_close {
                            evs.push((b'c', name));
                        } else {
                            pending = Some(name);
                        }
                    }
                    _ => {}
                };
                self.state = lex_line(self.lang, self.state, text, &mut sink);
                for (k, name) in evs {
                    if k == b'o' {
                        if !(self.lang == Language::Html && is_void(&name)) {
                            self.xml_stack.push((name, l));
                        }
                    } else if let Some(pos) = self.xml_stack.iter().rposition(|(n, _)| *n == name) {
                        let (_, sl) = self.xml_stack[pos].clone();
                        self.xml_stack.truncate(pos);
                        if l > sl {
                            self.ranges.push(FoldRange {
                                start_line: sl,
                                end_line: l,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_void(n: &str) -> bool {
    matches!(
        n.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// All fold ranges of a document, sorted by start line (outermost first).
#[derive(Debug, Clone, Default)]
pub struct FoldIndex {
    lang: Language,
    ranges: Vec<FoldRange>,
    stale: bool,
}

impl FoldIndex {
    /// Build the whole index in one O(n) pass.
    pub fn build(buf: &Buffer, lang: Language) -> Self {
        let mut b = FoldBuilder::new(lang);
        while !b.step(buf, 100_000) {}
        b.finish()
    }

    /// Ranges whose start line lies in `visible` (cheap: binary search).
    pub fn fold_ranges(&self, visible: Range<usize>) -> &[FoldRange] {
        let lo = self
            .ranges
            .partition_point(|r| r.start_line < visible.start);
        let hi = self.ranges.partition_point(|r| r.start_line < visible.end);
        &self.ranges[lo..hi]
    }

    /// Outermost range starting on `line`.
    pub fn range_at(&self, line: usize) -> Option<FoldRange> {
        self.fold_ranges(line..line + 1).first().copied()
    }

    /// All ranges.
    pub fn all(&self) -> &[FoldRange] {
        &self.ranges
    }

    /// True when a structural edit happened since the last build (rebuild when idle).
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// Shift ranges for an edit; flags the index stale for structural edits.
    pub fn apply_change(&mut self, c: &Change) {
        shift_ranges(&mut self.ranges, c);
        if c.structural {
            self.stale = true;
        }
    }

    /// Language this index was built for.
    pub fn language(&self) -> Language {
        self.lang
    }
}

/// Shift/adjust line ranges for a change. Returns how many were dropped.
fn shift_ranges(ranges: &mut Vec<FoldRange>, c: &Change) -> usize {
    let delta = c.new_lines as isize - c.old_lines as isize;
    if delta == 0 {
        return 0;
    }
    let s = c.start_line;
    let before = ranges.len();
    let sh = |x: usize| (x as isize + delta).max(0) as usize;
    match c.line_op {
        LineOp::InsertLines => ranges.retain_mut(|r| {
            if r.start_line >= s {
                r.start_line = sh(r.start_line);
                r.end_line = sh(r.end_line);
            } else if r.end_line >= s {
                r.end_line = sh(r.end_line);
            }
            true
        }),
        LineOp::RemoveLines => {
            let k = (-delta) as usize;
            let e = s + k;
            ranges.retain_mut(|r| {
                if r.start_line >= e {
                    r.start_line -= k;
                    r.end_line -= k;
                    true
                } else if r.start_line >= s {
                    false
                } else if r.end_line >= e {
                    r.end_line -= k;
                    true
                } else {
                    r.end_line < s
                }
            });
        }
        LineOp::Normal => {
            let e = s + c.old_lines;
            ranges.retain_mut(|r| {
                if r.end_line < s {
                    true
                } else if r.start_line >= e {
                    r.start_line = sh(r.start_line);
                    r.end_line = sh(r.end_line);
                    true
                } else if r.end_line >= e {
                    r.end_line = sh(r.end_line);
                    r.end_line > r.start_line
                } else {
                    false
                }
            });
        }
    }
    before - ranges.len()
}

/// Which folds are collapsed, and the row <-> line mapping.
#[derive(Debug, Clone, Default)]
pub struct FoldState {
    /// Sorted, disjoint, outermost-only collapsed ranges.
    collapsed: Vec<FoldRange>,
}

impl FoldState {
    /// No folds collapsed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Collapsed ranges.
    pub fn collapsed(&self) -> &[FoldRange] {
        &self.collapsed
    }

    /// True when `line` is the start of a collapsed fold.
    pub fn is_collapsed(&self, line: usize) -> bool {
        self.collapsed.iter().any(|r| r.start_line == line)
    }

    /// True when `line` is hidden inside a collapsed fold.
    pub fn is_hidden(&self, line: usize) -> bool {
        self.collapsed
            .iter()
            .any(|r| line > r.start_line && line <= r.end_line)
    }

    /// Collapse a range (absorbs collapsed ranges nested inside it).
    pub fn collapse(&mut self, r: FoldRange) {
        if self
            .collapsed
            .iter()
            .any(|c| c.start_line <= r.start_line && r.end_line <= c.end_line)
        {
            return;
        }
        self.collapsed
            .retain(|c| !(r.start_line <= c.start_line && c.end_line <= r.end_line));
        let at = self
            .collapsed
            .partition_point(|c| c.start_line < r.start_line);
        self.collapsed.insert(at, r);
    }

    /// Expand the fold starting on `line`.
    pub fn expand(&mut self, line: usize) {
        self.collapsed.retain(|c| c.start_line != line);
    }

    /// Toggle the fold starting on `line`; false when no fold starts there.
    pub fn toggle(&mut self, index: &FoldIndex, line: usize) -> bool {
        if self.is_collapsed(line) {
            self.expand(line);
            return true;
        }
        match index.range_at(line) {
            Some(r) => {
                self.collapse(r);
                true
            }
            None => false,
        }
    }

    /// Expand everything.
    pub fn expand_all(&mut self) {
        self.collapsed.clear();
    }

    /// Number of visible rows for a document of `total_lines`.
    pub fn visible_rows(&self, total_lines: usize) -> usize {
        let hidden: usize = self
            .collapsed
            .iter()
            .map(|r| r.end_line - r.start_line)
            .sum();
        total_lines.saturating_sub(hidden)
    }

    /// Visible row -> buffer line.
    pub fn row_to_line(&self, row: usize) -> usize {
        let mut line = row;
        for r in &self.collapsed {
            if line > r.start_line {
                line += r.end_line - r.start_line;
            } else {
                break;
            }
        }
        line
    }

    /// Buffer line -> visible row (hidden lines map to their fold's row).
    pub fn line_to_row(&self, line: usize) -> usize {
        let mut hidden = 0;
        let mut line = line;
        for r in &self.collapsed {
            if line > r.end_line {
                hidden += r.end_line - r.start_line;
            } else {
                if line > r.start_line {
                    line = r.start_line;
                }
                break;
            }
        }
        line - hidden
    }

    /// Keep collapsed ranges aligned after an edit; folds touched by it expand.
    pub fn apply_change(&mut self, c: &Change) {
        shift_ranges(&mut self.collapsed, c);
    }
}
