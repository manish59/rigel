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
    /// Open indentation blocks: (effective indent, start line).
    indent_stack: Vec<(usize, usize)>,
    /// Last line with content (indentation folds end there, not on trailing blanks).
    last_content: usize,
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
            indent_stack: Vec::new(),
            last_content: 0,
            ranges: Vec::new(),
        }
    }

    /// Feed the next line directly (for documents that are not a [`Buffer`]).
    pub fn push_line(&mut self, text: &str) {
        let l = self.next_line;
        self.line(l, text);
        self.next_line += 1;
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
        while let Some((_, start)) = self.indent_stack.pop() {
            if self.last_content > start {
                self.ranges.push(FoldRange {
                    start_line: start,
                    end_line: self.last_content,
                });
            }
        }
        self.ranges.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then(b.end_line.cmp(&a.end_line))
        });
        self.ranges.dedup();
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

    /// Indentation blocks (YAML, Python): a line opens a block that holds every following
    /// line indented deeper. A YAML `- item` counts one deeper than its dash, so a list
    /// under `key:` at the same indentation still folds into it.
    fn indent_line(&mut self, l: usize, text: &str) {
        let trimmed = text.trim_start_matches([' ', '\t']);
        let t = trimmed.trim_end();
        if t.is_empty() || t.starts_with('#') {
            return;
        }
        let mut indent = text.len() - trimmed.len();
        if self.lang == Language::Yaml && (t == "-" || t.starts_with("- ")) {
            indent += 1;
        }
        while let Some(&(ind, start)) = self.indent_stack.last() {
            if ind < indent {
                break;
            }
            self.indent_stack.pop();
            if self.last_content > start {
                self.ranges.push(FoldRange {
                    start_line: start,
                    end_line: self.last_content,
                });
            }
        }
        self.indent_stack.push((indent, l));
        self.last_content = l;
    }

    fn line(&mut self, l: usize, text: &str) {
        let b = text.as_bytes();
        if matches!(self.lang, Language::Yaml | Language::Python) {
            self.indent_line(l, text);
            if self.lang == Language::Yaml {
                return;
            }
        }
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

    /// Build the index from lines of any source (response viewers keep their own text).
    pub fn from_lines<'a>(lines: impl IntoIterator<Item = &'a str>, lang: Language) -> Self {
        let mut b = FoldBuilder::new(lang);
        for l in lines {
            b.push_line(l);
        }
        b.finish()
    }

    /// Nesting depth of every range (1 = outermost), in [`FoldIndex::all`] order.
    pub fn depths(&self) -> Vec<usize> {
        let mut stack: Vec<FoldRange> = Vec::new();
        let mut out = Vec::with_capacity(self.ranges.len());
        for r in &self.ranges {
            while let Some(top) = stack.last() {
                if top.start_line <= r.start_line && r.end_line <= top.end_line {
                    break;
                }
                stack.pop();
            }
            out.push(stack.len() + 1);
            stack.push(*r);
        }
        out
    }

    /// Ranges at `level` (1-based). A document wrapped in one outer range (a JSON root
    /// object, an XML root element) counts levels inside it, so level 1 is always the
    /// top-level entries a reader sees.
    pub fn level_ranges(&self, level: usize) -> Vec<FoldRange> {
        let depths = self.depths();
        let wrapped = depths.iter().filter(|&&d| d == 1).count() == 1;
        let want = if wrapped { level + 1 } else { level };
        self.ranges
            .iter()
            .zip(depths)
            .filter(|(_, d)| *d == want)
            .map(|(r, _)| *r)
            .collect()
    }

    /// Innermost range containing `line` (the fold "under the caret").
    pub fn enclosing(&self, line: usize) -> Option<FoldRange> {
        self.ranges
            .iter()
            .filter(|r| r.start_line <= line && line <= r.end_line)
            .min_by_key(|r| r.end_line - r.start_line)
            .copied()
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

/// A collapsed fold remembered by content: the trimmed text of its start line and how many
/// earlier ranges start with the same text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldAnchor {
    /// Trimmed start-line text.
    pub key: String,
    /// Earlier ranges with the same key.
    pub nth: usize,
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

    /// Collapse every outermost range ("Fold all").
    pub fn fold_all(&mut self, index: &FoldIndex) {
        self.collapsed.clear();
        for (r, d) in index.all().iter().zip(index.depths()) {
            if d == 1 {
                self.collapse(*r);
            }
        }
    }

    /// Show `level` levels of nesting: expand everything, then collapse the ranges at
    /// that level (see [`FoldIndex::level_ranges`]).
    pub fn fold_to_level(&mut self, index: &FoldIndex, level: usize) {
        self.collapsed.clear();
        for r in index.level_ranges(level.max(1)) {
            self.collapse(r);
        }
    }

    /// Expand any fold hiding `line` (the caret or a find match moved there). True when
    /// something opened.
    pub fn reveal(&mut self, line: usize) -> bool {
        let before = self.collapsed.len();
        self.collapsed
            .retain(|r| !(line > r.start_line && line <= r.end_line));
        before != self.collapsed.len()
    }

    /// Remember the collapsed folds by content (start-line text and its occurrence), so
    /// they can be found again after the text is re-formatted.
    pub fn anchors(&self, index: &FoldIndex, text: impl Fn(usize) -> String) -> Vec<FoldAnchor> {
        self.collapsed
            .iter()
            .map(|c| {
                let key = text(c.start_line).trim().to_owned();
                let nth = index
                    .all()
                    .iter()
                    .filter(|r| r.start_line < c.start_line && text(r.start_line).trim() == key)
                    .count();
                FoldAnchor { key, nth }
            })
            .collect()
    }

    /// Collapse again the folds named by `anchors` in a rebuilt `index` (where they still
    /// exist); every other fold is open.
    pub fn restore(
        &mut self,
        index: &FoldIndex,
        anchors: &[FoldAnchor],
        text: impl Fn(usize) -> String,
    ) {
        self.collapsed.clear();
        if anchors.is_empty() {
            return;
        }
        let mut seen: Vec<(String, usize)> = Vec::new();
        for r in index.all() {
            let key = text(r.start_line).trim().to_owned();
            let nth = match seen.iter_mut().find(|(k, _)| *k == key) {
                Some((_, n)) => {
                    *n += 1;
                    *n - 1
                }
                None => {
                    seen.push((key.clone(), 1));
                    0
                }
            };
            if anchors.iter().any(|a| a.key == key && a.nth == nth) {
                self.collapse(*r);
            }
        }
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

    /// Drop collapsed folds that a rebuilt `index` no longer has.
    pub fn retain_valid(&mut self, index: &FoldIndex) {
        self.collapsed.retain(|c| {
            index
                .fold_ranges(c.start_line..c.start_line + 1)
                .contains(c)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(text: &str, lang: Language) -> Vec<(usize, usize)> {
        FoldIndex::from_lines(text.lines(), lang)
            .all()
            .iter()
            .map(|r| (r.start_line, r.end_line))
            .collect()
    }

    const YAML: &str = "\
openapi: 3.0.0
info:
  title: Pets
  version: 1

paths:
  /pets:
    get:
      summary: List
# a comment at a lower indent does not end the block
      tags:
      - pets
      - animals
servers:
- url: https://a
  description: A
- url: https://b
";

    #[test]
    fn yaml_folds_by_indentation() {
        // info, paths, /pets, get, tags, servers, the first server item.
        assert_eq!(
            ranges(YAML, Language::Yaml),
            vec![
                (1, 3),
                (5, 12),
                (6, 12),
                (7, 12),
                (10, 12),
                (13, 16),
                (14, 15)
            ]
        );
    }

    #[test]
    fn xml_and_html_fold_by_tags() {
        let xml = "<?xml version=\"1.0\"?>\n<root>\n  <a>\n    <b>x</b>\n  </a>\n  <c/>\n</root>";
        assert_eq!(ranges(xml, Language::Xml), vec![(1, 6), (2, 4)]);
        let html = "<html>\n<body>\n<br>\n<p>\nhi\n</p>\n</body>\n</html>";
        assert_eq!(ranges(html, Language::Html), vec![(0, 7), (1, 6), (3, 5)]);
    }

    #[test]
    fn python_folds_blocks_by_indentation() {
        let py = "def f(x):\n    if x:\n        return 1\n    return 2\n\nprint(f(1))";
        assert_eq!(ranges(py, Language::Python), vec![(0, 3), (1, 2)]);
    }

    #[test]
    fn fold_to_level_counts_inside_a_root_wrapper() {
        let json = "{\n  \"a\": {\n    \"b\": [\n      1\n    ]\n  },\n  \"c\": [\n    2\n  ]\n}";
        let idx = FoldIndex::from_lines(json.lines(), Language::Json);
        assert_eq!(idx.depths(), vec![1, 2, 3, 2]);
        let mut st = FoldState::new();
        st.fold_to_level(&idx, 1);
        let c: Vec<_> = st.collapsed().iter().map(|r| r.start_line).collect();
        assert_eq!(c, vec![1, 6], "level 1: the root's entries are folded");
        st.fold_to_level(&idx, 2);
        let c: Vec<_> = st.collapsed().iter().map(|r| r.start_line).collect();
        assert_eq!(c, vec![2]);
        st.fold_all(&idx);
        assert_eq!(st.visible_rows(10), 1);
        st.expand_all();
        assert_eq!(st.visible_rows(10), 10);

        // YAML has no wrapper: level 1 folds the top-level keys.
        let idx = FoldIndex::from_lines(YAML.lines(), Language::Yaml);
        st.fold_to_level(&idx, 1);
        let c: Vec<_> = st.collapsed().iter().map(|r| r.start_line).collect();
        assert_eq!(c, vec![1, 5, 13]);
        st.fold_to_level(&idx, 3);
        let c: Vec<_> = st.collapsed().iter().map(|r| r.start_line).collect();
        assert_eq!(c, vec![7]);
    }

    #[test]
    fn folds_survive_reformatting_by_anchor() {
        let a = "{\n  \"a\": {\n    \"x\": 1\n  },\n  \"b\": {\n    \"y\": 2\n  }\n}";
        let la: Vec<&str> = a.lines().collect();
        let ia = FoldIndex::from_lines(la.iter().copied(), Language::Json);
        let mut st = FoldState::new();
        assert!(st.toggle(&ia, 4));
        let anchors = st.anchors(&ia, |l| la[l].to_owned());
        // Re-formatted with 4 spaces and a new key first: line numbers move.
        let b = "{\n    \"z\": 0,\n    \"a\": {\n        \"x\": 1\n    },\n    \"b\": {\n        \"y\": 2\n    }\n}";
        let lb: Vec<&str> = b.lines().collect();
        let ib = FoldIndex::from_lines(lb.iter().copied(), Language::Json);
        st.restore(&ib, &anchors, |l| lb[l].to_owned());
        let c: Vec<_> = st.collapsed().iter().map(|r| r.start_line).collect();
        assert_eq!(c, vec![5]);
        assert!(st.reveal(6));
        assert!(st.collapsed().is_empty());
        assert_eq!(ib.enclosing(3).map(|r| r.start_line), Some(2));
    }
}
