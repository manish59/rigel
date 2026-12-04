//! `{{` variable autocomplete for any template field.
//!
//! Typing `{{` in an attached field (or ⌃Space inside an open `{{ … }}`)
//! opens a popup under the braces listing every variable (winning scope badge,
//! masked value preview), then the `$dynamic` variables, or filters after `|`.
//! ↑/↓ move, Enter/Tab insert (closing `}}` when missing), Escape closes.
//!
//! One [`VarComplete`] entity per window does the work; fields opt in with
//! [`attach_input`] (a `gpui_component` `InputState`) or [`attach_editor`]
//! (Rigel's [`CodeEditor`]). Keys reach the popup through an app keystroke
//! interceptor, so attaching needs no wrapper element or key context.
//! The pure logic (caret context, ranking, insertion) lives in
//! `rigel_app_core::state::var_complete`.

use std::rc::Rc;

use gpui::Focusable as _;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EntityId, EntityInputHandler, EventEmitter, Global,
    KeystrokeEvent, MouseButton, Pixels, ScrollStrategy, Subscription, UniformListScrollHandle,
    WeakEntity, Window, anchored, deferred, div, point, px, uniform_list,
};
use gpui_component::input::{InputEvent, InputState, RopeExt as _};
use rigel_app_core::state::var_complete::{
    self as vc, BraceCtx, Edit, Hit, Item, ItemKind, QueryKind,
};
use rigel_app_core::state::variables::VarScope;

use super::editor::{CodeEditor, Edited};
use crate::theme::{font, pal, radius, s};

/// Rows visible before the list scrolls.
const MAX_ROWS: usize = 8;
/// Row height (unscaled px).
const ROW_H: f32 = 26.0;
/// Popup width (unscaled px).
const WIDTH: f32 = 540.0;
/// Gap between the text line and the popup (unscaled px).
const GAP: f32 = 4.0;
/// Distance kept from the window edges (unscaled px).
const MARGIN: f32 = 8.0;

/// What the popup offers, built when it opens.
#[derive(Default)]
pub struct Source {
    /// Every visible variable (see `var_complete::variable_items`).
    pub vars: Vec<Item>,
    /// Where "Create variable" puts a new name (the active environment's
    /// name, or "collection variables"); `None` hides that entry.
    pub create_in: Option<String>,
}

/// Emitted by [`VarComplete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarCompleteEvent {
    /// The user picked "Create variable '<name>'": the name is already
    /// inserted; open the add-variable flow.
    Create(String),
}

/// A field the popup can complete in.
#[derive(Clone)]
enum Target {
    Input(WeakEntity<InputState>),
    Editor(WeakEntity<CodeEditor>),
}

/// The caret's line in a target.
struct Snap {
    /// Line index.
    line: usize,
    /// Byte offset of the line in the whole text (inputs only).
    line_start: usize,
    /// The line, without its break.
    text: String,
    /// Caret byte offset within `text`.
    caret: usize,
}

impl Target {
    fn id(&self) -> EntityId {
        match self {
            Target::Input(w) => w.entity_id(),
            Target::Editor(w) => w.entity_id(),
        }
    }

    fn snap(&self, cx: &App) -> Option<Snap> {
        match self {
            Target::Input(w) => {
                let st = w.upgrade()?;
                let st = st.read(cx);
                if st.is_masked() {
                    return None;
                }
                let rope = st.text();
                let cursor = st.cursor();
                let line = rope.offset_to_position(cursor).line as usize;
                let line_start = rope.line_start_offset(line);
                let text = rope.slice_line(line).to_string();
                let caret = cursor.saturating_sub(line_start).min(text.len());
                Some(Snap {
                    line,
                    line_start,
                    text,
                    caret,
                })
            }
            Target::Editor(w) => {
                let (line, text, caret) = w.upgrade()?.read(cx).caret_line();
                Some(Snap {
                    line,
                    line_start: 0,
                    text,
                    caret,
                })
            }
        }
    }

