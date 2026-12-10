//! Pure (gpui-free) state and behaviour of the code editor widget.
//!
//! Wraps `rigel_app_core::editor::Document` with a highlighter, find state and
//! the editing commands the key handler dispatches. Everything here is unit
//! tested; `editor.rs` only draws it and forwards events.

use std::ops::Range;

use rigel_app_core::editor::{
    Document, FindError, FindOptions, FindQuery, FoldIndex, FoldRange, FoldState, FormatError,
    Highlighter, Indent, Language, Match, Movement, Selection, Selections, Token, TokenClass,
};

/// Find stops collecting highlighted matches after this many.
pub const MAX_MATCHES: usize = 5_000;
/// Lines longer than this (chars) are not syntax highlighted.
pub const HIGHLIGHT_MAX_LINE: usize = 20_000;
/// Edits that add more lines than this recompute the longest line from scratch.
const FULL_RECOMPUTE_LINES: usize = 2_000;
/// Documents with more lines than this are not indexed for folding.
pub const FOLD_MAX_LINES: usize = 200_000;

/// Modifier state of a key press, reduced to what editing needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    /// Shift held.
    pub shift: bool,
    /// Alt / Option held.
    pub alt: bool,
    /// The platform primary modifier (Cmd on macOS, Ctrl elsewhere).
    pub primary: bool,
    /// Ctrl held when it is *not* the primary modifier (macOS only).
    pub ctrl: bool,
}

/// An editing command produced by a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// Move (or extend) the cursors.
    Move(Movement, bool),
    /// Insert literal text.
    Insert(String),
    /// Enter: newline with auto-indent.
    Newline,
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
    /// Delete the previous word.
    DeleteWord,
    /// Select the whole document.
    SelectAll,
    /// Undo.
    Undo,
    /// Redo.
    Redo,
    /// Copy the selection.
    Copy,
    /// Cut the selection.
    Cut,
    /// Paste from the clipboard.
    Paste,
}

/// Lines moved by PageUp/PageDown.
pub const PAGE_LINES: usize = 20;

/// Translate a key press into a command. `key` is gpui's key name
/// (`"left"`, `"a"`, ...), `key_char` the character it would type.
pub fn key_command(key: &str, key_char: Option<&str>, m: Mods) -> Option<Cmd> {
    let ext = m.shift;
    let mv = |mv: Movement| Some(Cmd::Move(mv, ext));
    match key {
        "left" if m.primary => mv(Movement::LineStart),
        "right" if m.primary => mv(Movement::LineEnd),
        "left" if m.alt => mv(Movement::WordLeft),
        "right" if m.alt => mv(Movement::WordRight),
        "left" => mv(Movement::Left),
        "right" => mv(Movement::Right),
        "up" if m.primary => mv(Movement::DocStart),
        "down" if m.primary => mv(Movement::DocEnd),
        "up" => mv(Movement::Up),
        "down" => mv(Movement::Down),
        "home" if m.primary => mv(Movement::DocStart),
        "end" if m.primary => mv(Movement::DocEnd),
        "home" => mv(Movement::LineStart),
        "end" => mv(Movement::LineEnd),
        "pageup" => mv(Movement::PageUp(PAGE_LINES)),
        "pagedown" => mv(Movement::PageDown(PAGE_LINES)),
        "backspace" if m.alt || (m.primary && !cfg!(target_os = "macos")) => Some(Cmd::DeleteWord),
        "backspace" => Some(Cmd::Backspace),
        "delete" => Some(Cmd::Delete),
        "enter" if !m.primary => Some(Cmd::Newline),
        "a" if m.primary => Some(Cmd::SelectAll),
        "z" if m.primary && m.shift => Some(Cmd::Redo),
        "z" if m.primary => Some(Cmd::Undo),
        "y" if m.primary && !cfg!(target_os = "macos") => Some(Cmd::Redo),
        "c" if m.primary => Some(Cmd::Copy),
        "x" if m.primary => Some(Cmd::Cut),
        "v" if m.primary => Some(Cmd::Paste),
        _ => {
            if m.primary || m.ctrl {
                return None;
            }
            let c = key_char?;
            // Control characters and empty strings are not text.
            (!c.is_empty() && !c.chars().any(|ch| ch.is_control()))
                .then(|| Cmd::Insert(c.to_owned()))
        }
    }
}

/// Find/replace state of one editor.
#[derive(Debug, Clone, Default)]
pub struct FindState {
    /// Search text.
    pub pattern: String,
    /// Search options.
    pub opts: FindOptionsState,
    scope: Option<Vec<Range<usize>>>,
    query: Option<FindQuery>,
    /// The first matches (sorted), for highlighting.
    pub matches: Vec<Match>,
    /// More matches exist than are listed.
    pub capped: bool,
    /// Regex or pattern error to show.
    pub error: Option<String>,
}

/// The toggles of the find bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptionsState {
    /// Match case.
    pub match_case: bool,
    /// Whole word.
    pub whole_word: bool,
    /// Regex.
    pub regex: bool,
    /// Restrict to the selection active when toggled on.
    pub in_selection: bool,
}

impl FindOptionsState {
    fn to_opts(self) -> FindOptions {
        FindOptions {
            match_case: self.match_case,
            whole_word: self.whole_word,
            regex: self.regex,
            in_selection: self.in_selection,
        }
    }
}

