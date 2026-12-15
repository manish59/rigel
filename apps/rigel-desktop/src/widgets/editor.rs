//! The code editor widget (contract C2): an editable, virtualized, syntax
//! highlighted view over `rigel_app_core::editor::Document`.
//!
//! ```ignore
//! let ed = cx.new(|cx| CodeEditor::new("{}", Language::Json, cx));
//! cx.subscribe(&ed, |this, ed, _: &Edited, cx| { let t = ed.read(cx).text(); ... });
//! ed.update(cx, |e, cx| e.set_text("{\"a\": 1}", cx));
//! ```
//!
//! Only visible lines are laid out and highlighted, and long lines are
//! windowed horizontally, so a 10 MB body stays smooth. All behaviour lives in
//! [`super::editor_model`]; this file draws it and forwards input.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, Div, EventEmitter, FocusHandle, Font, FontStyle, FontWeight,
    HighlightStyle, IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollStrategy, ScrollWheelEvent, SharedString,
    StyledText, Subscription, UniformListScrollHandle, Window, actions, canvas, div, px,
    uniform_list,
};
use gpui_component::PixelsExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollbarHandle as _;
use rigel_app_core::editor::{FormatError, Indent, Language, TokenClass};
use rigel_app_core::state::RawLanguage;

use crate::panels::request::body::plan::raw_error;

use super::diagnostics::{Diag, from_format_error};
use super::editor_model::{Cmd, EditorModel, FindOptionsState, LineSpan, Mods, key_command};
use crate::theme::{Palette, editor_px, font, pal, s};
use crate::ui::icon_btn;
use crate::widgets::scroll as scrollmath;

actions!(
    rigel_editor,
    [
        EditorFind,
        EditorReplace,
        EditorFindNext,
        EditorFindPrev,
        EditorEscape,
        EditorTab,
        EditorBackTab,
        EditorBeautify,
        FoldAll,
        UnfoldAll,
        FoldLevel1,
        FoldLevel2,
        FoldLevel3,
        FoldAtCaret,
    ]
);

/// Key context of the editor.
pub const EDITOR_CTX: &str = "RigelEditor";

/// Register the editor's key bindings (called from `actions::bind`).
pub fn bind(cx: &mut gpui::App) {
    let c = Some(EDITOR_CTX);
    cx.bind_keys([
        KeyBinding::new("secondary-f", EditorFind, c),
        KeyBinding::new("secondary-alt-f", EditorReplace, c),
        KeyBinding::new("secondary-g", EditorFindNext, c),
        KeyBinding::new("secondary-shift-g", EditorFindPrev, c),
        KeyBinding::new("escape", EditorEscape, c),
        KeyBinding::new("tab", EditorTab, c),
        KeyBinding::new("shift-tab", EditorBackTab, c),
        KeyBinding::new("alt-shift-f", EditorBeautify, c),
    ]);
    // Folding: the editor and the response viewer share the keys.
    for ctx in [EDITOR_CTX, crate::actions::VIEWER_CTX] {
        let c = Some(ctx);
        cx.bind_keys([
            KeyBinding::new("secondary-alt-0", FoldAll, c),
            KeyBinding::new("secondary-alt-shift-0", UnfoldAll, c),
            KeyBinding::new("secondary-alt-1", FoldLevel1, c),
            KeyBinding::new("secondary-alt-2", FoldLevel2, c),
            KeyBinding::new("secondary-alt-3", FoldLevel3, c),
            KeyBinding::new("secondary-alt-[", FoldAtCaret, c),
        ]);
    }
}

/// Emitted whenever the text changes through user input, undo/redo,
/// replace or beautify (not for [`CodeEditor::set_text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edited;

struct FindBar {
    input: gpui::Entity<InputState>,
    replace: gpui::Entity<InputState>,
    show_replace: bool,
    _subs: [Subscription; 2],
}

/// An editable code view. See the module docs for the API.
pub struct CodeEditor {
    model: EditorModel,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    h_off: f32,
    area: Rc<Cell<Bounds<Pixels>>>,
    cw: f32,
    line_h: f32,
    gutter: f32,
    metrics_for: f32,
    /// ⌘-scroll not yet turned into a zoom step (a trackpad sends many small events).
    zoom_accum: f32,
    selecting: bool,
    find: Option<FindBar>,
    find_opts: FindOptionsState,
    error: Option<String>,
    /// Red error marks (JSON problems found live, or set by the owner, e.g. a SQL error).
    diags: Vec<Diag>,
    /// Bumped per edit so only the last debounced JSON check runs.
    check_gen: u64,
    /// Right-click menu (fold commands) position.
    menu: Option<gpui::Point<Pixels>>,
}

/// Width of the fold-arrow column.
const ARROW_W: f32 = 14.0;

impl EventEmitter<Edited> for CodeEditor {}