    fn focused(&self, window: &Window, cx: &App) -> bool {
        match self {
            Target::Input(w) => w
                .upgrade()
                .is_some_and(|e| e.read(cx).focus_handle(cx).is_focused(window)),
            Target::Editor(w) => w.upgrade().is_some_and(|e| e.read(cx).is_focused(window)),
        }
    }

    /// Window bounds of the `{{` at byte `open` of the caret line.
    fn anchor(&self, snap: &Snap, open: usize, cx: &App) -> Option<Bounds<Pixels>> {
        match self {
            Target::Input(w) => {
                let at = snap.line_start + open;
                w.upgrade()?.read(cx).text_bounds(at..at)
            }
            Target::Editor(w) => {
                let col = snap.text.get(..open)?.chars().count();
                w.upgrade()?.read(cx).cell_bounds(snap.line, col)
            }
        }
    }

    fn apply(&self, snap: &Snap, edit: &Edit, window: &mut Window, cx: &mut App) {
        match self {
            Target::Input(w) => {
                let Some(input) = w.upgrade() else { return };
                input.update(cx, |st, cx| {
                    let a = snap.line_start + edit.range.start;
                    let b = snap.line_start + edit.range.end;
                    let rope = st.text();
                    if b > rope.len() {
                        return;
                    }
                    let utf16 = rope.offset_to_offset_utf16(a)..rope.offset_to_offset_utf16(b);
                    st.replace_text_in_range(Some(utf16), &edit.text, window, cx);
                    let want = snap.line_start + edit.caret;
                    if st.cursor() != want {
                        let pos = st.text().offset_to_position(want);
                        st.set_cursor_position(pos, window, cx);
                    }
                });
            }
            Target::Editor(w) => {
                let Some(ed) = w.upgrade() else { return };
                ed.update(cx, |ed, cx| {
                    ed.replace_in_line(snap.line, edit.range.clone(), &edit.text, edit.caret, cx)
                });
            }
        }
    }
}

/// The open popup.
struct Open {
    target: Target,
    source: Source,
    snap: Snap,
    ctx: BraceCtx,
    hits: Vec<Hit>,
    /// The name no scope defines, offered last as "Create variable".
    create: Option<String>,
    selected: usize,
    _observe: Subscription,
}

impl Open {
    fn len(&self) -> usize {
        self.hits.len() + usize::from(self.create.is_some())
    }
}

/// Builds the [`Source`] when the popup opens.
type SourceFn = Rc<dyn Fn(&App) -> Source>;

/// The autocomplete popup of one window. See the module docs.
pub struct VarComplete {
    source: Option<SourceFn>,
    /// The field last typed in or focused, checked first by ⌃Space.
    focused: Option<Target>,
    /// Every attached field still alive, for ⌃Space.
    fields: Vec<Target>,
    open: Option<Open>,
    scroll: UniformListScrollHandle,
    _intercept: Subscription,
}

impl EventEmitter<VarCompleteEvent> for VarComplete {}

struct Installed(WeakEntity<VarComplete>);

impl Global for Installed {}

impl VarComplete {
    /// Create the popup and make it the one [`attach_input`] and
    /// [`attach_editor`] use. Render it as a child of the window's root view.
    pub fn install(cx: &mut App) -> Entity<Self> {
        let this = cx.new(|cx: &mut Context<Self>| {
            let weak = cx.entity().downgrade();
            let intercept = cx.intercept_keystrokes(move |ev, window, cx| {
                if let Some(this) = weak.upgrade() {
                    this.update(cx, |this, cx| this.on_keystroke(ev, window, cx));
                }
            });
            Self {
                source: None,
                focused: None,
                fields: Vec::new(),
                open: None,
                scroll: UniformListScrollHandle::new(),
                _intercept: intercept,
            }
        });
        cx.set_global(Installed(this.downgrade()));
        this
    }