/// One line prepared for drawing: the visible column window and its colors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderLine {
    /// Text of columns `c0..c1` (tabs shown as one space, no line break).
    pub text: String,
    /// Colored byte ranges within `text`, sorted and disjoint.
    pub runs: Vec<(Range<usize>, TokenClass)>,
}

/// A selection or match clipped to one line, in columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSpan {
    /// First column.
    pub from: usize,
    /// Column after the last (may equal the line length).
    pub to: usize,
    /// The span also covers the line break.
    pub through_eol: bool,
}

/// The editor's text, selections, undo history, highlighting and find state.
pub struct EditorModel {
    doc: Document,
    hl: Highlighter,
    lang: Language,
    indent: Indent,
    max_line: usize,
    /// Find/replace state.
    pub find: FindState,
    /// Fold ranges as of `folds_rev` (rebuilt lazily after edits).
    folds: Option<FoldIndex>,
    folds_rev: Option<u64>,
    /// Collapsed folds (kept aligned through edits).
    fold: FoldState,
}

impl EditorModel {
    /// New model holding `text`.
    pub fn new(text: &str, lang: Language) -> Self {
        let mut m = Self {
            doc: Document::new(text),
            hl: Highlighter::new(lang),
            lang,
            indent: Indent::Spaces(2),
            max_line: 0,
            find: FindState::default(),
            folds: None,
            folds_rev: None,
            fold: FoldState::new(),
        };
        m.recompute_max_line();
        m
    }

    /// The whole text (explicit whole-document action; copies).
    pub fn text(&self) -> String {
        self.doc.buffer().to_text()
    }

    /// Replace the text and forget undo history (external change).
    pub fn reset_text(&mut self, text: &str) {
        self.doc = Document::new(text);
        self.hl = Highlighter::new(self.lang);
        self.fold = FoldState::new();
        self.folds_rev = None;
        self.recompute_max_line();
        self.refresh_matches();
    }

    /// Buffer revision (changes on every edit).
    pub fn revision(&self) -> u64 {
        self.doc.buffer().revision()
    }

    /// The language.
    pub fn language(&self) -> Language {
        self.lang
    }

