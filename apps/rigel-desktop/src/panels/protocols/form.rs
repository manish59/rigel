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
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(ph)
            .default_value(v)
    })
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

/// A labelled field: small caption above the control.
pub fn field(caption: &str, control: impl IntoElement, p: Palette) -> gpui::Div {
    div()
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
    div()
        .id(id)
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
            div()
                .id((SharedString::from(id), ix))
                .px(s(9.))
                .h(s(24.))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(if sel { p.c(p.on_accent) } else { p.c(p.muted) })
                .when(sel, |d| d.bg(p.c(p.accent)))
                .hover(move |st| {
                    if sel {
                        st
                    } else {
                        st.bg(p.c(p.raised))
                    }
                })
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
    div()
        .id(id)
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
