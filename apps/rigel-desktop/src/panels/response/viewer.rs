//! The virtualized text viewer: only visible lines are laid out and
//! highlighted, long lines are windowed horizontally (only visible columns
//! are shaped), with mouse text selection and in-document find, and folding
//! (JSON by brackets, XML/HTML by tags, YAML by indentation) with fold arrows,
//! Fold all / Unfold all / fold to level 1-3 (keys and the right-click menu).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, Div, FocusHandle, Font, FontStyle, FontWeight, HighlightStyle,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollStrategy,
    ScrollWheelEvent, SharedString, StyledText, Subscription, UniformListScrollHandle, Window,
    canvas, div, px, uniform_list,
};
use gpui_component::PixelsExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollbarHandle as _;
use rigel_app_core::editor::{FoldIndex, FoldState, Language};

use crate::actions::{FindNext, FindPrev, VIEWER_CTX, ViewerCopy, ViewerSelectAll};
use crate::exec::runtime;
use crate::json::{Doc, FindOpts, Pos, Tok, tokens};
use crate::theme::{Palette, editor_px, font, pal, s};
use crate::ui::icon_btn;
use crate::widgets::editor::{FoldAll, FoldAtCaret, FoldLevel1, FoldLevel2, FoldLevel3, UnfoldAll};
use crate::widgets::scroll as scrollmath;

/// Documents with more lines than this are not indexed for folding.
const FOLD_MAX_LINES: usize = 2_000_000;

/// Lines longer than this are not syntax highlighted (tokenizing needs the
/// whole line for correct string state).
const HIGHLIGHT_MAX_LINE: usize = 4096;
/// Find stops collecting after this many matches.
const MAX_MATCHES: usize = 50_000;

struct Find {
    input: Entity<InputState>,
    query: String,
    matches: Arc<Vec<(usize, usize, usize)>>,
    cur: usize,
    opts: FindOpts,
    /// Invalid regex message, when the query does not compile.
    error: Option<String>,
    _sub: Subscription,
}

/// A first page shown while the whole document is indexed in the background.
#[derive(Clone)]
pub struct Pending {
    /// Estimated line count of the whole document (sizes the scrollbar).
    pub lines: usize,
    /// Work done so far, in the units of `total`.
    pub done: Arc<std::sync::atomic::AtomicU64>,
    /// Work in all (0: unknown).
    pub total: u64,
}

impl Pending {
    /// Percent done (0-99 while running).
    pub fn percent(&self) -> u64 {
        if self.total == 0 {
            return 0;
        }
        (self.done.load(std::sync::atomic::Ordering::Relaxed) * 100 / self.total).min(99)
    }
}

/// A read-only, selectable, searchable text viewer over a [`Doc`].
pub struct Viewer {
    doc: Arc<Doc>,
    /// Showing a first page; the whole document replaces it when indexed.
    pending: Option<Pending>,
    /// Vertical scroll state of the line list.
    pub scroll: UniformListScrollHandle,
    h_off: f32,
    sel: Option<(Pos, Pos)>,
    selecting: bool,
    focus: FocusHandle,
    area: Rc<Cell<Bounds<Pixels>>>,
    // Metrics from the last render, used by mouse handlers.
    cw: f32,
    line_h: f32,
    gutter: f32,
    metrics_for: (u32, f32),
    find: Option<Find>,
    /// Fold ranges (built off the UI thread; `None` until ready or for plain text).
    folds: Option<Arc<FoldIndex>>,
    /// Collapsed folds.
    fold: FoldState,
    /// Right-click menu position.
    menu: Option<gpui::Point<Pixels>>,
}

use gpui::Entity;