    /// Change the language (re-highlights).
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
        self.hl.set_language(lang);
        self.fold = FoldState::new();
        self.folds_rev = None;
    }

    /// Indent unit used by Tab and beautify.
    pub fn set_indent(&mut self, indent: Indent) {
        self.indent = indent;
    }

    /// Number of lines (at least 1).
    pub fn line_count(&self) -> usize {
        self.doc.buffer().len_lines()
    }

    /// Chars in the longest line seen (an upper bound that only shrinks on reset).
    pub fn max_line_chars(&self) -> usize {
        self.max_line
    }

    /// Chars in `line`, without its line break.
    pub fn line_chars(&self, line: usize) -> usize {
        self.doc.buffer().line_len_chars(line)
    }

    /// Total size in bytes.
    pub fn len_bytes(&self) -> usize {
        self.doc.buffer().len_bytes()
    }

    /// The selections.
    pub fn selections(&self) -> &Selections {
        self.doc.selections()
    }

    /// Primary caret as `(line, col)`.
    pub fn caret(&self) -> (usize, usize) {
        let p = self
            .doc
            .buffer()
            .position(self.doc.selections().primary().head);
        (p.line, p.col)
    }

    /// The primary caret's line: index, text (without the line break) and
    /// the caret as a byte offset into that text. Copies one line only.
    pub fn caret_line(&self) -> (usize, String, usize) {
        let (line, col) = self.caret();
        let text = self.doc.buffer().line_text(line).into_owned();
        let byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
        (line, text, byte)
    }

    /// Replace the byte range `bytes` of `line` with `new` (one undo step) and
    /// put the caret at byte `caret` of the edited line. Ranges that do not fit
    /// the line or split a character are ignored. True when the text changed.
    pub fn replace_in_line(
        &mut self,
        line: usize,
        bytes: Range<usize>,
        new: &str,
        caret: usize,
    ) -> bool {
        let text = self.doc.buffer().line_text(line).into_owned();
        if bytes.start > bytes.end
            || bytes.end > text.len()
            || !text.is_char_boundary(bytes.start)
            || !text.is_char_boundary(bytes.end)
        {
            return false;
        }
        let start = self.doc.buffer().line_start(line);
        let a = start + text[..bytes.start].chars().count();
        let b = a + text[bytes.clone()].chars().count();
        self.set_selection(a, b);
        let changed = self.apply(Cmd::Insert(new.to_owned()), None);
        let edited = format!("{}{new}{}", &text[..bytes.start], &text[bytes.end..]);
        let caret = caret.min(edited.len());
        if edited.is_char_boundary(caret) {
            let at = start + edited[..caret].chars().count();
            self.set_selection(at, at);
        }
        changed
    }

    /// Char offset of `(line, col)` (column clamped).
    pub fn offset_at(&self, line: usize, col: usize) -> usize {
        let b = self.doc.buffer();
        let line = line.min(b.len_lines() - 1);
        b.line_start(line) + col.min(b.line_len_chars(line))
    }

    fn recompute_max_line(&mut self) {
        let b = self.doc.buffer();
        self.max_line = b
            .rope()
            .lines()
            .map(|l| {
                let n = l.len_chars();
                // Exclude the line break from the width.
                if n > 0 && l.char(n - 1) == '\n' {
                    n - 1
                } else {
                    n
                }
            })
            .max()
            .unwrap_or(0);
    }

    /// Fold the document's change log into highlighter, width and find state.
    fn sync(&mut self) -> bool {
        let changes = self.doc.drain_changes();
        if changes.is_empty() {
            return false;
        }
        let mut full = false;
        for c in &changes {
            self.hl.apply_change(c);
            self.fold.apply_change(c);
            if c.new_lines > FULL_RECOMPUTE_LINES {
                full = true;
            } else {
                let b = self.doc.buffer();
                let end = (c.start_line + c.new_lines).min(b.len_lines());
                for l in c.start_line..end {
                    self.max_line = self.max_line.max(b.line_len_chars(l));
                }
            }
        }
        if full {
            self.recompute_max_line();
        }
        self.refresh_matches();
        true
    }

    /// Run an edit and report whether the text changed.
    fn edit(&mut self, f: impl FnOnce(&mut Document)) -> bool {
        let before = self.revision();
        f(&mut self.doc);
        self.sync();
        self.revision() != before
    }

    // ---- commands ------------------------------------------------------

    /// Apply a command. Returns `true` when the text changed.
    pub fn apply(&mut self, cmd: Cmd, clipboard: Option<&str>) -> bool {
        match cmd {
            Cmd::Move(m, ext) => {
                self.doc.move_cursors(m, ext);
                false
            }
            Cmd::Insert(t) => self.edit(|d| d.insert(&t)),
            Cmd::Newline => self.newline(),
            Cmd::Backspace => self.edit(|d| d.delete_backward()),
            Cmd::Delete => self.edit(|d| d.delete_forward()),
            Cmd::DeleteWord => self.edit(|d| d.delete_word_backward()),
            Cmd::SelectAll => {
                self.doc.select_all();
                false
            }
            Cmd::Undo => self.edit(|d| {
                d.undo();
            }),
            Cmd::Redo => self.edit(|d| {
                d.redo();
            }),
            Cmd::Copy => false,
            Cmd::Cut => {
                if self.selected_text().is_none() {
                    return false;
                }
                self.edit(|d| d.delete_backward())
            }
            Cmd::Paste => match clipboard {
                Some(t) => {
                    let t = t.replace("\r\n", "\n");
                    self.edit(|d| d.insert(&t))
                }
                None => false,
            },
        }
    }

    /// Text to put on the clipboard: every selection, joined by newlines.
    pub fn selected_text(&self) -> Option<String> {
        let b = self.doc.buffer();
        let parts: Vec<String> = self
            .doc
            .selections()
            .all()
            .iter()
            .filter(|s| !s.is_caret())
            .map(|s| b.slice_string(s.start()..s.end()))
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n"))
    }

    fn indent_unit(&self) -> String {
        match self.indent {
            Indent::Tab => "\t".to_owned(),
            Indent::Spaces(n) => " ".repeat(n.clamp(1, 8) as usize),
        }
    }

    /// Enter: keep the previous line's indentation, indent after an opening
    /// bracket and split an empty bracket pair onto three lines.
    fn newline(&mut self) -> bool {
        if self.doc.selections().len() != 1 {
            return self.edit(|d| d.insert("\n"));
        }
        let sel = self.doc.selections().primary();
        let b = self.doc.buffer();
        let (line, col) = {
            let p = b.position(sel.start());
            (p.line, p.col)
        };
        let before = b.line_text(line);
        let lead: String = before
            .chars()
            .take(col)
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let prev = before.chars().take(col).last();
        let next = b
            .char_at(sel.end())
            .filter(|_| sel.end() <= b.line_end(line));
        drop(before);
        let opens = matches!(prev, Some('{' | '[' | '('));
        let closes = matches!(
            (prev, next),
            (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
        );
        let unit = self.indent_unit();
        if opens && closes {
            let text = format!("\n{lead}{unit}\n{lead}");
            let changed = self.edit(|d| d.insert(&text));
            // Put the caret at the end of the middle line.
            self.doc.move_cursors(Movement::Up, false);
            self.doc.move_cursors(Movement::LineEnd, false);
            return changed;
        }
        let text = if opens {
            format!("\n{lead}{unit}")
        } else {
            format!("\n{lead}")
        };
        self.edit(|d| d.insert(&text))
    }

    /// Tab: indent the selected lines, or insert one indent unit.
    pub fn tab(&mut self) -> bool {
        let unit = self.indent_unit();
        let sel = self.doc.selections().primary();
        let b = self.doc.buffer();
        let (l0, l1) = (b.char_to_line(sel.start()), b.char_to_line(sel.end()));
        if sel.is_caret() || l0 == l1 {
            return self.edit(|d| d.insert(&unit));
        }
        self.map_lines(l0, l1, |line| format!("{unit}{line}"))
    }

    /// Shift-Tab: remove one indent unit from the selected lines.
    pub fn back_tab(&mut self) -> bool {
        let unit = self.indent_unit();
        let sel = self.doc.selections().primary();
        let b = self.doc.buffer();
        let (l0, l1) = (b.char_to_line(sel.start()), b.char_to_line(sel.end()));
        self.map_lines(l0, l1, |line| {
            if let Some(rest) = line.strip_prefix(unit.as_str()) {
                rest.to_owned()
            } else if let Some(rest) = line.strip_prefix('\t') {
                rest.to_owned()
            } else {
                let n = line
                    .chars()
                    .take_while(|c| *c == ' ')
                    .count()
                    .min(unit.len());
                line[n..].to_owned()
            }
        })
    }

    /// Rewrite whole lines `l0..=l1` as one undo step, keeping them selected.
    fn map_lines(&mut self, l0: usize, l1: usize, f: impl Fn(&str) -> String) -> bool {
        let b = self.doc.buffer();
        let start = b.line_start(l0);
        let end = b.line_end(l1);
        let old = b.slice_string(start..end);
        let new = old.split('\n').map(&f).collect::<Vec<_>>().join("\n");
        if new == old {
            return false;
        }
        let new_len = new.chars().count();
        let changed = self.edit(|d| d.replace_range(start..end, &new));
        self.doc
            .set_selections(Selections::single(Selection::new(start, start + new_len)));
        changed
    }

    /// Place a single caret (or a selection) by char offsets.
    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        self.doc
            .set_selections(Selections::single(Selection::new(anchor, head)));
    }

    /// Extend the primary selection's head (drag).
    pub fn drag_to(&mut self, head: usize) {
        let a = self.doc.selections().primary().anchor;
        self.set_selection(a, head);
    }

    /// Add a caret (alt-click).
    pub fn add_caret(&mut self, at: usize) {
        self.doc.add_cursor(at);
    }

    /// Select the word at `at`.
    pub fn select_word(&mut self, at: usize) {
        let r = self.doc.buffer().word_at(at);
        self.set_selection(r.start, r.end);
    }

    /// Select the whole line at `at` (including its break).
    pub fn select_line(&mut self, at: usize) {
        let b = self.doc.buffer();
        let line = b.char_to_line(at);
        let start = b.line_start(line);
        let end = if line + 1 < b.len_lines() {
            b.line_start(line + 1)
        } else {
            b.len_chars()
        };
        self.set_selection(start, end);
    }

    // ---- formatting ----------------------------------------------------

    /// Beautify the whole document with the current indent (one undo step). Collapsed
    /// folds are found again by their content afterwards.
    pub fn beautify(&mut self) -> Result<bool, FormatError> {
        let lang = self.lang;
        let indent = self.indent;
        self.refresh_folds();
        let anchors = match (self.fold.collapsed().is_empty(), self.folds.as_ref()) {
            (false, Some(idx)) => {
                let b = self.doc.buffer();
                self.fold.anchors(idx, |l| b.line_text(l).into_owned())
            }
            _ => Vec::new(),
        };
        let mut res = Ok(());
        let changed = self.edit(|d| res = d.beautify(lang, indent));
        if changed && !anchors.is_empty() {
            self.refresh_folds();
            if let Some(idx) = &self.folds {
                let b = self.doc.buffer();
                self.fold
                    .restore(idx, &anchors, |l| b.line_text(l).into_owned());
            }
        }
        res.map(|_| changed)
    }

    // ---- folding -------------------------------------------------------

    /// Rebuild the fold index if the text changed since it was built.
    fn refresh_folds(&mut self) {
        let rev = self.revision();
        if self.folds_rev == Some(rev) {
            return;
        }
        self.folds_rev = Some(rev);
        let n = self.line_count();
        self.folds = if self.lang == Language::Text || !(3..=FOLD_MAX_LINES).contains(&n) {
            None
        } else {
            let text = self.text();
            let idx = FoldIndex::from_lines(text.lines(), self.lang);
            (!idx.all().is_empty()).then_some(idx)
        };
        match &self.folds {
            Some(idx) => self.fold.retain_valid(idx),
            None => self.fold.expand_all(),
        }
    }

    /// Fold ranges of the current text (`None`: plain text or nothing to fold).
    pub fn fold_index(&mut self) -> Option<&FoldIndex> {
        self.refresh_folds();
        self.folds.as_ref()
    }

    /// Collapsed folds.
    pub fn fold_state(&self) -> &FoldState {
        &self.fold
    }

    /// Range starting on `line`, if any.
    pub fn fold_at(&mut self, line: usize) -> Option<FoldRange> {
        self.fold_index()?.range_at(line)
    }

    /// Fold or unfold the range starting on `line`; the caret leaves the hidden lines.
    pub fn toggle_fold(&mut self, line: usize) {
        self.refresh_folds();
        if let Some(idx) = &self.folds {
            self.fold.toggle(idx, line);
            self.caret_out_of_folds();
        }
    }

    /// Collapse every outermost range.
    pub fn fold_all(&mut self) {
        self.refresh_folds();
        if let Some(idx) = &self.folds {
            self.fold.fold_all(idx);
            self.caret_out_of_folds();
        }
    }

    /// Expand everything.
    pub fn unfold_all(&mut self) {
        self.fold.expand_all();
    }

    /// Show `level` levels of nesting.
    pub fn fold_level(&mut self, level: usize) {
        self.refresh_folds();
        if let Some(idx) = &self.folds {
            self.fold.fold_to_level(idx, level);
            self.caret_out_of_folds();
        }
    }

    /// Fold the innermost range around the caret, or unfold the one starting there.
    pub fn fold_at_caret(&mut self) {
        let line = self.caret().0;
        self.refresh_folds();
        let Some(idx) = &self.folds else { return };
        if self.fold.is_collapsed(line) {
            self.fold.expand(line);
        } else if let Some(r) = idx.enclosing(line) {
            self.fold.collapse(r);
            self.caret_out_of_folds();
        }
    }

    /// Open any fold hiding `line` (the caret or a find match went there).
    pub fn reveal_line(&mut self, line: usize) -> bool {
        self.fold.reveal(line)
    }

    /// Visible rows (lines minus folded ones).
    pub fn visible_rows(&self) -> usize {
        self.fold.visible_rows(self.line_count())
    }

    /// A caret inside a collapsed fold moves to the fold's first line.
    fn caret_out_of_folds(&mut self) {
        let (line, _) = self.caret();
        if !self.fold.is_hidden(line) {
            return;
        }
        let start = self.fold.row_to_line(self.fold.line_to_row(line));
        let at = self.offset_at(start, self.line_chars(start));
        self.set_selection(at, at);
    }

    /// Minify the whole document (one undo step).
    pub fn minify(&mut self) -> Result<bool, FormatError> {
        let lang = self.lang;
        let mut res = Ok(());
        let changed = self.edit(|d| res = d.minify(lang));
        res.map(|_| changed)
    }

    // ---- find / replace -----------------------------------------------

    /// Set the pattern and options; recomputes matches.
    pub fn set_find(&mut self, pattern: &str, opts: FindOptionsState) {
        let scope_on = opts.in_selection;
        if scope_on && (!self.find.opts.in_selection || self.find.scope.is_none()) {
            let sc: Vec<Range<usize>> = self
                .doc
                .selections()
                .all()
                .iter()
                .filter(|s| !s.is_caret())
                .map(|s| s.start()..s.end())
                .collect();
            self.find.scope = (!sc.is_empty()).then_some(sc);
        } else if !scope_on {
            self.find.scope = None;
        }
        self.find.pattern = pattern.to_owned();
        self.find.opts = opts;
        self.rebuild_query();
    }

    fn rebuild_query(&mut self) {
        self.find.error = None;
        self.find.query = None;
        self.find.matches.clear();
        self.find.capped = false;
        if self.find.pattern.is_empty() {
            return;
        }
        match FindQuery::new(
            &self.find.pattern,
            self.find.opts.to_opts(),
            self.find.scope.clone(),
        ) {
            Ok(q) => {
                self.find.query = Some(q);
                self.refresh_matches();
            }
            Err(FindError::EmptyPattern) => {}
            Err(e) => self.find.error = Some(e.to_string()),
        }
    }

    fn refresh_matches(&mut self) {
        let Some(q) = &self.find.query else { return };
        let v = q.first_matches(self.doc.buffer(), MAX_MATCHES + 1);
        self.find.capped = v.len() > MAX_MATCHES;
        self.find.matches = v.into_iter().take(MAX_MATCHES).collect();
    }

    /// Drop the query (find bar closed).
    pub fn clear_find(&mut self) {
        self.find = FindState::default();
    }

    /// Select the next match; returns its char range.
    pub fn find_next(&mut self) -> Option<Match> {
        let q = self.find.query.clone()?;
        self.doc.find_next(&q)
    }

    /// Select the previous match.
    pub fn find_prev(&mut self) -> Option<Match> {
        let q = self.find.query.clone()?;
        self.doc.find_prev(&q)
    }

    /// Replace the current match and select the next. `true` if text changed.
    pub fn replace_next(&mut self, replacement: &str) -> bool {
        let Some(q) = self.find.query.clone() else {
            return false;
        };
        let before = self.revision();
        self.doc.replace_next(&q, replacement);
        self.sync();
        self.revision() != before
    }

    /// Replace every match in one undo step; returns how many.
    pub fn replace_all(&mut self, replacement: &str) -> usize {
        let Some(q) = self.find.query.clone() else {
            return 0;
        };
        let mut n = 0;
        self.edit(|d| n = d.replace_all(&q, replacement));
        n
    }

    /// `"3 of 12"`, `"No results"`, the regex error, or empty.
    pub fn find_status(&self) -> String {
        if let Some(e) = &self.find.error {
            return e.clone();
        }
        if self.find.pattern.is_empty() {
            return String::new();
        }
        let n = self.find.matches.len();
        if n == 0 {
            return "No results".to_owned();
        }
        let total = if self.find.capped {
            format!("{MAX_MATCHES}+")
        } else {
            n.to_string()
        };
        let p = self.doc.selections().primary();
        let cur = self
            .find
            .matches
            .binary_search_by_key(&p.start(), |m| m.start)
            .ok()
            .filter(|&i| self.find.matches[i].end == p.end());
        match cur {
            Some(i) => format!("{} of {total}", i + 1),
            None => format!("{total} matches"),
        }
    }

    // ---- drawing helpers ----------------------------------------------

    /// Line `line`, columns `c0..c1`, with token runs.
    pub fn render_line(&mut self, line: usize, c0: usize, c1: usize) -> RenderLine {
        let b = self.doc.buffer();
        if line >= b.len_lines() {
            return RenderLine::default();
        }
        let len = b.line_len_chars(line);
        let (c0, c1) = (c0.min(len), c1.min(len));
        if c0 >= c1 {
            return RenderLine::default();
        }
        if len > HIGHLIGHT_MAX_LINE {
            let ls = b.line_start(line);
            let raw = b.slice_string(ls + c0..ls + c1);
            return RenderLine {
                text: raw.replace(['\t', '\r'], " "),
                runs: Vec::new(),
            };
        }
        let toks: Vec<Token> = self.hl.tokens_for_line(self.doc.buffer(), line);
        let text = self.doc.buffer().line_text(line);
        let (b0, b1) = byte_window(&text, c0, c1);
        let out = text[b0..b1].replace(['\t', '\r'], " ");
        let runs = toks
            .iter()
            .filter_map(|t| {
                let (s, e) = (t.start.max(b0), t.end.min(b1));
                (s < e).then(|| (s - b0..e - b0, t.class))
            })
            .collect();
        RenderLine { text: out, runs }
    }

    /// Selection extents on `line`, in columns.
    pub fn selection_spans(&self, line: usize) -> Vec<LineSpan> {
        let b = self.doc.buffer();
        if line >= b.len_lines() {
            return Vec::new();
        }
        let (ls, le) = (b.line_start(line), b.line_end(line));
        self.doc
            .selections()
            .all()
            .iter()
            .filter(|s| !s.is_caret() && s.start() <= le && s.end() > ls)
            .filter_map(|s| {
                let through_eol = s.end() > le && line + 1 < b.len_lines();
                let from = s.start().max(ls) - ls;
                let to = s.end().min(le) - ls;
                (to > from || through_eol).then_some(LineSpan {
                    from,
                    to,
                    through_eol,
                })
            })
            .collect()
    }

    /// Caret columns on `line`.
    pub fn carets_on(&self, line: usize) -> Vec<usize> {
        let b = self.doc.buffer();
        if line >= b.len_lines() {
            return Vec::new();
        }
        let (ls, le) = (b.line_start(line), b.line_end(line));
        self.doc
            .selections()
            .all()
            .iter()
            .filter(|s| s.head >= ls && s.head <= le)
            .map(|s| s.head - ls)
            .collect()
    }

    /// Find matches on `line`, in columns, with whether each is the current one.
    pub fn match_spans(&self, line: usize) -> Vec<(LineSpan, bool)> {
        let b = self.doc.buffer();
        if self.find.matches.is_empty() || line >= b.len_lines() {
            return Vec::new();
        }
        let (ls, le) = (b.line_start(line), b.line_end(line));
        let m = &self.find.matches;
        let first = m.partition_point(|x| x.end <= ls);
        let p = self.doc.selections().primary();
        m[first..]
            .iter()
            .take_while(|x| x.start <= le)
            .filter(|x| x.end > x.start)
            .map(|x| {
                let span = LineSpan {
                    from: x.start.max(ls) - ls,
                    to: x.end.min(le) - ls,
                    through_eol: false,
                };
                (span, x.start == p.start() && x.end == p.end())
            })
            .collect()
    }
}

