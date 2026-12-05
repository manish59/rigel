//! Small form widgets shared by the protocol screens: text boxes, segmented
//! controls, toggles, buttons and the connection-state pill.

use gpui::prelude::*;
use gpui::{App, Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::{Input, InputState};

use super::model::ConnState;
use crate::theme::{Palette, font, radius, s};
use crate::ui::pill;

/// A single-line text box.
pub fn input(
    window: &mut Window,
    cx: &mut App,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    let (ph, v) = (placeholder.to_owned(), value.to_owned());
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
}

/// A single-line text box whose text is hidden.
pub fn secret(window: &mut Window, cx: &mut App, placeholder: &str) -> Entity<InputState> {
    let ph = placeholder.to_owned();
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).masked(true))
}

/// A multi-line text box of `rows` rows.
pub fn area(
    window: &mut Window,
    cx: &mut App,
    placeholder: &str,
    value: &str,
    rows: usize,
) -> Entity<InputState> {
    let (ph, v) = (placeholder.to_owned(), value.to_owned());
    cx.new(|cx| {
        InputState::new(window, cx)
            .multi_line(true)
            .rows(rows)
            .placeholder(ph)
            .default_value(v)
    })
}

/// Current text of a box.
pub fn text(e: &Entity<InputState>, cx: &App) -> String {
    e.read(cx).value().to_string()
}

/// Replace the text of a box.
pub fn set_text(e: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    let v = value.to_owned();
    e.update(cx, |s, cx| s.set_value(v, window, cx));
}

/// A bordered text box.
pub fn boxed(e: &Entity<InputState>, p: Palette) -> gpui::Div {
    div()
        .min_w_0()
        .rounded(s(radius::S))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .px(s(4.))
        .child(Input::new(e).appearance(false).bordered(false))
}

/// In test builds, tag a labelled control `field-<caption>` so tests can find it.
fn test_sel(d: gpui::Div, caption: &str) -> gpui::Div {
    #[cfg(test)]
    let d = {
        let sel = format!("field-{caption}");
        d.debug_selector(move || sel)
    };
    #[cfg(not(test))]
    let _ = caption;
    d
}

/// A labelled field: small caption above the control.
pub fn field(caption: &str, control: impl IntoElement, p: Palette) -> gpui::Div {
    test_sel(div(), caption)
        .flex()
        .flex_col()
        .gap(s(3.))
        .min_w_0()
        .child(
            div()
                .text_size(s(font::XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.faint))
                .child(caption.to_uppercase()),
        )
        .child(control)
}

/// Height of a single-line control in a form grid (a bordered input).
pub const CTRL_H: f32 = 34.0;

/// A grid cell: a one-line caption above a control of the standard height,
/// `w` wide (`None`: an equal share of the row). Cells of one row share
/// their caption and control baselines whatever the control is.
pub fn cell(caption: &str, w: Option<f32>, control: impl IntoElement, p: Palette) -> gpui::Div {
    let c = test_sel(div(), caption)
        .flex()
        .flex_col()
        .gap(s(4.))
        .min_w_0()
        .child(
            div()
                .h(s(14.))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_size(s(font::XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.faint))
                .child(caption.to_uppercase()),
        )
        .child(
            div()
                .h(s(CTRL_H))
                .flex()
                .flex_col()
                .justify_center()
                .child(control),
        );
    match w {
        Some(w) => c.w(s(w)).flex_none(),
        None => c.flex_1().flex_basis(gpui::px(0.)),
    }
}

/// A bordered text box with a unit after the text (`600 s`).
pub fn with_suffix(e: &Entity<InputState>, suffix: &str, p: Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .rounded(s(radius::S))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .pl(s(4.))
        .pr(s(10.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(e).appearance(false).bordered(false)),
        )
        .child(
            div()
                .flex_none()
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(suffix.to_owned()),
        )
}

/// A text button; `primary` fills it with the accent.
pub fn button(
    id: impl Into<gpui::ElementId>,
    caption: &str,
    primary: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    let (bg, fg) = if primary {
        (p.c(p.accent), p.c(p.on_accent))
    } else {
        (p.c(p.raised), p.c(p.text))
    };
    crate::ui::id_div(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(26.))
        .px(s(12.))
        .flex_none()
        .rounded(s(radius::M))
        .cursor_pointer()
        .bg(bg)
        .text_color(fg)
        .text_size(s(font::S))
        .font_weight(FontWeight::MEDIUM)
        .hover(|st| st.opacity(0.88))
        .child(caption.to_owned())
}

/// A segmented control. `on` receives the clicked index.
pub fn seg<V: 'static>(
    id: &'static str,
    items: &[&str],
    active: usize,
    p: Palette,
    cx: &mut Context<V>,
    on: fn(&mut V, usize, &mut Context<V>),
) -> gpui::Div {
    seg_sized(id, items, active, 24.0, p, cx, on)
}

/// A segmented control whose segments are `h` tall (use `CTRL_H - 2.0` to
/// line up with bordered inputs in a form grid).
pub fn seg_sized<V: 'static>(
    id: &'static str,
    items: &[&str],
    active: usize,
    h: f32,
    p: Palette,
    cx: &mut Context<V>,
    on: fn(&mut V, usize, &mut Context<V>),
) -> gpui::Div {
    let mut row = div()
        .flex()
        .items_center()
        .flex_none()
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .overflow_hidden();
    for (ix, name) in items.iter().enumerate() {
        let sel = ix == active;
        row = row.child(
            crate::ui::id_div((SharedString::from(id), ix))
                .px(s(if h > 24.0 { 11. } else { 9. }))
                .h(s(h))
                .flex()
                .items_center()
                // In a form grid the segments share the cell's width.
                .when(h > 24.0, |d| d.flex_1().justify_center())
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(if sel { p.c(p.on_accent) } else { p.c(p.muted) })
                .when(sel, |d| d.bg(p.c(p.accent)))
                .hover(move |st| if sel { st } else { st.bg(p.c(p.raised)) })
                .on_click(cx.listener(move |this, _, _, cx| on(this, ix, cx)))
                .child((*name).to_owned()),
        );
    }
    row
}