impl CodeEditor {
    /// Create an editor holding `text`.
    pub fn new(text: &str, lang: Language, cx: &mut Context<Self>) -> Self {
        let mut ed = Self {
            model: EditorModel::new(text, lang),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            h_off: 0.0,
            area: Rc::new(Cell::new(Bounds::default())),
            cw: 7.8,
            line_h: 19.0,
            gutter: 48.0,
            metrics_for: 0.0,
            zoom_accum: 0.0,
            selecting: false,
            find: None,
            find_opts: FindOptionsState::default(),
            error: None,
            diags: Vec::new(),
            check_gen: 0,
            menu: None,
        };
        ed.recheck_json();
        ed
    }

    /// Fold or unfold the range starting on `line`.
    pub fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) {
        self.model.toggle_fold(line);
        cx.notify();
    }

    /// Collapse every outermost range.
    pub fn fold_all(&mut self, cx: &mut Context<Self>) {
        self.model.fold_all();
        self.reveal_caret();
        cx.notify();
    }

    /// Expand everything.
    pub fn unfold_all(&mut self, cx: &mut Context<Self>) {
        self.model.unfold_all();
        self.reveal_caret();
        cx.notify();
    }

    /// Show `level` levels of nesting.
    pub fn fold_level(&mut self, level: usize, cx: &mut Context<Self>) {
        self.model.fold_level(level);
        self.reveal_caret();
        cx.notify();
    }

    /// Fold the range around the caret (or unfold the one starting there).
    pub fn fold_at_caret(&mut self, cx: &mut Context<Self>) {
        self.model.fold_at_caret();
        self.reveal_caret();
        cx.notify();
    }

    /// Collapsed folds as (start, end) lines (tests).
    #[allow(dead_code)]
    pub fn folded(&self) -> Vec<(usize, usize)> {
        self.model
            .fold_state()
            .collapsed()
            .iter()
            .map(|r| (r.start_line, r.end_line))
            .collect()
    }

    /// The whole text (copies; call on commit, not per frame).
    pub fn text(&self) -> String {
        self.model.text()
    }

    /// Replace the text from outside (forgets undo history, no `Edited`).
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.model.reset_text(text);
        self.error = None;
        self.diags.clear();
        self.recheck_json();
        self.h_off = 0.0;
        cx.notify();
    }

    /// Show red marks (replacing any), e.g. the line a database error points at.
    /// They clear on the next edit.
    pub fn set_diagnostics(&mut self, diags: Vec<Diag>, cx: &mut Context<Self>) {
        self.diags = diags;
        cx.notify();
    }

    /// Remove all red marks.
    pub fn clear_diagnostics(&mut self, cx: &mut Context<Self>) {
        if !self.diags.is_empty() {
            self.diags.clear();
            cx.notify();
        }
    }

    /// The current red marks.
    pub fn diagnostics(&self) -> &[Diag] {
        &self.diags
    }

    /// Re-check JSON now (no-op for other languages): a mark at the first error.
    /// `{{var}}` placeholders are masked by the Body panel's own check.
    fn recheck_json(&mut self) {
        if self.model.language() != Language::Json {
            return;
        }
        let text = self.model.text();
        self.diags = raw_error(RawLanguage::Json, &text)
            .and_then(|e| from_format_error(&text, &e))
            .into_iter()
            .collect();
    }

    /// Re-check JSON shortly after the last edit, off the keystroke path.
    fn schedule_json_check(&mut self, cx: &mut Context<Self>) {
        if self.model.language() != Language::Json {
            return;
        }
        self.check_gen += 1;
        let g = self.check_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            this.update(cx, |t, cx| {
                if t.check_gen == g {
                    t.recheck_json();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Switch the language (re-highlights).
    pub fn set_language(&mut self, lang: Language, cx: &mut Context<Self>) {
        if self.model.language() != lang {
            self.model.set_language(lang);
            self.diags.clear();
            self.recheck_json();
            cx.notify();
        }
    }

    /// The current language.
    pub fn language(&self) -> Language {
        self.model.language()
    }

    /// Use tabs or N spaces for Tab and beautify.
    pub fn set_indent(&mut self, indent: Indent) {
        self.model.set_indent(indent);
    }

    /// Move keyboard focus into the editor.
    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    /// The selected text (several selections joined by newlines), or `None`
    /// when nothing is selected.
    pub fn selected_text(&self) -> Option<String> {
        self.model.selected_text()
    }

    /// Select a byte range of [`CodeEditor::text`] (ignored when out of range
    /// or not on character boundaries).
    pub fn select_bytes(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let text = self.model.text();
        if range.end > text.len()
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            return;
        }
        let chars = |b: usize| text[..b].chars().count();
        self.model
            .set_selection(chars(range.start), chars(range.end));
        cx.notify();
    }

    /// Select a byte range and scroll it into view (jump to a diagnostic).
    pub fn reveal_bytes(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.select_bytes(range, cx);
        self.reveal_caret();
        cx.notify();
    }

    /// The primary caret as a byte offset into [`CodeEditor::text`].
    pub fn caret_byte(&self) -> usize {
        let head = self.model.selections().primary().head;
        let text = self.model.text();
        text.char_indices().nth(head).map_or(text.len(), |(b, _)| b)
    }

    /// Replace a byte range with `new`, leave the caret after it and emit
    /// [`Edited`]. Out-of-range or non-boundary ranges are ignored.
    pub fn replace_bytes(&mut self, range: Range<usize>, new: &str, cx: &mut Context<Self>) {
        let text = self.model.text();
        if range.start > range.end
            || range.end > text.len()
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            return;
        }
        let a = text[..range.start].chars().count();
        let b = a + text[range.start..range.end].chars().count();
        self.model.set_selection(a, b);
        let changed = self.model.apply(Cmd::Insert(new.to_owned()), None);
        self.after_input(changed, cx);
    }

    /// The caret's line, its text and the caret byte within it (see
    /// [`EditorModel::caret_line`]).
    pub fn caret_line(&self) -> (usize, String, usize) {
        self.model.caret_line()
    }

    /// Replace bytes of one line, leave the caret at byte `caret` of that line
    /// and emit [`Edited`] (see [`EditorModel::replace_in_line`]).
    pub fn replace_in_line(
        &mut self,
        line: usize,
        bytes: Range<usize>,
        new: &str,
        caret: usize,
        cx: &mut Context<Self>,
    ) {
        let changed = self.model.replace_in_line(line, bytes, new, caret);
        self.after_input(changed, cx);
    }

    /// Window-space bounds of the character cell at `(line, col)` (chars) as
    /// last laid out, or `None` when it is scrolled out of view.
    pub fn cell_bounds(&self, line: usize, col: usize) -> Option<Bounds<Pixels>> {
        let area = self.area.get();
        if area.size.width <= px(0.) {
            return None;
        }
        let x = self.gutter + col as f32 * self.cw - self.h_off;
        let row = self.model.fold_state().line_to_row(line);
        let y = row as f32 * self.line_h + self.scroll.offset().y.as_f32();
        if y < 0.0 || y + self.line_h > area.size.height.as_f32() || x < self.gutter - 1.0 {
            return None;
        }
        Some(Bounds::new(
            area.origin + gpui::point(px(x), px(y)),
            gpui::size(px(self.cw), px(self.line_h)),
        ))
    }

    /// True when the editor has keyboard focus.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Beautify the whole text (one undo step). On failure the text is
    /// untouched and the error is shown in the editor.
    pub fn beautify(&mut self, cx: &mut Context<Self>) -> Result<(), FormatError> {
        let r = self.model.beautify();
        self.after_format(r, cx)
    }

    /// Minify the whole text (one undo step).
    pub fn minify(&mut self, cx: &mut Context<Self>) -> Result<(), FormatError> {
        let r = self.model.minify();
        self.after_format(r, cx)
    }

    fn after_format(
        &mut self,
        r: Result<bool, FormatError>,
        cx: &mut Context<Self>,
    ) -> Result<(), FormatError> {
        match r {
            Ok(changed) => {
                self.error = None;
                self.diags.clear();
                if changed {
                    cx.emit(Edited);
                }
                self.reveal_caret();
                cx.notify();
                Ok(())
            }
            Err(e) => {
                self.error = Some(format!(
                    "Cannot format: line {}, column {}: {}",
                    e.line, e.column, e.message
                ));
                cx.notify();
                Err(e)
            }
        }
    }

    /// Every editor and viewer uses the app-wide size, so the zoom controls (⌘+, ⌘−, ⌘0
    /// and the toolbar) always reach it. A per-editor offset changed by ⌘-scroll used to
    /// stack on top of it, which nothing reset, so the text could stick at one size.
    fn font_px(&self) -> f32 {
        editor_px()
    }

    // ---- find bar --------------------------------------------------------

    /// Open the find bar (or refocus it), seeding it with the selection.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_bar(false, window, cx);
    }

    /// Open the find bar with the replace row.
    pub fn open_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_bar(true, window, cx);
    }

    fn open_bar(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let seed = self
            .model
            .selected_text()
            .filter(|t| !t.contains('\n') && t.len() < 200);
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
            let rep = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
            let s1 = cx.subscribe_in(
                &input,
                window,
                |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        this.set_find(&q, cx);
                    }
                    InputEvent::PressEnter { secondary } => this.step_find(!*secondary, window, cx),
                    _ => {}
                },
            );
            let s2 = cx.subscribe(&rep, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.replace_one(cx);
                }
            });
            self.find = Some(FindBar {
                input,
                replace: rep,
                show_replace: replace,
                _subs: [s1, s2],
            });
        }
        if let Some(f) = &mut self.find {
            f.show_replace |= replace;
            if let Some(t) = seed {
                f.input.update(cx, |s, cx| s.set_value(t, window, cx));
            }
            f.input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Close the find bar and return focus to the text.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            self.model.clear_find();
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn set_find(&mut self, pattern: &str, cx: &mut Context<Self>) {
        self.model.set_find(pattern, self.find_opts);
        // Jump to the first match at or after where the selection starts.
        let p = self.model.selections().primary();
        self.model.set_selection(p.start(), p.start());
        if self.model.find_next().is_some() {
            self.reveal_caret();
        }
        cx.notify();
    }

    fn toggle_opt(&mut self, f: impl FnOnce(&mut FindOptionsState), cx: &mut Context<Self>) {
        f(&mut self.find_opts);
        let pat = self.model.find.pattern.clone();
        self.model.set_find(&pat, self.find_opts);
        cx.notify();
    }

    fn step_find(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let hit = if forward {
            self.model.find_next()
        } else {
            self.model.find_prev()
        };
        if hit.is_some() {
            self.reveal_caret();
        }
        cx.notify();
    }

    fn replace_one(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &self.find else { return };
        let rep = f.replace.read(cx).value().to_string();
        if self.model.replace_next(&rep) {
            cx.emit(Edited);
        }
        self.reveal_caret();
        cx.notify();
    }

    fn replace_all(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &self.find else { return };
        let rep = f.replace.read(cx).value().to_string();
        if self.model.replace_all(&rep) > 0 {
            cx.emit(Edited);
        }
        cx.notify();
    }

    // ---- input -----------------------------------------------------------

    fn run(&mut self, cmd: Cmd, cx: &mut Context<Self>) {
        let clip = match cmd {
            Cmd::Paste => cx.read_from_clipboard().and_then(|c| c.text()),
            _ => None,
        };
        if matches!(cmd, Cmd::Copy | Cmd::Cut)
            && let Some(t) = self.model.selected_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(t));
        }
        let changed = self.model.apply(cmd, clip.as_deref());
        self.after_input(changed, cx);
    }

    fn after_input(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            self.error = None;
            self.diags.clear();
            self.schedule_json_check(cx);
            cx.emit(Edited);
        }
        self.reveal_caret();
        cx.notify();
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let m = e.keystroke.modifiers;
        let primary = m.secondary();
        let mods = Mods {
            shift: m.shift,
            alt: m.alt,
            primary,
            ctrl: m.control && !primary,
        };
        if let Some(cmd) = key_command(&e.keystroke.key, e.keystroke.key_char.as_deref(), mods) {
            cx.stop_propagation();
            self.run(cmd, cx);
        }
    }

    fn reveal_caret(&mut self) {
        let (line, col) = self.model.caret();
        self.model.reveal_line(line);
        let line = self.model.fold_state().line_to_row(line);
        let area = self.area.get();
        let view_h = area.size.height.as_f32();
        let top = line as f32 * self.line_h;
        let off = -self.scroll.offset().y.as_f32();
        if view_h > 0.0 {
            if top < off {
                self.scroll.scroll_to_item_strict(line, ScrollStrategy::Top);
            } else if top + self.line_h > off + view_h {
                self.scroll
                    .scroll_to_item_strict(line, ScrollStrategy::Bottom);
            }
        } else {
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
        let view_w = (area.size.width.as_f32() - self.gutter).max(80.0);
        let x = col as f32 * self.cw;
        if x < self.h_off {
            self.h_off = (x - 24.0).max(0.0);
        } else if x + self.cw > self.h_off + view_w - 16.0 {
            self.h_off = x + self.cw - view_w + 48.0;
        }
    }

    // ---- geometry --------------------------------------------------------

    /// Char offset under a window point.
    fn offset_at_point(&self, pt: gpui::Point<Pixels>) -> usize {
        let b = self.area.get();
        let n = self.model.line_count();
        let y = (pt.y - b.origin.y).as_f32() - self.scroll.offset().y.as_f32();
        let rows = self.model.visible_rows().max(1);
        let row = ((y / self.line_h).floor().max(0.0) as usize).min(rows - 1);
        let line = self.model.fold_state().row_to_line(row).min(n - 1);
        let x = (pt.x - b.origin.x).as_f32() - self.gutter + self.h_off;
        let col = (x / self.cw).round().max(0.0) as usize;
        self.model.offset_at(line, col)
    }

    fn max_h_off(&self) -> f32 {
        let view_w = self.area.get().size.width.as_f32() - self.gutter;
        (self.model.max_line_chars() as f32 * self.cw - view_w + 24.0).max(0.0)
    }

    fn measure(&mut self, window: &mut Window) {
        let size = self.font_px();
        if self.metrics_for == size {
            return;
        }
        let ts = window.text_system();
        let f = Font {
            family: font::MONO.into(),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let id = ts.resolve_font(&f);
        self.cw = ts
            .advance(id, px(size), 'm')
            .map(|a| a.width.as_f32())
            .unwrap_or(size * 0.6);
        self.line_h = (size * 1.5).round();
        self.metrics_for = size;
    }

    // ---- drawing ---------------------------------------------------------

    fn line_el(&mut self, ix: usize, v: &View, focused: bool, cx: &mut Context<Self>) -> Div {
        let p = v.p;
        let rl = self.model.render_line(ix, v.col0, v.col0 + v.view_cols);
        let rect = |span: LineSpan, extra_eol: bool| {
            let from = span.from as f32 - v.col0 as f32;
            let w = (span.to - span.from) as f32
                + if extra_eol && span.through_eol {
                    1.0
                } else {
                    0.0
                };
            div()
                .absolute()
                .top_0()
                .h(px(v.line_h))
                .left(px(from * v.cw - v.shift))
                .w(px(w * v.cw))
        };
        let mut content = div()
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .font_family(font::MONO)
            .text_size(px(v.size));

        for (span, current) in self.model.match_spans(ix) {
            content = content.child(
                rect(span, false)
                    .rounded(px(2.))
                    .bg(p.c(p.warn).opacity(if current { 0.6 } else { 0.28 })),
            );
        }
        for (di, d) in self.diags.iter().enumerate().filter(|(_, d)| d.line == ix) {
            if d.col + d.len <= v.col0 || d.col >= v.col0 + v.view_cols {
                continue;
            }
            let from = d.col as f32 - v.col0 as f32;
            let tip = d.message.clone();
            content = content.child(
                div()
                    .id(("editor-diag", di))
                    .absolute()
                    .top_0()
                    .h(px(v.line_h))
                    .left(px(from * v.cw - v.shift))
                    .w(px(d.len.max(1) as f32 * v.cw))
                    .bg(p.c(p.err).opacity(0.14))
                    .border_b_2()
                    .border_color(p.c(p.err))
                    .tooltip(crate::ui::tip(tip)),
            );
        }
        for span in self.model.selection_spans(ix) {
            content = content.child(rect(span, true).bg(p.c(p.selection).opacity(0.45)));
        }
        let highlights: Vec<(Range<usize>, HighlightStyle)> = rl
            .runs
            .iter()
            .map(|(r, c)| {
                (
                    r.clone(),
                    HighlightStyle {
                        color: Some(p.c(class_color(&p, *c))),
                        ..Default::default()
                    },
                )
            })
            .collect();
        content = content.child(
            div()
                .absolute()
                .top_0()
                .left(px(-v.shift))
                .whitespace_nowrap()
                .text_color(p.c(p.text))
                .child(StyledText::new(SharedString::from(rl.text)).with_highlights(highlights)),
        );
        for col in self.model.carets_on(ix) {
            if col >= v.col0 && col <= v.col0 + v.view_cols {
                content = content.child(
                    div()
                        .absolute()
                        .top(px(1.))
                        .h(px(v.line_h - 2.))
                        .left(px((col - v.col0) as f32 * v.cw - v.shift))
                        .w(px(if focused { 2. } else { 1. }))
                        .bg(p.c(p.accent).opacity(if focused { 1.0 } else { 0.5 })),
                );
            }
        }
        let current_line = v.caret_line == ix;
        let closed = self.model.fold_state().is_collapsed(ix);
        let fold = if v.folds {
            self.model.fold_at(ix)
        } else {
            None
        };
        if let Some(r) = fold.filter(|_| closed) {
            let x = (self.model.line_chars(ix) as f32 - v.col0 as f32) * v.cw - v.shift + 8.0;
            content = content.child(
                div()
                    .id(("editor-fold-more", ix))
                    .absolute()
                    .top(px(2.))
                    .left(px(x))
                    .h(px(v.line_h - 4.))
                    .px(px(5.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .bg(p.c(p.raised))
                    .text_size(px(v.size - 1.))
                    .text_color(p.c(p.muted))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(ix, cx)))
                    .child(format!("\u{22ef} {} lines", r.end_line - r.start_line)),
            );
        }
        let arrow = fold.map(|_| {
            div()
                .id(("editor-fold", ix))
                .cursor_pointer()
                .text_size(px(v.size - 2.))
                .text_color(p.c(if closed { p.accent } else { p.faint }))
                .hover(move |st| st.text_color(p.c(p.text)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(ix, cx)))
                .child(if closed { "\u{25b8}" } else { "\u{25be}" })
        });
        let arrow_w = if v.folds { ARROW_W } else { 0.0 };
        div()
            .flex()
            .h(px(v.line_h))
            .w_full()
            .child(
                div()
                    .w(px(v.gutter - arrow_w))
                    .flex_none()
                    .pr(px(if v.folds { 4. } else { 14. }))
                    .text_right()
                    .font_family(font::MONO)
                    .text_size(px(v.size))
                    .text_color(if current_line {
                        p.c(p.muted)
                    } else {
                        p.c(p.faint)
                    })
                    .child((ix + 1).to_string()),
            )
            .when(v.folds, |d| {
                d.child(
                    div()
                        .w(px(arrow_w))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .children(arrow),
                )
            })
            .child(content)
    }

    /// The right-click menu: Fold all / Unfold all / Fold to level 1-3.
    fn fold_menu(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let pos = self.menu?;
        let item = |ix: usize, text: &'static str, key: &'static str| {
            crate::ui::menu_item(("editor-fold-menu", ix), None, text, Some(key), false, p)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let menu = div()
            .id("editor-fold-menu")
            .w(s(230.))
            .p(s(4.))
            .rounded(s(crate::theme::radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|t, _, _, cx| {
                t.menu = None;
                cx.notify();
            }))
            .child(
                item(0, "Fold all", "\u{2325}\u{2318}0").on_click(cx.listener(|t, _, _, cx| {
                    t.menu = None;
                    t.fold_all(cx);
                })),
            )
            .child(
                item(1, "Unfold all", "\u{21e7}\u{2325}\u{2318}0").on_click(cx.listener(
                    |t, _, _, cx| {
                        t.menu = None;
                        t.unfold_all(cx);
                    },
                )),
            )
            .child(
                item(2, "Fold to level 1", "\u{2325}\u{2318}1").on_click(cx.listener(
                    |t, _, _, cx| {
                        t.menu = None;
                        t.fold_level(1, cx);
                    },
                )),
            )
            .child(
                item(3, "Fold to level 2", "\u{2325}\u{2318}2").on_click(cx.listener(
                    |t, _, _, cx| {
                        t.menu = None;
                        t.fold_level(2, cx);
                    },
                )),
            )
            .child(
                item(4, "Fold to level 3", "\u{2325}\u{2318}3").on_click(cx.listener(
                    |t, _, _, cx| {
                        t.menu = None;
                        t.fold_level(3, cx);
                    },
                )),
            );
        // gpui-component's nesting-safe layer (never `gpui::deferred`: GitHub #13).
        Some(
            gpui_component::layer::deferred(
                gpui::anchored().position(pos).snap_to_window().child(menu),
            )
            .into_any_element(),
        )
    }
}

/// Per-frame drawing parameters shared by all visible lines.
struct View {
    p: Palette,
    gutter: f32,
    cw: f32,
    line_h: f32,
    size: f32,
    col0: usize,
    shift: f32,
    view_cols: usize,
    caret_line: usize,
    /// The text has fold ranges (draw the arrow column).
    folds: bool,
}

fn class_color(p: &Palette, c: TokenClass) -> u32 {
    match c {
        TokenClass::Key => p.tok_key,
        TokenClass::String => p.tok_str,
        TokenClass::Number => p.tok_num,
        TokenClass::Literal => p.tok_lit,
        TokenClass::Keyword => p.violet,
        TokenClass::Comment => p.faint,
        TokenClass::Punct => p.tok_punct,
        TokenClass::Variable => p.accent,
        TokenClass::Error => p.err,
        TokenClass::Tag => p.info,
        TokenClass::Attr => p.tok_num,
    }
}

/// A passive scroll thumb (see `panels::response::viewer`).
fn thumb_v(scroll: &UniformListScrollHandle, view: f32, p: Palette) -> Option<Div> {
    let content = scroll.content_size().height.as_f32();
    if view <= 0.0 || content <= view {
        return None;
    }
    let h = scrollmath::thumb_len(view, content, 28.0);
    let y = scrollmath::thumb_offset(-scroll.offset().y.as_f32(), content - view, view, h);
    Some(
        div()
            .absolute()
            .right(px(3.))
            .top(px(y))
            .w(px(6.))
            .h(px(h))
            .rounded_full()
            .bg(p.c(p.text).opacity(0.18)),
    )
}

fn toggle_btn(
    id: &'static str,
    glyph: &'static str,
    tip: &'static str,
    on: bool,
    p: Palette,
) -> gpui::Stateful<Div> {
    icon_btn(id, glyph, tip, p).when(on, move |d| {
        d.bg(p.c(p.raised))
            .text_color(p.c(p.text))
            .border_color(p.c(p.accent))
    })
}

impl Render for CodeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        self.measure(window);
        let size = self.font_px();
        let n = self.model.line_count();
        let digits = n.to_string().len().max(2);
        let has_folds = self.model.fold_index().is_some();
        let rows = self.model.visible_rows();
        self.gutter = digits as f32 * self.cw + 30.0 + if has_folds { ARROW_W } else { 0.0 };
        let area_w = self.area.get().size.width.as_f32();
        let area_w = if area_w > 0.0 { area_w } else { 1600.0 };
        let view_cols = ((area_w - self.gutter) / self.cw).ceil() as usize + 2;
        self.h_off = self.h_off.min(self.max_h_off()).max(0.0);
        let col0 = (self.h_off / self.cw).floor() as usize;
        let view = Rc::new(View {
            p,
            gutter: self.gutter,
            cw: self.cw,
            line_h: self.line_h,
            size,
            col0,
            shift: self.h_off - col0 as f32 * self.cw,
            view_cols,
            caret_line: self.model.caret().0,
            folds: has_folds,
        });
        let focused = self.focus.is_focused(window);

        let list = uniform_list(
            "editor-lines",
            rows,
            cx.processor(move |this: &mut Self, range: Range<usize>, _w, cx| {
                range
                    .map(|row| {
                        let ix = this.model.fold_state().row_to_line(row);
                        this.line_el(ix, &view, focused, cx)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .size_full();
        let list = scrollmath::vertical_only(list);

        let area = self.area.clone();
        let h_thumb = {
            let view_w = area_w - self.gutter;
            let content_w = self.model.max_line_chars() as f32 * self.cw;
            (content_w > view_w && view_w > 0.0).then(|| {
                let w = scrollmath::thumb_len(view_w, content_w, 28.0);
                let x = self.gutter
                    + scrollmath::thumb_offset(
                        self.h_off,
                        (content_w - view_w + 24.0).max(1.0),
                        view_w,
                        w,
                    );
                div()
                    .absolute()
                    .bottom(px(3.))
                    .left(px(x))
                    .h(px(6.))
                    .w(px(w))
                    .rounded_full()
                    .bg(p.c(p.text).opacity(0.18))
            })
        };

        let find_bar = self.find.as_ref().map(|f| {
            let status = self.model.find_status();
            let opts = self.find_opts;
            let field = |input: &gpui::Entity<InputState>| {
                div()
                    .flex_1()
                    .max_w(s(320.))
                    .h(s(26.))
                    .px(s(8.))
                    .rounded(s(6.))
                    .bg(p.c(p.bg))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(
                        Input::new(input)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false),
                    )
            };
            let row = || {
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(6.))
                    .h(s(34.))
                    .px(s(10.))
            };
            let mut bar =
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        row()
                            .child(field(&f.input))
                            .child(
                                toggle_btn("ed-case", "Aa", "Match case", opts.match_case, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_opt(|o| o.match_case = !o.match_case, cx)
                                    })),
                            )
                            .child(
                                toggle_btn("ed-word", "W", "Whole word", opts.whole_word, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_opt(|o| o.whole_word = !o.whole_word, cx)
                                    })),
                            )
                            .child(
                                toggle_btn("ed-regex", ".*", "Regular expression", opts.regex, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_opt(|o| o.regex = !o.regex, cx)
                                    })),
                            )
                            .child(
                                toggle_btn("ed-sel", "Sel", "In selection", opts.in_selection, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_opt(|o| o.in_selection = !o.in_selection, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .min_w(s(80.))
                                    .text_size(s(font::S))
                                    .text_color(if self.model.find.error.is_some() {
                                        p.c(p.err)
                                    } else {
                                        p.c(p.muted)
                                    })
                                    .child(status),
                            )
                            .child(
                                icon_btn("ed-prev", "↑", "Previous match (⇧⌘G)", p).on_click(
                                    cx.listener(|this, _, w, cx| this.step_find(false, w, cx)),
                                ),
                            )
                            .child(icon_btn("ed-next", "↓", "Next match (⌘G)", p).on_click(
                                cx.listener(|this, _, w, cx| this.step_find(true, w, cx)),
                            ))
                            .child(
                                icon_btn("ed-repl", "⇄", "Toggle replace (⌥⌘F)", p).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(f) = &mut this.find {
                                            f.show_replace = !f.show_replace;
                                        }
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                icon_btn("ed-close", "✕", "Close (Esc)", p)
                                    .on_click(cx.listener(|this, _, w, cx| this.close_find(w, cx))),
                            ),
                    );
            if f.show_replace {
                bar = bar.child(
                    row()
                        .child(field(&f.replace))
                        .child(
                            icon_btn("ed-rep1", "Replace", "Replace this match", p)
                                .on_click(cx.listener(|this, _, _, cx| this.replace_one(cx))),
                        )
                        .child(
                            icon_btn("ed-repall", "Replace all", "Replace every match", p)
                                .on_click(cx.listener(|this, _, _, cx| this.replace_all(cx))),
                        ),
                );
            }
            bar
        });

        let (cl, cc) = self.model.caret();
        let status = format!(
            "Ln {}, Col {}  ·  {} lines  ·  {}",
            cl + 1,
            cc + 1,
            n,
            crate::model::human_size(self.model.len_bytes() as u64)
        );

        crate::qa::idiv(("code-editor", cx.entity_id().as_u64() as usize))
            .flex()
            .flex_col()
            .size_full()
            .key_context(EDITOR_CTX)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| this.on_key(e, w, cx)))
            .on_action(cx.listener(|this, _: &EditorFind, w, cx| this.open_find(w, cx)))
            .on_action(cx.listener(|this, _: &EditorReplace, w, cx| this.open_replace(w, cx)))
            .on_action(cx.listener(|this, _: &EditorFindNext, w, cx| this.step_find(true, w, cx)))
            .on_action(cx.listener(|this, _: &EditorFindPrev, w, cx| this.step_find(false, w, cx)))
            .on_action(cx.listener(|this, _: &EditorEscape, w, cx| {
                if this.find.is_some() {
                    this.close_find(w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &EditorTab, w, cx| {
                if this.focus.is_focused(w) {
                    let c = this.model.tab();
                    this.after_input(c, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &EditorBackTab, w, cx| {
                if this.focus.is_focused(w) {
                    let c = this.model.back_tab();
                    this.after_input(c, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &EditorBeautify, _, cx| {
                let _ = this.beautify(cx);
            }))
            .on_action(cx.listener(|this, _: &FoldAll, _, cx| this.fold_all(cx)))
            .on_action(cx.listener(|this, _: &UnfoldAll, _, cx| this.unfold_all(cx)))
            .on_action(cx.listener(|this, _: &FoldLevel1, _, cx| this.fold_level(1, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel2, _, cx| this.fold_level(2, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel3, _, cx| this.fold_level(3, cx)))
            .on_action(cx.listener(|this, _: &FoldAtCaret, _, cx| this.fold_at_caret(cx)))
            .children(find_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            let at = this.offset_at_point(e.position);
                            match e.click_count {
                                2 => this.model.select_word(at),
                                n if n >= 3 => this.model.select_line(at),
                                _ if e.modifiers.alt => this.model.add_caret(at),
                                _ if e.modifiers.shift => this.model.drag_to(at),
                                _ => this.model.set_selection(at, at),
                            }
                            this.selecting = true;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            if this.model.fold_index().is_some() {
                                this.menu = Some(e.position);
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                        if this.selecting && e.dragging() {
                            let at = this.offset_at_point(e.position);
                            this.model.drag_to(at);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, _| this.selecting = false),
                    )
                    .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, window, cx| {
                        let d = e.delta.pixel_delta(px(this.line_h));
                        if e.modifiers.secondary() {
                            // ⌘-scroll is the app's zoom, one step per wheel notch.
                            let n = zoom_steps(&mut this.zoom_accum, d.y.as_f32(), this.line_h);
                            for _ in 0..n.unsigned_abs() {
                                if n > 0 {
                                    window.dispatch_action(Box::new(crate::actions::ZoomIn), cx);
                                } else {
                                    window.dispatch_action(Box::new(crate::actions::ZoomOut), cx);
                                }
                            }
                            cx.stop_propagation();
                            return;
                        }
                        this.zoom_accum = 0.0;
                        if let Some(amount) = scrollmath::wheel_horizontal(
                            d.x.as_f32(),
                            d.y.as_f32(),
                            e.modifiers.shift,
                        ) {
                            this.h_off =
                                scrollmath::scrolled_h_off(this.h_off, amount, this.max_h_off());
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        canvas(move |b, _, _| area.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(list)
                    .children(thumb_v(
                        &self.scroll,
                        self.area.get().size.height.as_f32(),
                        p,
                    ))
                    .children(h_thumb),
            )
            .children(
                self.error
                    .clone()
                    .or_else(|| {
                        self.diags
                            .first()
                            .map(|d| format!("Line {}: {}", d.line + 1, d.message))
                    })
                    .map(|e| {
                        div()
                            .flex_none()
                            .px(s(10.))
                            .py(s(4.))
                            .border_t_1()
                            .border_color(p.c(p.border))
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .child(e)
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(s(22.))
                    .px(s(10.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(status),
            )
            .children(self.fold_menu(p, cx))
    }
}

/// Zoom steps for a ⌘-scroll of `dy` px, carrying the remainder in `accum`: one step per
/// `step` px (a wheel notch), however many small events a trackpad splits it into.
fn zoom_steps(accum: &mut f32, dy: f32, step: f32) -> i32 {
    let step = step.max(1.0);
    if !dy.is_finite() {
        return 0;
    }
    if (*accum > 0.0 && dy < 0.0) || (*accum < 0.0 && dy > 0.0) {
        *accum = 0.0;
    }
    *accum += dy;
    let n = (*accum / step).trunc();
    *accum -= n * step;
    n.clamp(-4.0, 4.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trackpad's many small ⌘-scroll events make one zoom step per notch, not one per
    /// event, and reversing direction starts again from zero.
    #[test]
    fn scroll_zoom_steps_per_notch() {
        let mut acc = 0.0;
        let steps: i32 = (0..20).map(|_| zoom_steps(&mut acc, 2.0, 20.0)).sum();
        assert_eq!(steps, 2);
        assert_eq!(zoom_steps(&mut acc, -20.0, 20.0), -1);
        let mut acc = 0.0;
        assert_eq!(zoom_steps(&mut acc, 400.0, 20.0), 4, "one fling is capped");
        assert_eq!(zoom_steps(&mut acc, f32::NAN, 20.0), 0);
    }

    #[gpui::test]
    fn json_errors_get_a_red_mark_and_placeholders_do_not(cx: &mut gpui::TestAppContext) {
        let ed = cx.new(|cx| CodeEditor::new("{\"a\": 1,,}", Language::Json, cx));
        ed.read_with(cx, |e, _| {
            assert_eq!(e.diagnostics().len(), 1);
            assert_eq!(e.diagnostics()[0].line, 0);
        });
        ed.update(cx, |e, cx| e.set_text("{\"a\": {{n}}, \"b\": 2}", cx));
        ed.read_with(cx, |e, _| assert!(e.diagnostics().is_empty()));
        ed.update(cx, |e, cx| e.set_text("{\n  \"a\": [1,\n}", cx));
        ed.read_with(cx, |e, _| assert_eq!(e.diagnostics().len(), 1));
        // Other languages are never judged; owners can set and clear marks.
        ed.update(cx, |e, cx| e.set_language(Language::Text, cx));
        ed.read_with(cx, |e, _| assert!(e.diagnostics().is_empty()));
        ed.update(cx, |e, cx| {
            e.set_diagnostics(
                vec![Diag {
                    line: 0,
                    col: 0,
                    len: 1,
                    message: "x".into(),
                }],
                cx,
            )
        });
        ed.read_with(cx, |e, _| assert_eq!(e.diagnostics().len(), 1));
        ed.update(cx, |e, cx| e.clear_diagnostics(cx));
        ed.read_with(cx, |e, _| assert!(e.diagnostics().is_empty()));
    }
}
