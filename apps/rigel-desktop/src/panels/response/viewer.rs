//! The virtualized text viewer: only visible lines are laid out and
//! highlighted, long lines are windowed horizontally (only visible columns
//! are shaped), with mouse text selection and in-document find.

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

use crate::actions::{FindNext, FindPrev, VIEWER_CTX, ViewerCopy, ViewerSelectAll};
use crate::exec::runtime;
use crate::json::{Doc, FindOpts, Pos, Tok, tokens};
use crate::theme::{Palette, editor_px, font, pal, s};
use crate::ui::icon_btn;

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

/// A read-only, selectable, searchable text viewer over a [`Doc`].
pub struct Viewer {
    doc: Arc<Doc>,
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
}

use gpui::Entity;

impl Viewer {
    /// Create a viewer for `doc`.
    pub fn new(doc: Arc<Doc>, cx: &mut Context<Self>) -> Self {
        Self {
            doc,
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
        }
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
            _ => self.doc.text.clone(),
        }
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
        if query.is_empty() {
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
        self.scroll.scroll_to_item(line, ScrollStrategy::Center);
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
        let line = ((y / self.line_h).floor().max(0.0) as usize).min(n - 1);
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
}

fn line_el(c: &LineCtx, ix: usize) -> Div {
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

    div()
        .flex()
        .h(px(c.line_h))
        .w_full()
        .child(
            div()
                .w(px(c.gutter))
                .flex_none()
                .pr(px(14.))
                .text_right()
                .font_family(font::MONO)
                .text_size(px(c.size))
                .text_color(c.p.c(c.p.faint))
                .child((ix + 1).to_string()),
        )
        .child(content)
}

/// A passive scroll thumb (gpui-component's scrollbar kept requesting frames
/// forever on a 2M-line list, so the viewer draws its own indicator).
fn thumb_v(scroll: &UniformListScrollHandle, view: f32, p: Palette) -> Option<Div> {
    let content = scroll.content_size().height.as_f32();
    if view <= 0.0 || content <= view {
        return None;
    }
    let h = (view / content * view).clamp(28.0, view);
    let y = (-scroll.offset().y.as_f32() / (content - view)).clamp(0.0, 1.0) * (view - h);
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
        self.gutter = digits as f32 * self.cw + 30.0;
        let area_w = self.area.get().size.width.as_f32();
        let area_w = if area_w > 0.0 { area_w } else { 1600.0 };
        let view_cols = ((area_w - self.gutter) / self.cw).ceil() as usize + 2;
        self.h_off = self.h_off.min(self.max_h_off());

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
        });
        let list = uniform_list("viewer-lines", n, move |range, _w, _cx| {
            range.map(|ix| line_el(&ctx, ix)).collect::<Vec<_>>()
        })
        .track_scroll(self.scroll.clone())
        .size_full();

        let area = self.area.clone();
        let h_thumb = {
            let view_w = area_w - self.gutter;
            let content_w = self.doc.max_line as f32 * self.cw;
            (content_w > view_w && view_w > 0.0).then(|| {
                let w = (view_w / content_w * view_w).clamp(28.0, view_w);
                let x = self.gutter
                    + (self.h_off / (content_w - view_w + 24.0).max(1.0)).clamp(0.0, 1.0)
                        * (view_w - w);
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
                    .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, cx| {
                        let d = e.delta.pixel_delta(px(this.line_h));
                        let dx = d.x.as_f32();
                        if dx.abs() > 0.5 && dx.abs() >= d.y.as_f32().abs() {
                            this.h_off = (this.h_off - dx).clamp(0.0, this.max_h_off());
                            cx.notify();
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
    }
}
