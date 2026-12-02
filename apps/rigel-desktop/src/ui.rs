//! Small shared widgets: buttons with tooltips and focus rings, pills,
//! empty states. Panels should build on these so the app stays consistent.

use gpui::prelude::*;
use gpui::{
    AnyView, App, Div, FontWeight, Hsla, IntoElement, SharedString, Stateful, Window, div, px,
};

use crate::theme::{Palette, font, radius, s};

/// A vertically scrolling area with a visible scrollbar. `content` should not
/// size itself to the full height (it grows, the area scrolls).
pub fn vscroll(
    id: &'static str,
    window: &mut Window,
    cx: &mut App,
    content: impl IntoElement,
) -> Div {
    use gpui_component::scroll::Scrollbar;
    let handle = window
        .use_keyed_state(id, cx, |_, _| gpui::ScrollHandle::default())
        .read(cx)
        .clone();
    div()
        .relative()
        .size_full()
        .min_h_0()
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&handle)
                .child(content),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .child(Scrollbar::vertical(&handle)),
        )
}

/// A text tooltip.
pub struct Tip(pub SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::pal(cx);
        div()
            .px(s(8.))
            .py(s(4.))
            .rounded(s(radius::S))
            .bg(p.c(p.raised))
            .border_1()
            .border_color(p.c(p.border))
            .text_size(s(font::S))
            .text_color(p.c(p.text))
            .child(self.0.clone())
    }
}

/// Build a tooltip view.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}

/// A compact icon/text button with hover, focus ring and tooltip.
pub fn icon_btn(
    id: impl Into<gpui::ElementId>,
    glyph: impl Into<SharedString>,
    tooltip: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .min_w(s(24.))
        .h(s(24.))
        .px(s(6.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .border_1()
        .border_color(Hsla::transparent_black())
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .tooltip(tip(tooltip))
        .child(glyph.into())
}

/// A rounded status/method pill.
pub fn pill(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .gap(s(6.))
        .h(s(22.))
        .px(s(9.))
        .rounded(s(11.))
        .bg(color.opacity(0.15))
        .text_color(color)
        .text_size(s(font::S))
        .font_weight(FontWeight::SEMIBOLD)
        .child(div().size(s(6.)).rounded_full().bg(color))
        .child(label.into())
}

/// Centered title and subtitle.
pub fn empty_state(title: &str, sub: &str, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(s(6.))
        .child(
            div()
                .text_size(s(font::L))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.c(p.text))
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(460.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(sub.to_owned()),
        )
}

/// A small uppercase section label.
pub fn label(text: &str, p: Palette) -> Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

/// A keyboard-shortcut chip.
pub fn kbd(text: &str, p: Palette) -> Div {
    div()
        .px(s(5.))
        .h(s(18.))
        .flex()
        .items_center()
        .rounded(s(4.))
        .bg(p.c(p.raised))
        .text_size(s(font::XS))
        .text_color(p.c(p.muted))
        .child(text.to_owned())
}

/// The platform's primary modifier symbol.
pub fn mod_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

/// Key column width of every key/value editor (params, headers, form, env).
pub const KV_KEY_W: f32 = 220.0;
/// Widest a value column grows (the row never spans a wide window).
pub const KV_VALUE_MAX: f32 = 520.0;
/// Width of a description column.
pub const KV_DESC_W: f32 = 200.0;

/// Which column of a key/value row a cell sits in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KvCol {
    /// Fixed-width key.
    Key,
    /// Bounded, flexible value.
    Value,
    /// Fixed-width description.
    Desc,
}

/// Size a key/value cell so columns align across rows and stay bounded.
pub fn kv_col(d: Div, col: KvCol) -> Div {
    match col {
        KvCol::Key => d.w(s(KV_KEY_W)).flex_none(),
        KvCol::Value => d.flex_1().min_w(s(120.)).max_w(s(KV_VALUE_MAX)),
        KvCol::Desc => d.w(s(KV_DESC_W)).flex_none(),
    }
}

/// Column titles for a key/value table, aligned with [`kv_col`] cells. The
/// leading spacer matches the 16 px enable toggle plus gap.
pub fn kv_header(cols: &[(KvCol, &str)], p: Palette) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .gap(s(8.))
        .child(div().w(s(16.)).flex_none());
    for (col, text) in cols {
        row = row.child(kv_col(
            div()
                .px(s(8.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child((*text).to_owned()),
            *col,
        ));
    }
    row
}