    /// Set what the popup lists (called when it opens, so it is always current).
    pub fn set_source(&mut self, f: impl Fn(&App) -> Source + 'static) {
        self.source = Some(Rc::new(f));
    }

    /// Names of the entries shown, in order (tests).
    #[cfg(test)]
    pub fn shown(&self) -> Vec<String> {
        let Some(o) = &self.open else {
            return Vec::new();
        };
        let mut v: Vec<String> = o
            .hits
            .iter()
            .filter_map(|h| h.item(&o.source.vars).map(|i| i.name.clone()))
            .collect();
        if let Some(c) = &o.create {
            v.push(format!("+{c}"));
        }
        v
    }

    /// Screenshot scenes: focus the first attached field whose text contains
    /// `needle`, put the caret `caret` bytes into it and open the popup there.
    pub fn demo_open(
        &mut self,
        needle: &str,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fields = self.fields.clone();
        for t in fields {
            match &t {
                Target::Input(w) => {
                    let Some(input) = w.upgrade() else { continue };
                    let Some(at) = input.read(cx).value().find(needle) else {
                        continue;
                    };
                    input.update(cx, |st, cx| {
                        let pos = st.text().offset_to_position(at + caret);
                        st.set_cursor_position(pos, window, cx);
                    });
                }
                Target::Editor(w) => {
                    let Some(ed) = w.upgrade() else { continue };
                    let Some(at) = ed.read(cx).text().find(needle) else {
                        continue;
                    };
                    ed.update(cx, |ed, cx| {
                        let end = at + caret;
                        ed.select_bytes(end..end, cx);
                        ed.focus(window);
                    });
                }
            }
            self.focused = Some(t);
            self.manual_open(window, cx);
            return;
        }
    }