impl Viewer {
    /// Create a viewer for `doc`.
    pub fn new(doc: Arc<Doc>, cx: &mut Context<Self>) -> Self {
        Self {
            doc,
            pending: None,
            scroll: UniformListScrollHandle::new(),
            h_off: 0.0,
            sel: None,
            selecting: false,
            focus: cx.focus_handle(),
            area: Rc::new(Cell::new(Bounds::default())),
            cw: 7.8,
            line_h: 19.0,
            gutter: 48.0,
            metrics_for: (0, 0.0),
            find: None,
            folds: None,
            fold: FoldState::new(),
            menu: None,
        }
        .with_folds(cx)
    }

    /// Start indexing the document's folds in the background.
    fn with_folds(mut self, cx: &mut Context<Self>) -> Self {
        self.start_folds(cx);
        self
    }

    /// Start indexing the folds of the current document.
    fn start_folds(&mut self, cx: &mut Context<Self>) {
        let doc = self.doc.clone();
        let n = doc.line_count();
        if !(3..=FOLD_MAX_LINES).contains(&n) {
            return;
        }
        let head: String = doc.text.chars().take(2048).collect();
        let lang = if doc.is_json {
            Language::Json
        } else {
            Language::sniff(&head)
        };
        if lang == Language::Text {
            return;
        }
        let for_doc = Arc::downgrade(&doc);
        let job = runtime().spawn_blocking(move || {
            FoldIndex::from_lines((0..doc.line_count()).map(|i| doc.line(i)), lang)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(idx) = job.await {
                this.update(cx, |this, cx| {
                    // Folds of a first page that was replaced meanwhile are stale.
                    let same = for_doc
                        .upgrade()
                        .is_some_and(|d| Arc::ptr_eq(&d, &this.doc));
                    if same && !idx.all().is_empty() {
                        this.folds = Some(Arc::new(idx));
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Fold ranges of the document, once indexed.
    #[allow(dead_code)] // tests
    pub fn fold_index(&self) -> Option<&FoldIndex> {
        self.folds.as_deref()
    }

    /// Collapsed folds.
    #[allow(dead_code)] // tests
    pub fn fold_state(&self) -> &FoldState {
        &self.fold
    }

    /// Visible rows (lines minus folded ones; a first page is padded to the
    /// estimated size of the whole document).
    pub(crate) fn rows(&self) -> usize {
        let rows = self.fold.visible_rows(self.doc.line_count());
        match &self.pending {
            Some(p) => rows.max(p.lines),
            None => rows,
        }
    }

    /// Show the document as a first page of a larger one being indexed.
    pub fn set_pending(&mut self, pending: Option<Pending>, cx: &mut Context<Self>) {
        self.pending = pending;
        cx.notify();
    }

    /// The first page is showing; Find and Copy all wait for the full index.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// Swap in the whole document (keeps the scroll position and selection,
    /// reruns Find, re-indexes folds).
    pub fn replace_doc(&mut self, doc: Arc<Doc>, cx: &mut Context<Self>) {
        self.doc = doc;
        self.pending = None;
        self.folds = None;
        self.fold = FoldState::new();
        self.start_folds(cx);
        if let Some(q) = self.find.as_ref().map(|f| f.query.clone()) {
            self.run_find(q, cx);
        }
        cx.notify();
    }

    /// Fold or unfold the range starting on `line`.
    pub fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) {
        if let Some(idx) = &self.folds {
            self.fold.toggle(idx, line);
            cx.notify();
        }
    }

    /// Collapse every outermost range.
    pub fn fold_all(&mut self, cx: &mut Context<Self>) {
        if let Some(idx) = &self.folds {
            self.fold.fold_all(idx);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Expand everything.
    pub fn unfold_all(&mut self, cx: &mut Context<Self>) {
        self.fold.expand_all();
        cx.notify();
    }

    /// Show `level` levels of nesting (1-3 from the keys and the menu).
    pub fn fold_level(&mut self, level: usize, cx: &mut Context<Self>) {
        if let Some(idx) = &self.folds {
            self.fold.fold_to_level(idx, level);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Fold the innermost range around the selection start (or unfold it).
    fn fold_at_selection(&mut self, cx: &mut Context<Self>) {
        let line = self.sel.map(|(a, _)| a.line).unwrap_or(0);
        let Some(idx) = self.folds.clone() else {
            return;
        };
        if self.fold.is_collapsed(line) {
            self.fold.expand(line);
        } else if let Some(r) = idx.enclosing(line) {
            self.fold.collapse(r);
        }
        cx.notify();
    }

    /// The document shown.
    #[allow(dead_code)]
    pub fn doc(&self) -> &Arc<Doc> {
        &self.doc
    }

    /// Text to copy: the selection, else the whole document.
    pub fn copy_text(&self) -> String {
        match self.sel {
            Some((a, b)) if a != b => self.doc.slice(a, b),
            _ => self.doc.text.to_string(),
        }
    }

    /// Some text is selected.
    pub fn has_selection(&self) -> bool {
        self.sel.is_some_and(|(a, b)| a != b)
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let n = self.doc.line_count();
        if n > 0 {
            self.sel = Some((
                Pos { line: 0, col: 0 },
                Pos {
                    line: n - 1,
                    col: self.doc.line_cols(n - 1),
                },
            ));
            cx.notify();
        }
    }

    // ---- find ------------------------------------------------------------

    /// Open (or refocus) the find bar.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in response"));
            let sub = cx.subscribe(
                &input,
                |this: &mut Self, input, ev: &InputEvent, cx| match ev {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        this.run_find(q, cx);
                    }
                    InputEvent::PressEnter { secondary } => {
                        if *secondary {
                            this.step_find(false, cx)
                        } else {
                            this.step_find(true, cx)
                        }
                    }
                    _ => {}
                },
            );
            self.find = Some(Find {
                input,
                query: String::new(),
                matches: Arc::new(Vec::new()),
                cur: 0,
                opts: FindOpts::default(),
                error: None,
                _sub: sub,
            });
        }
        if let Some(f) = &self.find {
            f.input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Close the find bar.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    /// Whether the find bar is open.
    pub fn find_open(&self) -> bool {
        self.find.is_some()
    }

    fn run_find(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else { return };
        f.query = query.clone();
        f.error = None;
        if query.is_empty() || self.pending.is_some() {
            // While indexing, the search box says so; the query runs on the
            // whole document once it is ready (`replace_doc`).
            f.matches = Arc::new(Vec::new());
            f.cur = 0;
            cx.notify();
            return;
        }
        let doc = self.doc.clone();
        let q = query.clone();
        let opts = f.opts;
        let job = runtime().spawn_blocking(move || doc.find_opts(&q, opts, MAX_MATCHES));
        cx.spawn(async move |this, cx| {
            let found = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                if let Some(f) = &mut this.find
                    && f.query == query
                    && f.opts == opts
                {
                    let found = match found {
                        Ok(v) => {
                            f.error = None;
                            v
                        }
                        Err(e) => {
                            f.error = Some(e);
                            Vec::new()
                        }
                    };
                    f.matches = Arc::new(found);
                    f.cur = 0;
                    this.reveal_current(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Flip a find option and search again.
    fn toggle_find_opt(&mut self, which: u8, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else { return };
        match which {
            0 => f.opts.match_case = !f.opts.match_case,
            1 => f.opts.whole_word = !f.opts.whole_word,
            _ => f.opts.regex = !f.opts.regex,
        }
        let q = f.query.clone();
        self.run_find(q, cx);
    }

    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else { return };
        let n = f.matches.len();
        if n == 0 {
            return;
        }
        f.cur = if forward {
            (f.cur + 1) % n
        } else {
            (f.cur + n - 1) % n
        };
        self.reveal_current(cx);
        cx.notify();
    }

    fn reveal_current(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &self.find else { return };
        let Some(&(line, col, _)) = f.matches.get(f.cur) else {
            return;
        };
        self.fold.reveal(line);
        let row = self.fold.line_to_row(line);
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        let view_w = (self.area.get().size.width.as_f32() - self.gutter).max(100.0);
        let x = col as f32 * self.cw;
        if x < self.h_off || x > self.h_off + view_w - 40.0 {
            self.h_off = (x - view_w / 3.0).max(0.0);
        }
        cx.notify();
    }

    // ---- geometry ------------------------------------------------------------

    fn pos_at(&self, pt: gpui::Point<Pixels>) -> Pos {
        let n = self.doc.line_count();
        if n == 0 {
            return Pos::default();
        }
        let b = self.area.get();
        let y = (pt.y - b.origin.y).as_f32() - self.scroll.offset().y.as_f32();
        let rows = self.rows().max(1);
        let row = ((y / self.line_h).floor().max(0.0) as usize).min(rows - 1);
        let line = self.fold.row_to_line(row).min(n - 1);
        let x = (pt.x - b.origin.x).as_f32() - self.gutter + self.h_off;
        let col = ((x / self.cw).round().max(0.0) as usize).min(self.doc.line_cols(line));
        Pos { line, col }
    }

    fn max_h_off(&self) -> f32 {
        let view_w = self.area.get().size.width.as_f32() - self.gutter;
        (self.doc.max_line as f32 * self.cw - view_w + 24.0).max(0.0)
    }

    fn measure(&mut self, window: &mut Window) {
        let size = editor_px();
        if self.metrics_for == (1, size) {
            return;
        }
        let ts = window.text_system();
        let font = Font {
            family: font::MONO.into(),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let id = ts.resolve_font(&font);
        self.cw = ts
            .advance(id, px(size), 'm')
            .map(|a| a.width.as_f32())
            .unwrap_or(size * 0.6);
        self.line_h = (size * 1.5).round();
        self.metrics_for = (1, size);
    }
}

/// A small toggle for a find option.
fn opt_btn(
    id: &'static str,
    text: &'static str,
    tip: &'static str,
    on: bool,
    which: u8,
    p: Palette,
    cx: &mut Context<Viewer>,
) -> gpui::Stateful<Div> {
    icon_btn(id, text, tip, p)
        .when(on, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_find_opt(which, cx)))
}

fn tok_color(p: &Palette, t: Tok) -> u32 {
    match t {
        Tok::Key => p.tok_key,
        Tok::Str => p.tok_str,
        Tok::Num => p.tok_num,
        Tok::Lit => p.tok_lit,
        Tok::Punct => p.tok_punct,
    }
}

struct LineCtx {
    doc: Arc<Doc>,
    p: Palette,
    gutter: f32,
    cw: f32,
    line_h: f32,
    size: f32,
    h_off: f32,
    view_cols: usize,
    sel: Option<(Pos, Pos)>,
    matches: Arc<Vec<(usize, usize, usize)>>,
    cur: usize,
    /// Fold ranges and collapsed folds (the gutter grows an arrow column).
    folds: Option<Arc<FoldIndex>>,
    fold: FoldState,
}

/// Width of the fold-arrow column.
const ARROW_W: f32 = 14.0;

fn line_el(c: &LineCtx, ix: usize, arrow: Option<gpui::AnyElement>) -> Div {
    let doc = &c.doc;
    let line = doc.line(ix);
    let col0 = (c.h_off / c.cw).floor() as usize;
    let shift = c.h_off - col0 as f32 * c.cw;
    let bstart = doc.col_to_byte(ix, col0);
    let bend = doc.col_to_byte(ix, col0 + c.view_cols).max(bstart);
    let slice = &line[bstart..bend];

    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> =
        if doc.is_json && line.len() <= HIGHLIGHT_MAX_LINE {
            tokens(line, HIGHLIGHT_MAX_LINE)
                .into_iter()
                .filter_map(|(r, t)| {
                    let (s0, e0) = (r.start.max(bstart), r.end.min(bend));
                    (s0 < e0).then(|| {
                        (
                            s0 - bstart..e0 - bstart,
                            HighlightStyle {
                                color: Some(c.p.c(tok_color(&c.p, t))),
                                ..Default::default()
                            },
                        )
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
    let text = StyledText::new(SharedString::from(slice.to_owned())).with_highlights(highlights);

    let mut content = div()
        .relative()
        .flex_1()
        .h_full()
        .overflow_hidden()
        .font_family(font::MONO)
        .text_size(px(c.size));

    // Selection highlight.
    if let Some((a, b)) = c.sel
        && (a.line..=b.line).contains(&ix)
    {
        let from = if ix == a.line { a.col } else { 0 };
        let to = if ix == b.line {
            b.col
        } else {
            doc.line_cols(ix) + 1
        };
        if to > from {
            content = content.child(
                div()
                    .absolute()
                    .top_0()
                    .h(px(c.line_h))
                    .left(px(from as f32 * c.cw - c.h_off))
                    .w(px((to - from) as f32 * c.cw))
                    .bg(c.p.c(c.p.selection).opacity(0.45)),
            );
        }
    }
    // Find matches.
    let first = c.matches.partition_point(|m| m.0 < ix);
    for (i, &(l, col, len)) in c.matches.iter().enumerate().skip(first) {
        if l != ix {
            break;
        }
        let current = i == c.cur;
        content = content.child(
            div()
                .absolute()
                .top_0()
                .h(px(c.line_h))
                .left(px(col as f32 * c.cw - c.h_off))
                .w(px(len as f32 * c.cw))
                .rounded(px(2.))
                .bg(c.p.c(c.p.warn).opacity(if current { 0.6 } else { 0.28 })),
        );
    }
    content = content.child(
        div()
            .absolute()
            .top_0()
            .left(px(-shift))
            .whitespace_nowrap()
            .text_color(c.p.c(c.p.text))
            .child(text),
    );
    // A collapsed fold: how many lines it hides, after the line's text.
    if let Some(r) = c
        .folds
        .as_ref()
        .filter(|_| c.fold.is_collapsed(ix))
        .and_then(|f| f.range_at(ix))
    {
        let x = doc.line_cols(ix) as f32 * c.cw - c.h_off + 8.0;
        content = content.child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(x))
                .h(px(c.line_h - 4.))
                .px(px(5.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .bg(c.p.c(c.p.raised))
                .text_size(px(c.size - 1.))
                .text_color(c.p.c(c.p.muted))
                .child(format!("\u{22ef} {} lines", r.end_line - r.start_line)),
        );
    }
    let arrow_w = if c.folds.is_some() { ARROW_W } else { 0.0 };
    div()
        .flex()
        .h(px(c.line_h))
        .w_full()
        .child(
            div()
                .w(px(c.gutter - arrow_w))
                .flex_none()
                .pr(px(if arrow_w > 0.0 { 4. } else { 14. }))
                .text_right()
                .font_family(font::MONO)
                .text_size(px(c.size))
                .text_color(c.p.c(c.p.faint))
                .child((ix + 1).to_string()),
        )
        .when(arrow_w > 0.0, |d| {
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

/// A passive scroll thumb (gpui-component's scrollbar kept requesting frames
/// forever on a 2M-line list, so the viewer draws its own indicator).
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

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        self.measure(window);
        let size = editor_px();
        let n = self.doc.line_count();
        let digits = n.to_string().len().max(2);
        self.gutter =
            digits as f32 * self.cw + 30.0 + if self.folds.is_some() { ARROW_W } else { 0.0 };
        let area_w = self.area.get().size.width.as_f32();
        let area_w = if area_w > 0.0 { area_w } else { 1600.0 };
        let view_cols = ((area_w - self.gutter) / self.cw).ceil() as usize + 2;
        self.h_off = self.h_off.min(self.max_h_off());
        let rows = self.rows();

        let ctx = Rc::new(LineCtx {
            doc: self.doc.clone(),
            p,
            gutter: self.gutter,
            cw: self.cw,
            line_h: self.line_h,
            size,
            h_off: self.h_off,
            view_cols,
            sel: self.sel.map(|(a, b)| if a <= b { (a, b) } else { (b, a) }),
            matches: self
                .find
                .as_ref()
                .map(|f| f.matches.clone())
                .unwrap_or_default(),
            cur: self.find.as_ref().map(|f| f.cur).unwrap_or(0),
            folds: self.folds.clone(),
            fold: self.fold.clone(),
        });
        let _ = n;
        let list = uniform_list(
            "viewer-lines",
            rows,
            cx.processor(
                move |_this: &mut Self, range: std::ops::Range<usize>, _w, cx| {
                    range
                        .map(|row| {
                            let line = ctx.fold.row_to_line(row);
                            if line >= ctx.doc.line_count() {
                                // Past the first page: the rest is being indexed.
                                return div()
                                    .h(px(ctx.line_h))
                                    .w_full()
                                    .pl(px(ctx.gutter))
                                    .text_size(px(ctx.size))
                                    .text_color(ctx.p.c(ctx.p.faint))
                                    .when(line == ctx.doc.line_count(), |d| {
                                        d.child("\u{2026} loading")
                                    });
                            }
                            let arrow = ctx
                                .folds
                                .as_ref()
                                .filter(|f| f.range_at(line).is_some())
                                .map(|_| {
                                    let closed = ctx.fold.is_collapsed(line);
                                    div()
                                        .id(("viewer-fold", line))
                                        .cursor_pointer()
                                        .text_size(px(ctx.size - 2.))
                                        .text_color(ctx.p.c(if closed {
                                            ctx.p.accent
                                        } else {
                                            ctx.p.faint
                                        }))
                                        .hover(|st| st.text_color(ctx.p.c(ctx.p.text)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_fold(line, cx)
                                        }))
                                        .child(if closed { "\u{25b8}" } else { "\u{25be}" })
                                        .into_any_element()
                                });
                            line_el(&ctx, line, arrow)
                        })
                        .collect::<Vec<_>>()
                },
            ),
        )
        .track_scroll(self.scroll.clone())
        .size_full();
        let list = scrollmath::vertical_only(list);

        let area = self.area.clone();
        let h_thumb = {
            let view_w = area_w - self.gutter;
            let content_w = self.doc.max_line as f32 * self.cw;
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
            let total = f.matches.len();
            let status = if let Some(e) = &f.error {
                e.clone()
            } else if let Some(pd) = &self.pending {
                format!("Indexing\u{2026} {}%", pd.percent())
            } else if f.query.is_empty() {
                String::new()
            } else if total == 0 {
                "No results".to_owned()
            } else {
                format!("{} of {}", f.cur + 1, total)
            };
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(s(8.))
                .h(s(34.))
                .px(s(10.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex_1()
                        .max_w(s(360.))
                        .h(s(26.))
                        .px(s(8.))
                        .rounded(s(6.))
                        .bg(p.c(p.bg))
                        .border_1()
                        .border_color(p.c(p.border))
                        .child(
                            Input::new(&f.input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(s(2.))
                        .child(opt_btn(
                            "find-case",
                            "Aa",
                            "Match case",
                            f.opts.match_case,
                            0,
                            p,
                            cx,
                        ))
                        .child(opt_btn(
                            "find-word",
                            "W",
                            "Whole word",
                            f.opts.whole_word,
                            1,
                            p,
                            cx,
                        ))
                        .child(opt_btn(
                            "find-re",
                            ".*",
                            "Regular expression",
                            f.opts.regex,
                            2,
                            p,
                            cx,
                        )),
                )
                .child(
                    div()
                        .min_w(s(70.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(status),
                )
                .child(
                    icon_btn("find-prev", "↑", "Previous match (⇧⌘G)", p)
                        .on_click(cx.listener(|this, _, _, cx| this.step_find(false, cx))),
                )
                .child(
                    icon_btn("find-next", "↓", "Next match (⌘G)", p)
                        .on_click(cx.listener(|this, _, _, cx| this.step_find(true, cx))),
                )
                .child(
                    icon_btn("find-close", "✕", "Close (Esc)", p)
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                )
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .key_context(VIEWER_CTX)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &ViewerCopy, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(this.copy_text()));
            }))
            .on_action(cx.listener(|this, _: &ViewerSelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.step_find(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| this.step_find(false, cx)))
            .on_action(cx.listener(|this, _: &FoldAll, _, cx| this.fold_all(cx)))
            .on_action(cx.listener(|this, _: &UnfoldAll, _, cx| this.unfold_all(cx)))
            .on_action(cx.listener(|this, _: &FoldLevel1, _, cx| this.fold_level(1, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel2, _, cx| this.fold_level(2, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel3, _, cx| this.fold_level(3, cx)))
            .on_action(cx.listener(|this, _: &FoldAtCaret, _, cx| this.fold_at_selection(cx)))
            .children(find_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pt(px(6.))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            let pos = this.pos_at(e.position);
                            this.sel = Some((pos, pos));
                            this.selecting = true;
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                        if this.selecting && e.dragging() {
                            let pos = this.pos_at(e.position);
                            if let Some((a, _)) = this.sel {
                                this.sel = Some((a, pos));
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.selecting = false;
                            if let Some((a, b)) = this.sel
                                && a == b
                            {
                                this.sel = None;
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            if this.folds.is_some() {
                                this.menu = Some(e.position);
                                cx.notify();
                            }
                        }),
                    )
                    .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, cx| {
                        let d = e.delta.pixel_delta(px(this.line_h));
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
            .children(self.fold_menu(p, cx))
    }
}

impl Viewer {
    /// The right-click menu: Fold all / Unfold all / Fold to level 1-3.
    fn fold_menu(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let pos = self.menu?;
        let item = |ix: usize, text: &'static str, key: &'static str| {
            crate::ui::menu_item(("viewer-fold-menu", ix), None, text, Some(key), false, p)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let menu = div()
            .id("viewer-fold-menu")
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

#[cfg(test)]
mod fold_tests {
    use gpui::TestAppContext;

    use super::Viewer;
    use crate::json::Doc;

    fn wait(view: &gpui::Entity<Viewer>, vcx: &mut gpui::VisualTestContext) {
        for _ in 0..200 {
            vcx.run_until_parked();
            if view.read_with(vcx, |v, _| v.fold_index().is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[gpui::test]
    async fn pretty_json_folds_by_level_and_find_reveals(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::set_dark(cx, true);
        });
        let body = br#"{"a": {"b": [1, 2]}, "c": {"needle": 1}}"#.to_vec();
        let doc = Doc::build(body, true);
        let (view, vcx) = cx.add_window_view(|_, cx| Viewer::new(doc, cx));
        wait(&view, vcx);
        view.update(vcx, |v, cx| {
            let n = v.doc.line_count();
            v.fold_level(1, cx);
            assert_eq!(v.fold_state().collapsed().len(), 2);
            assert!(v.rows() < n);
            v.unfold_all(cx);
            assert_eq!(v.rows(), n);
            v.fold_all(cx);
            assert_eq!(v.rows(), 1);
            // A find match inside a fold opens it.
            let line = (0..n).find(|&i| v.doc.line(i).contains("needle")).unwrap();
            v.fold.reveal(line);
            assert!(!v.fold.is_hidden(line));
        });
        // YAML is sniffed and folds by indentation.
        let yaml = b"openapi: 3.0.0\ninfo:\n  title: x\n  version: 1\npaths: {}\n".to_vec();
        let doc = Doc::build(yaml, false);
        let (view, vcx) = cx.add_window_view(|_, cx| Viewer::new(doc, cx));
        wait(&view, vcx);
        view.read_with(vcx, |v, _| {
            let r = v.fold_index().expect("yaml folds").all()[0];
            assert_eq!((r.start_line, r.end_line), (1, 3));
        });
    }
}