/// Byte window of chars `c0..c1` in `text`.
fn byte_window(text: &str, c0: usize, c1: usize) -> (usize, usize) {
    if text.is_ascii() {
        return (c0.min(text.len()), c1.min(text.len()));
    }
    let mut it = text.char_indices().map(|(i, _)| i).chain([text.len()]);
    let b0 = it.by_ref().nth(c0).unwrap_or(text.len());
    let b1 = if c1 > c0 {
        it.nth(c1 - c0 - 1).unwrap_or(text.len())
    } else {
        b0
    };
    (b0, b1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_str(m: &mut EditorModel, s: &str) {
        for ch in s.chars() {
            if ch == '\n' {
                m.apply(Cmd::Newline, None);
            } else {
                m.apply(Cmd::Insert(ch.to_string()), None);
            }
        }
    }

    #[test]
    fn typing_backspace_undo_redo() {
        let mut m = EditorModel::new("", Language::Text);
        type_str(&mut m, "hello");
        assert_eq!(m.text(), "hello");
        assert!(m.apply(Cmd::Backspace, None));
        assert_eq!(m.text(), "hell");
        m.apply(Cmd::Undo, None);
        assert!(m.text().len() < 5);
        m.apply(Cmd::Redo, None);
        m.apply(Cmd::SelectAll, None);
        m.apply(Cmd::Insert("x".into()), None);
        assert_eq!(m.text(), "x");
    }

    #[test]
    fn newline_keeps_indent_and_splits_brackets() {
        let mut m = EditorModel::new("  a {", Language::Json);
        m.apply(Cmd::Move(Movement::DocEnd, false), None);
        m.apply(Cmd::Newline, None);
        assert_eq!(m.text(), "  a {\n    ");
        let mut m = EditorModel::new("{}", Language::Json);
        m.set_selection(1, 1);
        m.apply(Cmd::Newline, None);
        assert_eq!(m.text(), "{\n  \n}");
        assert_eq!(m.caret(), (1, 2));
    }

    #[test]
    fn tab_indents_and_outdents_selected_lines() {
        let mut m = EditorModel::new("a\nb\nc", Language::Text);
        m.set_selection(0, 5);
        assert!(m.tab());
        assert_eq!(m.text(), "  a\n  b\n  c");
        assert!(m.back_tab());
        assert_eq!(m.text(), "a\nb\nc");
        m.set_selection(0, 0);
        m.tab();
        assert_eq!(m.text(), "  a\nb\nc");
    }

    #[test]
    fn copy_cut_paste() {
        let mut m = EditorModel::new("hello world", Language::Text);
        assert!(m.selected_text().is_none());
        m.set_selection(0, 5);
        assert_eq!(m.selected_text().as_deref(), Some("hello"));
        assert!(m.apply(Cmd::Cut, None));
        assert_eq!(m.text(), " world");
        m.apply(Cmd::Paste, Some("a\r\nb"));
        assert_eq!(m.text(), "a\nb world");
    }

    #[test]
    fn find_replace_and_status() {
        let mut m = EditorModel::new("one two one two one", Language::Text);
        m.set_find("one", FindOptionsState::default());
        assert_eq!(m.find.matches.len(), 3);
        assert_eq!(m.find_status(), "3 matches");
        let first = m.find_next().unwrap();
        assert_eq!((first.start, first.end), (0, 3));
        assert_eq!(m.find_status(), "1 of 3");
        assert!(m.replace_next("1"));
        assert_eq!(m.text(), "1 two one two one");
        assert_eq!(m.replace_all("X"), 2);
        assert_eq!(m.text(), "1 two X two X");
        m.apply(Cmd::Undo, None);
        assert_eq!(m.text(), "1 two one two one");
        m.set_find(
            "(",
            FindOptionsState {
                regex: true,
                ..Default::default()
            },
        );
        assert!(m.find.error.is_some());
        m.set_find("zzz", FindOptionsState::default());
        assert_eq!(m.find_status(), "No results");
    }

    #[test]
    fn find_regex_captures_and_whole_word() {
        let mut m = EditorModel::new("id=1 id=22 pid=3", Language::Text);
        let o = FindOptionsState {
            regex: true,
            ..Default::default()
        };
        m.set_find(r"id=(\d+)", o);
        assert_eq!(m.replace_all("ID:$1"), 3);
        assert_eq!(m.text(), "ID:1 ID:22 pID:3");
        let mut m = EditorModel::new("cat concat cat", Language::Text);
        m.set_find(
            "cat",
            FindOptionsState {
                whole_word: true,
                ..Default::default()
            },
        );
        assert_eq!(m.find.matches.len(), 2);
    }

    #[test]
    fn find_in_selection_keeps_scope() {
        let mut m = EditorModel::new("a a a a", Language::Text);
        m.set_selection(0, 3);
        m.set_find(
            "a",
            FindOptionsState {
                in_selection: true,
                ..Default::default()
            },
        );
        assert_eq!(m.find.matches.len(), 2);
        m.find_next();
        // Navigating moved the selection but the scope stays.
        m.set_find(
            "a",
            FindOptionsState {
                in_selection: true,
                ..Default::default()
            },
        );
        assert_eq!(m.find.matches.len(), 2);
    }

    #[test]
    fn folds_follow_edits_levels_and_beautify() {
        let mut m = EditorModel::new(
            "{\"a\": {\"b\": [1, 2]}, \"c\": {\"d\": 1}}",
            Language::Json,
        );
        // One line: nothing to fold until it is beautified.
        assert!(m.fold_index().is_none());
        m.beautify().unwrap();
        let n = m.line_count();
        assert!(m.fold_index().is_some());
        // Level 1: the root's entries fold; "a" and "c" each become one row.
        m.fold_level(1);
        let folded: Vec<_> = m
            .fold_state()
            .collapsed()
            .iter()
            .map(|r| r.start_line)
            .collect();
        assert_eq!(folded, [1, 7]);
        assert!(m.visible_rows() < n);
        // Minify then beautify again: the folds are found by content.
        m.minify().unwrap();
        assert!(m.fold_state().collapsed().is_empty());
        m.fold_all();
        m.unfold_all();
        m.beautify().unwrap();
        m.fold_level(1);
        let anchors_before = m.fold_state().collapsed().to_vec();
        m.beautify().unwrap();
        assert_eq!(m.fold_state().collapsed(), anchors_before.as_slice());
        // Typing above a fold shifts it; the caret never sits inside a fold.
        m.set_selection(0, 0);
        m.apply(Cmd::Move(Movement::LineEnd, false), None);
        m.apply(Cmd::Newline, None);
        assert_eq!(m.fold_state().collapsed()[0].start_line, 2);
        assert!(!m.fold_state().is_hidden(m.caret().0));
        // Fold at caret folds the innermost range around it; plain text never folds.
        m.unfold_all();
        let mut t = EditorModel::new("a\nb\nc", Language::Text);
        assert!(t.fold_index().is_none());
        t.fold_all();
        assert_eq!(t.visible_rows(), 3);
    }

    #[test]
    fn beautify_json_keeps_variables_and_errors_leave_text() {
        let mut m = EditorModel::new(r#"{"id":{{id}},"a":[1,2]}"#, Language::Json);
        assert!(m.beautify().unwrap());
        assert!(m.text().contains("{{id}}"));
        assert!(m.text().lines().count() > 3);
        m.apply(Cmd::Undo, None);
        assert_eq!(m.text(), r#"{"id":{{id}},"a":[1,2]}"#);
        let mut bad = EditorModel::new("{oops", Language::Json);
        let err = bad.beautify().unwrap_err();
        assert!(err.line >= 1);
        assert_eq!(bad.text(), "{oops");
        let mut t = EditorModel::new("x", Language::Text);
        assert!(t.beautify().is_err());
    }

    #[test]
    fn render_line_windows_unicode_and_tokens() {
        let mut m = EditorModel::new("{\"k\": \"héllo wörld\"}\n", Language::Json);
        let r = m.render_line(0, 0, 100);
        assert_eq!(r.text, "{\"k\": \"héllo wörld\"}");
        assert!(r.runs.iter().any(|(_, c)| *c == TokenClass::Key));
        let w = m.render_line(0, 7, 14);
        assert_eq!(w.text, "héllo w");
        for (range, _) in &w.runs {
            assert!(w.text.is_char_boundary(range.start) && w.text.is_char_boundary(range.end));
        }
        assert_eq!(m.render_line(5, 0, 10), RenderLine::default());
        assert_eq!(m.line_count(), 2);
    }

    #[test]
    fn spans_for_selection_carets_and_matches() {
        let mut m = EditorModel::new("abc\ndef\nghi", Language::Text);
        m.set_selection(2, 9);
        assert_eq!(
            m.selection_spans(0),
            vec![LineSpan {
                from: 2,
                to: 3,
                through_eol: true
            }]
        );
        assert_eq!(
            m.selection_spans(1),
            vec![LineSpan {
                from: 0,
                to: 3,
                through_eol: true
            }]
        );
        assert_eq!(
            m.selection_spans(2),
            vec![LineSpan {
                from: 0,
                to: 1,
                through_eol: false
            }]
        );
        assert_eq!(m.carets_on(2), vec![1]);
        m.set_find("e", FindOptionsState::default());
        let ms = m.match_spans(1);
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].0.from, 1);
        assert!(m.match_spans(0).is_empty());
    }

    #[test]
    fn max_line_tracks_edits() {
        let mut m = EditorModel::new("ab\ncdef", Language::Text);
        assert_eq!(m.max_line_chars(), 4);
        m.set_selection(0, 0);
        m.apply(Cmd::Insert("0123456789".into()), None);
        assert_eq!(m.max_line_chars(), 12);
    }

    #[test]
    fn key_mapping() {
        let none = Mods::default();
        assert_eq!(
            key_command("a", Some("a"), none),
            Some(Cmd::Insert("a".into()))
        );
        assert_eq!(
            key_command(
                "left",
                None,
                Mods {
                    shift: true,
                    ..none
                }
            ),
            Some(Cmd::Move(Movement::Left, true))
        );
        assert_eq!(
            key_command("left", None, Mods { alt: true, ..none }),
            Some(Cmd::Move(Movement::WordLeft, false))
        );
        let prim = Mods {
            primary: true,
            ..none
        };
        assert_eq!(key_command("z", Some("z"), prim), Some(Cmd::Undo));
        assert_eq!(
            key_command(
                "z",
                Some("z"),
                Mods {
                    shift: true,
                    ..prim
                }
            ),
            Some(Cmd::Redo)
        );
        assert_eq!(key_command("v", Some("v"), prim), Some(Cmd::Paste));
        assert_eq!(key_command("q", Some("q"), prim), None);
        assert_eq!(key_command("enter", Some("\n"), none), Some(Cmd::Newline));
        assert_eq!(key_command("escape", None, none), None);
        assert_eq!(key_command("f1", None, none), None);
    }

    #[test]
    fn large_body_stays_fast() {
        // About 10 MB of JSON lines.
        let line = "  {\"id\": 12345, \"name\": \"item number\", \"tags\": [\"a\", \"b\"]},\n";
        let n = 10 * 1024 * 1024 / line.len();
        let mut s = String::with_capacity(n * line.len() + 4);
        s.push_str("[\n");
        for _ in 0..n {
            s.push_str(line);
        }
        s.push_str("  0\n]");
        let t0 = std::time::Instant::now();
        let mut m = EditorModel::new(&s, Language::Json);
        let build = t0.elapsed();
        assert!(m.len_bytes() > 10_000_000);

        let t1 = std::time::Instant::now();
        let last = m.line_count() - 3;
        for l in (last - 60)..last {
            let r = m.render_line(l, 0, 200);
            assert!(!r.text.is_empty());
        }
        m.set_selection(m.offset_at(n / 2, 4), m.offset_at(n / 2, 4));
        for _ in 0..20 {
            m.apply(Cmd::Insert("x".into()), None);
        }
        m.apply(Cmd::Move(Movement::PageDown(20), false), None);
        let ops = t1.elapsed();
        assert_eq!(m.text().matches('x').count(), 20);
        // Generous bounds for debug builds on shared CI machines.
        assert!(build.as_secs_f32() < 10.0, "build {build:?}");
        assert!(ops.as_secs_f32() < 5.0, "ops {ops:?}");
    }

    #[test]
    fn very_long_single_line_is_windowed() {
        let s = "a".repeat(2_000_000);
        let mut m = EditorModel::new(&s, Language::Json);
        let r = m.render_line(0, 1_000_000, 1_000_100);
        assert_eq!(r.text.len(), 100);
        assert!(r.runs.is_empty());
        assert_eq!(m.max_line_chars(), 2_000_000);
    }
}