    /// Close the popup.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open.take().is_some() {
            cx.notify();
        }
    }

    fn remember(&mut self, target: Target) {
        self.fields.retain(|t| match t {
            Target::Input(w) => w.upgrade().is_some(),
            Target::Editor(w) => w.upgrade().is_some(),
        });
        self.fields.push(target);
    }

    fn watch_input(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember(Target::Input(input.downgrade()));
        cx.subscribe_in(input, window, |this, input, ev: &InputEvent, window, cx| {
            let target = Target::Input(input.downgrade());
            match ev {
                InputEvent::Change => this.on_change(target, window, cx),
                InputEvent::Focus => this.focused = Some(target),
                InputEvent::Blur => {
                    if this
                        .open
                        .as_ref()
                        .is_some_and(|o| o.target.id() == target.id())
                    {
                        this.close(cx);
                    }
                }
                InputEvent::PressEnter { .. } => {}
            }
        })
        .detach();
    }

    fn watch_editor(
        &mut self,
        ed: &Entity<CodeEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember(Target::Editor(ed.downgrade()));
        cx.subscribe_in(ed, window, |this, ed, _: &Edited, window, cx| {
            this.on_change(Target::Editor(ed.downgrade()), window, cx)
        })
        .detach();
    }

    /// Text changed in `target`: open on a fresh `{{`, else follow the caret.
    fn on_change(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = Some(target.clone());
        if self
            .open
            .as_ref()
            .is_some_and(|o| o.target.id() == target.id())
        {
            self.refresh(window, cx);
            return;
        }
        let Some(snap) = target.snap(cx) else { return };
        if vc::just_opened(&snap.text, snap.caret) {
            self.open_at(target, snap, window, cx);
        }
    }

    fn open_at(&mut self, target: Target, snap: Snap, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ctx) = vc::brace_context(&snap.text, snap.caret) else {
            return;
        };
        let source = self.source.as_ref().map(|f| f(cx)).unwrap_or_default();
        let observe = match &target {
            Target::Input(w) => w
                .upgrade()
                .map(|e| cx.observe_in(&e, window, |this, _, window, cx| this.refresh(window, cx))),
            Target::Editor(w) => w
                .upgrade()
                .map(|e| cx.observe_in(&e, window, |this, _, window, cx| this.refresh(window, cx))),
        };
        let Some(observe) = observe else { return };
        let mut open = Open {
            target,
            source,
            snap,
            ctx,
            hits: Vec::new(),
            create: None,
            selected: 0,
            _observe: observe,
        };
        filter(&mut open);
        if open.len() == 0 {
            return;
        }
        self.open = Some(open);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The caret moved or the text changed: re-filter, or close when the
    /// caret left the braces.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if !open.target.focused(window, cx) {
            self.close(cx);
            return;
        }
        let Some(snap) = open.target.snap(cx) else {
            self.close(cx);
            return;
        };
        let Some(ctx) = vc::brace_context(&snap.text, snap.caret) else {
            self.close(cx);
            return;
        };
        let same = snap.line == open.snap.line && ctx == open.ctx;
        open.snap = snap;
        if same {
            return;
        }
        let requery = ctx.query != open.ctx.query || ctx.kind != open.ctx.kind;
        open.ctx = ctx;
        if requery {
            filter(open);
            open.selected = 0;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if open.len() == 0 {
            self.close(cx);
            return;
        }
        cx.notify();
    }

    fn on_keystroke(&mut self, ev: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if k.key == "space" && m.control && !m.platform && !m.alt && !m.shift {
            if self.manual_open(window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if m.modified() || !open.target.focused(window, cx) {
            return;
        }
        let n = open.len();
        match k.key.as_str() {
            "down" => open.selected = (open.selected + 1) % n,
            "up" => open.selected = (open.selected + n - 1) % n,
            "enter" | "tab" => {
                let ix = open.selected;
                self.accept(ix, window, cx);
                cx.stop_propagation();
                return;
            }
            "escape" => {
                self.close(cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        let sel = open.selected;
        self.scroll.scroll_to_item(sel, ScrollStrategy::Top);
        cx.stop_propagation();
        cx.notify();
    }

    /// ⌃Space: open in the focused field when its caret is inside `{{ … }}`.
    fn manual_open(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let target = self
            .focused
            .iter()
            .chain(self.fields.iter())
            .find(|t| t.focused(window, cx))
            .cloned();
        let Some(target) = target else {
            return false;
        };
        let Some(snap) = target.snap(cx) else {
            return false;
        };
        if vc::brace_context(&snap.text, snap.caret).is_none() {
            return false;
        }
        self.open = None;
        self.open_at(target, snap, window, cx);
        self.open.is_some()
    }

    /// Insert entry `ix` (or create the missing name) and close.
    fn accept(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else { return };
        let (edit, create) = match open.hits.get(ix) {
            Some(hit) => {
                let Some(item) = hit.item(&open.source.vars) else {
                    return;
                };
                (vc::accept(&open.snap.text, &open.ctx, item), None)
            }
            None => match &open.create {
                Some(name) => (
                    vc::accept_name(&open.snap.text, &open.ctx, name),
                    Some(name.clone()),
                ),
                None => return,
            },
        };
        let Open { target, snap, .. } = open;
        target.apply(&snap, &edit, window, cx);
        if let Some(name) = create {
            cx.emit(VarCompleteEvent::Create(name));
        }
        cx.notify();
    }
}

/// Recompute the entries of `open` for its query.
fn filter(open: &mut Open) {
    open.hits = vc::candidates(&open.source.vars, &open.ctx);
    open.create = open
        .source
        .create_in
        .as_ref()
        .and_then(|_| vc::missing_name(&open.source.vars, &open.ctx));
}

/// Attach the popup to `input` (any single- or multi-line `InputState` whose
/// text accepts `{{templates}}`). Password fields are skipped automatically.
/// A no-op before [`VarComplete::install`].
pub fn attach_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    if let Some(this) = installed(cx) {
        this.update(cx, |this, cx| this.watch_input(input, window, cx));
    }
}

/// Attach the popup to a [`CodeEditor`] (request bodies, messages).
pub fn attach_editor(editor: &Entity<CodeEditor>, window: &mut Window, cx: &mut App) {
    if let Some(this) = installed(cx) {
        this.update(cx, |this, cx| this.watch_editor(editor, window, cx));
    }
}

fn installed(cx: &App) -> Option<Entity<VarComplete>> {
    cx.try_global::<Installed>().and_then(|g| g.0.upgrade())
}

/// Short scope badge.
pub fn scope_badge(scope: VarScope) -> &'static str {
    match scope {
        VarScope::Local => "LOCAL",
        VarScope::Data => "DATA",
        VarScope::Environment => "ENV",
        VarScope::Collection => "COLL",
        VarScope::Global => "GLOBAL",
        VarScope::Dynamic => "$",
    }
}

fn scope_word(scope: VarScope) -> &'static str {
    match scope {
        VarScope::Local => "local",
        VarScope::Data => "data",
        VarScope::Environment => "environment",
        VarScope::Collection => "collection",
        VarScope::Global => "globals",
        VarScope::Dynamic => "dynamic",
    }
}

/// Top-left corner and height of the popup: under the anchor line, or above
/// it when there is no room below; always inside the window.
pub fn place(
    anchor: Bounds<Pixels>,
    popup: gpui::Size<Pixels>,
    window: gpui::Size<Pixels>,
) -> gpui::Point<Pixels> {
    let (gap, margin) = (s(GAP), s(MARGIN));
    let below = anchor.bottom() + gap;
    let above = anchor.top() - gap - popup.height;
    let y = if below + popup.height <= window.height - margin || above < margin {
        below.min(window.height - margin - popup.height).max(margin)
    } else {
        above
    };
    let x = (anchor.left() - s(8.))
        .min(window.width - margin - popup.width)
        .max(margin);
    point(x, y)
}

impl Render for VarComplete {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(open) = self.open.as_ref() else {
            return div().into_any_element();
        };
        if !open.target.focused(window, cx) {
            self.open = None;
            return div().into_any_element();
        }
        let Some(anchor) = open.target.anchor(&open.snap, open.ctx.open, cx) else {
            return div().into_any_element();
        };
        let p = pal(cx);
        let n = open.len();
        let rows = n.min(MAX_ROWS);
        let row_h = s(ROW_H);
        let footer_h = s(24.);
        let pad = s(4.);
        let height = row_h * rows as f32 + footer_h + pad * 2. + px(2.);
        let width = s(WIDTH);
        let origin = place(anchor, gpui::size(width, height), window.viewport_size());
        let selected = open.selected;
        let kind = open.ctx.kind;
        let list = uniform_list(
            "var-complete-rows",
            n,
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _w, cx| {
                    range
                        .map(|ix| this.row(ix, ix == selected, cx))
                        .collect::<Vec<_>>()
                },
            ),
        )
        .track_scroll(self.scroll.clone())
        .h(row_h * rows as f32)
        .w_full();
        let hint = crate::ui::plat(match kind {
            QueryKind::Filter => "↑↓ move   ↵ or Tab insert filter   Esc close",
            QueryKind::Name => "↑↓ move   ↵ or Tab insert   Esc close   ⌃Space reopen",
        });
        deferred(
            anchored().position(origin).child(
                div()
                    .id("var-complete")
                    .occlude()
                    .w(width)
                    .flex()
                    .flex_col()
                    .p(pad)
                    .rounded(s(radius::L))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .child(list)
                    .child(
                        div()
                            .h(footer_h)
                            .flex()
                            .items_center()
                            .px(s(8.))
                            .mt(px(1.))
                            .border_t_1()
                            .border_color(p.c(p.hairline))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(hint),
                    ),
            ),
        )
        .with_priority(95)
        .into_any_element()
    }
}

