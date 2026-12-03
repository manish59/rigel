//! Small shared widgets: buttons with tooltips and focus rings, pills,
//! empty states. Panels should build on these so the app stays consistent.

use gpui::prelude::*;
use gpui::{
    AnyView, App, Div, FontWeight, Hsla, IntoElement, SharedString, Stateful, Window, div, px,
};

use crate::theme::{Palette, font, radius, s};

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
    let text: SharedString = plat(&text.into()).into();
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

/// Convert mac shortcut glyphs in a label to this platform's spelling
/// (`⇧⌘N` becomes `Ctrl+Shift+N` off macOS). Identity on macOS.
pub fn plat(text: &str) -> String {
    const MODS: [char; 4] = ['⌘', '⇧', '⌥', '⌃'];
    if cfg!(target_os = "macos") || !text.contains(MODS) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 8);
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !MODS.contains(&c) {
            out.push(c);
            continue;
        }
        // A run of modifier glyphs becomes `Ctrl+Alt+Shift+`.
        (ctrl, alt, shift) = (false, false, false);
        let mut cur = c;
        loop {
            match cur {
                '⌘' | '⌃' => ctrl = true,
                '⌥' => alt = true,
                _ => shift = true,
            }
            match chars.peek().copied() {
                Some(n) if MODS.contains(&n) => {
                    cur = n;
                    chars.next();
                }
                _ => break,
            }
        }
        if ctrl {
            out.push_str("Ctrl+");
        }
        if alt {
            out.push_str("Alt+");
        }
        if shift {
            out.push_str("Shift+");
        }
    }
    let _ = (ctrl, alt, shift);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn plat_is_identity_or_spells_modifiers() {
        let got = super::plat("Find (⇧⌘G)");
        if cfg!(target_os = "macos") {
            assert_eq!(got, "Find (⇧⌘G)");
        } else {
            assert_eq!(got, "Find (Ctrl+Shift+G)");
        }
    }
}