/// A checkbox-style toggle with a caption.
pub fn toggle<V: 'static>(
    id: &'static str,
    caption: &str,
    on: bool,
    p: Palette,
    cx: &mut Context<V>,
    flip: fn(&mut V, &mut Context<V>),
) -> gpui::Stateful<gpui::Div> {
    crate::ui::id_div(id)
        .flex()
        .items_center()
        .gap(s(6.))
        .cursor_pointer()
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .on_click(cx.listener(move |this, _, _, cx| flip(this, cx)))
        .child(
            div()
                .size(s(14.))
                .rounded(s(3.))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .when(on, |d| d.bg(p.c(p.accent)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(s(10.))
                .text_color(p.c(p.on_accent))
                .child(if on { "✓" } else { "" }),
        )
        .child(caption.to_owned())
}

/// A toggle that cannot be used right now, with the reason after it.
pub fn toggle_disabled(
    id: &'static str,
    caption: &str,
    why: &str,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(s(6.))
        .text_size(s(font::S))
        .text_color(p.c(p.faint))
        .tooltip(crate::ui::tip(why.to_owned()))
        .child(
            div()
                .size(s(14.))
                .rounded(s(3.))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.raised)),
        )
        .child(caption.to_owned())
        .child(div().text_color(p.c(p.faint)).child(format!("({why})")))
}

/// The connection-state pill.
pub fn state_pill(state: &ConnState, p: Palette) -> gpui::Div {
    let color = match state {
        ConnState::Connected => p.c(p.ok),
        ConnState::Connecting => p.c(p.warn),
        ConnState::Failed(_) => p.c(p.err),
        ConnState::Idle | ConnState::Closed(_) => p.c(p.faint),
    };
    pill(state.label(), color).max_w(s(420.)).overflow_hidden()
}

/// A section heading inside a form.
pub fn heading(caption: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::S))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.text))
        .child(caption.to_owned())
}

// ---- multi-line payload editor ------------------------------------------------

/// Smallest height of a payload editor, in logical px.
pub const PAYLOAD_MIN_H: f32 = 160.0;

/// The height a payload editor starts with: about 40% of a protocol pane
/// (sheets are 90% of the window), never below [`PAYLOAD_MIN_H`].
pub fn payload_default_h(viewport_h: f32) -> f32 {
    (viewport_h * 0.9 * 0.4).max(PAYLOAD_MIN_H)
}

/// The drag payload of a payload editor's resize handle.
#[derive(Clone)]
pub struct PayloadResize;

struct ResizeGhost;

impl gpui::Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(gpui::px(0.))
    }
}

/// Pick the editor language from the content: JSON, XML or plain text.
pub fn language_for(text: &str) -> rigel_app_core::editor::Language {
    use rigel_app_core::editor::Language;
    let t = text.trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        Language::Json
    } else if t.starts_with('<') {
        Language::Xml
    } else {
        Language::Text
    }
}

/// A resizable, scrollable, syntax-highlighted multi-line payload editor with
/// line numbers and a Format button (JSON/XML). `h` is the current height
/// (`0.0`: the default); `set` stores a new height on the owning view.
pub fn payload_box<V: 'static>(
    id: &'static str,
    editor: &Entity<crate::widgets::editor::CodeEditor>,
    h: f32,
    viewport_h: f32,
    p: Palette,
    cx: &mut Context<V>,
    set: fn(&mut V, f32),
) -> gpui::Stateful<gpui::Div> {
    const BAR: f32 = 24.0;
    let height = if h > 0.0 {
        h.max(PAYLOAD_MIN_H)
    } else {
        payload_default_h(viewport_h)
    };
    let ed = editor.clone();
    let lang_name = match editor.read(cx).language() {
        rigel_app_core::editor::Language::Json => "JSON",
        rigel_app_core::editor::Language::Xml => "XML",
        _ => "Text",
    };
    div()
        .id(id)
        .flex()
        .flex_col()
        .w_full()
        .on_drag_move::<PayloadResize>(cx.listener(
            move |this: &mut V, e: &gpui::DragMoveEvent<PayloadResize>, _, cx| {
                let y: f32 = (e.event.position.y - e.bounds.origin.y).into();
                set(this, (y - BAR).max(PAYLOAD_MIN_H));
                cx.notify();
            },
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(BAR))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(div().flex_1().child(lang_name))
                .child(
                    button(
                        SharedString::from(format!("{id}-format")),
                        "Format",
                        false,
                        p,
                    )
                    .h(s(20.))
                    .on_click(move |_, _, cx| {
                        ed.update(cx, |e, cx| {
                            let t = e.text();
                            e.set_language(language_for(&t), cx);
                            let _ = e.beautify(cx);
                        });
                    }),
                ),
        )
        .child(
            div()
                .h(gpui::px(height))
                .min_h(gpui::px(PAYLOAD_MIN_H))
                .rounded(s(radius::S))
                .border_1()
                .border_color(p.c(p.border))
                .overflow_hidden()
                .child(editor.clone()),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id}-grip")))
                .h(s(7.))
                .w_full()
                .cursor_row_resize()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(s(36.)).h(s(2.)).rounded(s(1.)).bg(p.c(p.border)))
                .on_drag(PayloadResize, |_, _, _, cx| cx.new(|_| ResizeGhost)),
        )
}