impl VarComplete {
    fn row(&mut self, ix: usize, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(open) = self.open.as_ref() else {
            return div().into_any_element();
        };
        let base = div()
            .id(("var-complete-row", ix))
            .w_full()
            .h(s(ROW_H))
            .px(s(8.))
            .flex()
            .items_center()
            .gap(s(8.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .text_size(s(font::S))
            .when(selected, |d| d.bg(p.c(p.raised)))
            .hover(move |h| h.bg(p.c(p.raised)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    // Keep focus in the field.
                    window.prevent_default();
                    cx.stop_propagation();
                    this.accept(ix, window, cx);
                }),
            );
        let badge = |text: &str, color: u32| {
            div()
                .flex_none()
                .w(s(52.))
                .h(s(17.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(s(radius::S))
                .border_1()
                .border_color(p.c(color).opacity(0.5))
                .text_size(s(font::XS - 1.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(p.c(color))
                .child(text.to_owned())
        };
        let name_el = |name: &str| {
            div()
                .flex_none()
                .max_w(s(200.))
                .truncate()
                .font_family(font::MONO)
                .text_color(p.c(p.text))
                .child(name.to_owned())
        };
        let right = |text: String, color: u32| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_right()
                .font_family(font::MONO)
                .text_size(s(font::XS + 0.5))
                .text_color(p.c(color))
                .child(text)
        };
        let Some(hit) = open.hits.get(ix) else {
            let name = open.create.clone().unwrap_or_default();
            let place = open.source.create_in.clone().unwrap_or_default();
            return base
                .child(badge("NEW", p.ok))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(p.c(p.accent))
                        .child(format!("Create variable '{name}' in {place}")),
                )
                .into_any_element();
        };
        let Some(item) = hit.item(&open.source.vars) else {
            return base.into_any_element();
        };
        match &item.kind {
            ItemKind::Variable {
                scope, shadowed, ..
            } => {
                let over = shadowed
                    .first()
                    .map(|s| format!("overrides {}", scope_word(*s)));
                base.child(badge(scope_badge(*scope), p.accent))
                    .child(name_el(&item.name))
                    .children(over.map(|o| {
                        div()
                            .flex_none()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(o)
                    }))
                    .child(right(item.preview.clone(), p.muted))
                    .into_any_element()
            }
            ItemKind::Dynamic { description } => base
                .child(badge("DYNAMIC", p.violet))
                .child(name_el(&item.name))
                .child(
                    div()
                        .flex_none()
                        .max_w(s(180.))
                        .truncate()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .child(description.clone()),
                )
                .child(right(
                    if item.preview.is_empty() {
                        String::new()
                    } else {
                        format!("e.g. {}", item.preview)
                    },
                    p.faint,
                ))
                .into_any_element(),
            ItemKind::Filter { description, .. } => base
                .child(badge("FILTER", p.info))
                .child(name_el(&item.name))
                .child(right((*description).to_owned(), p.muted))
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, px, size};

    fn b(x: f32, y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(1.), px(18.)))
    }

    #[test]
    fn popup_goes_below_and_flips_above_near_the_bottom() {
        let pop = size(px(400.), px(200.));
        let win = size(px(1000.), px(700.));
        let below = place(b(100., 100.), pop, win);
        assert!(below.y > px(118.));
        let flipped = place(b(100., 600.), pop, win);
        assert!(flipped.y + pop.height < px(600.), "{flipped:?}");
        // Never past the right edge.
        let right = place(b(990., 100.), pop, win);
        assert!(right.x + pop.width <= win.width);
    }

    #[test]
    fn badges_name_every_scope() {
        assert_eq!(scope_badge(VarScope::Environment), "ENV");
        assert_eq!(scope_badge(VarScope::Collection), "COLL");
        assert_eq!(scope_badge(VarScope::Global), "GLOBAL");
    }
}
