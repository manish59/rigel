//! Small shared widgets: buttons with tooltips and focus rings, pills,
//! empty states. Panels should build on these so the app stays consistent.

// The design-system component library: not every component is used yet.
#![allow(dead_code)]

use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, Div, FontWeight, Hsla, IntoElement, SharedString, Stateful, Svg,
    Window, div, px, svg,
};

use crate::theme::{Palette, font, radius, s};

/// `div().id(id)` that tests also find by the same id (`VisualTestContext::debug_bounds`);
/// the selector is a no-op outside test builds.
pub fn id_div(id: impl Into<gpui::ElementId>) -> Stateful<Div> {
    // One helper for both QA paths: debug selector in tests, probe in `--qa` runs.
    crate::qa::idiv(id)
}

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
            crate::qa::idiv(id)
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

// ---- icons ------------------------------------------------------------------

/// A Lucide icon from the embedded set (`assets/icons/<name>.svg`), tinted.
pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(s(size))
        .flex_none()
        .text_color(color)
}

/// Legacy text glyph -> icon name, so old call sites pick up real icons.
fn glyph_icon(g: &str) -> Option<&'static str> {
    Some(match g {
        "⚙" => "settings",
        "✕" | "×" | "x" => "x",
        "+" => "plus",
        "−" | "-" => "minus",
        "▶" | "▸" | "›" => "chevron-right",
        "▼" | "▾" => "chevron-down",
        "⋯" | "…" => "ellipsis",
        "✓" => "check",
        "●" => "circle-dot",
        "◐" => "monitor",
        "☀" => "sun",
        "☾" => "moon",
        "⬒" => "panel-bottom",
        "◫" => "panel-right",
        "⎇" => "git-branch",
        _ => return None,
    })
}

/// Split a trailing "(⌘N)" shortcut off a tooltip.
fn split_shortcut(text: &str) -> (&str, Option<&str>) {
    if let Some(open) = text.rfind(" (")
        && text.ends_with(')')
    {
        let inner = &text[open + 2..text.len() - 1];
        // `Ctrl+Shift+G` (the Windows spelling of `⇧⌘G`) is a key too.
        let spelled = inner.len() <= 24
            && ["Ctrl+", "Alt+", "Shift+"]
                .iter()
                .any(|m| inner.starts_with(m));
        if (inner.chars().count() <= 8 || spelled) && !inner.contains(' ') {
            return (&text[..open], Some(inner));
        }
    }
    (text, None)
}

// ---- tooltip ----------------------------------------------------------------

/// A text tooltip, with a trailing "(shortcut)" shown as a key chip.
pub struct Tip(pub SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::pal(cx);
        let (text, key) = split_shortcut(&self.0);
        let (text, key) = (text.to_owned(), key.map(str::to_owned));
        div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(8.))
            .py(s(4.))
            .rounded(s(radius::S))
            .bg(p.c(p.raised))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_md()
            .text_size(s(font::S))
            .text_color(p.c(p.text))
            .child(text)
            .children(key.map(|k| kbd(&k, p)))
    }
}

/// Build a tooltip view.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = plat(&text.into()).into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}

// ---- buttons ----------------------------------------------------------------

/// Content of an icon/text button: `@name` or `@name Label` is an icon (and
/// label); known legacy glyphs map to icons; `+ Label` is plus and a label.
fn glyph_content(glyph: &str, size: f32, color: Hsla) -> AnyElement {
    let (icon_name, label): (Option<&str>, &str) = if let Some(rest) = glyph.strip_prefix('@') {
        match rest.split_once(' ') {
            Some((n, l)) => (Some(n), l),
            None => (Some(rest), ""),
        }
    } else if let Some(n) = glyph_icon(glyph) {
        (Some(n), "")
    } else if let Some(l) = glyph.strip_prefix("+ ") {
        (Some("plus"), l)
    } else {
        (None, glyph)
    };
    div()
        .flex()
        .items_center()
        .gap(s(5.))
        .children(icon_name.map(|n| icon(n, size, color)))
        .children((!label.is_empty()).then(|| div().child(label.to_owned())))
        .into_any_element()
}

/// A compact icon/text button with hover, focus ring and tooltip. `glyph` is
/// an icon (`"@settings"`, `"@plus New"`), a legacy glyph, or plain text.
pub fn icon_btn(
    id: impl Into<gpui::ElementId>,
    glyph: impl Into<SharedString>,
    tooltip: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let glyph: SharedString = glyph.into();
    let h = crate::theme::control_h();
    crate::qa::idiv(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(s(h))
        .h(s(h))
        .px(s(6.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .border_1()
        .border_color(Hsla::transparent_black())
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .active(move |st| st.bg(p.c(p.border)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .tooltip(tip(tooltip))
        .child(glyph_content(&glyph, 15.0, p.c(p.muted)))
}

/// Visual weight of a [`button`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    /// Filled accent: the one main action.
    Primary,
    /// Outlined.
    Secondary,
    /// No chrome until hover.
    Ghost,
    /// Destructive.
    Danger,
}

/// Button size.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnSize {
    /// 24 px.
    Sm,
    /// 28 px.
    Md,
    /// 32 px.
    Lg,
}

/// A labelled button; chain `.on_click(..)` on the result. `icon_name` is a
/// name from the icon set; `loading` swaps it for a spinner icon and dims it.
pub fn button(
    id: impl Into<gpui::ElementId>,
    label: &str,
    icon_name: Option<&str>,
    kind: BtnKind,
    size: BtnSize,
    loading: bool,
    p: Palette,
) -> Stateful<Div> {
    let (h, fs) = match size {
        BtnSize::Sm => (24.0, font::S),
        BtnSize::Md => (28.0, font::M),
        BtnSize::Lg => (32.0, font::M),
    };
    let (bg, fg, bd) = match kind {
        BtnKind::Primary => (p.accent, p.on_accent, p.accent),
        BtnKind::Secondary => (p.panel, p.text, p.border),
        BtnKind::Ghost => (p.chrome, p.muted, p.chrome),
        BtnKind::Danger => (p.panel, p.err, p.err),
    };
    let (fg_c, bg_c) = (p.c(fg), p.c(bg));
    let name = if loading {
        Some("loader-circle")
    } else {
        icon_name
    };
    crate::qa::idiv(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(s(6.))
        .h(s(h))
        .px(s(if label.is_empty() { 6.0 } else { 12.0 }))
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(bd))
        .bg(if kind == BtnKind::Ghost {
            Hsla::transparent_black()
        } else {
            bg_c
        })
        .text_color(fg_c)
        .text_size(s(fs))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(loading, |d| d.opacity(0.7))
        .hover(move |st| match kind {
            BtnKind::Primary => st.bg(p.c(p.accent_hi)).border_color(p.c(p.accent_hi)),
            BtnKind::Secondary => st.bg(p.c(p.raised)),
            BtnKind::Ghost => st.bg(p.c(p.raised)).text_color(p.c(p.text)),
            BtnKind::Danger => st.bg(p.c(p.err).opacity(0.12)),
        })
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .children(name.map(|n| icon(n, fs + 2.0, fg_c)))
        .children((!label.is_empty()).then(|| label.to_owned()))
}

// ---- segmented control & tabs -------------------------------------------------

/// A segmented control; the selected item is raised. `on_select` receives
/// the clicked index.
pub fn segmented(
    id: &'static str,
    items: &[&str],
    selected: usize,
    p: Palette,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let on_select = std::rc::Rc::new(on_select);
    div()
        .flex()
        .items_center()
        .flex_none()
        .p(s(2.))
        .gap(s(2.))
        .rounded(s(radius::M))
        .bg(p.c(p.raised))
        .children(items.iter().enumerate().map(|(i, it)| {
            let on = i == selected;
            let cb = on_select.clone();
            crate::qa::idiv((id, i))
                .flex()
                .items_center()
                .h(s(crate::theme::control_h() - 4.0))
                .px(s(10.))
                .rounded(s(radius::S + 1.0))
                .cursor_pointer()
                .text_size(s(font::S))
                .font_weight(FontWeight::MEDIUM)
                .tab_index(0)
                .focus(move |st| st.border_1().border_color(p.c(p.accent)))
                .when(on, |d| {
                    d.bg(p.c(p.panel)).text_color(p.c(p.text)).shadow_sm()
                })
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)))
                })
                .on_click(move |_, w, cx| cb(i, w, cx))
                .child((*it).to_owned())
        }))
}

/// One underline-style tab; the caller adds `.on_click`. `count` renders a
/// small number badge after the label.
pub fn tab(
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
    count: Option<usize>,
    p: Palette,
) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .gap(s(6.))
        .h(s(32.))
        .px(s(10.))
        .cursor_pointer()
        .text_size(s(font::M))
        .font_weight(FontWeight::MEDIUM)
        .border_b_2()
        .border_color(if active {
            p.c(p.accent)
        } else {
            Hsla::transparent_black()
        })
        .text_color(if active { p.c(p.text) } else { p.c(p.muted) })
        .hover(move |h| h.text_color(p.c(p.text)))
        .tab_index(0)
        .child(label.to_owned())
        .children(count.filter(|c| *c > 0).map(|c| {
            div()
                .px(s(5.))
                .rounded(s(8.))
                .bg(p.c(p.raised))
                .text_size(s(font::XS))
                .text_color(p.c(p.muted))
                .child(c.to_string())
        }))
}

// ---- badges -----------------------------------------------------------------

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

/// A square-cornered tag (counts, "default", "secret").
pub fn badge(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .h(s(18.))
        .px(s(6.))
        .rounded(s(radius::S))
        .bg(color.opacity(0.14))
        .text_color(color)
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// A fixed-width HTTP method label (same width on every row).
pub fn method_label(method: &str, p: Palette, w: f32) -> Div {
    div()
        .w(s(w))
        .flex_none()
        .text_size(s(10.))
        .font_family(font::MONO)
        .font_weight(FontWeight::BOLD)
        .text_color(p.c(p.method(method)))
        .child(method.to_owned())
}

// ---- layout pieces ----------------------------------------------------------

/// A horizontal toolbar strip with a hairline underneath.
pub fn toolbar(p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .gap(s(6.))
        .h(s(crate::theme::control_h() + 12.0))
        .px(s(12.))
        .border_b_1()
        .border_color(p.c(p.hairline))
}

/// A panel header: optional icon, title, spacer, then `actions`.
pub fn panel_header(
    icon_name: Option<&str>,
    title: &str,
    actions: impl IntoIterator<Item = AnyElement>,
    p: Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .gap(s(8.))
        .h(s(38.))
        .px(s(14.))
        .bg(p.c(p.chrome))
        .border_b_1()
        .border_color(p.c(p.hairline))
        .children(icon_name.map(|n| icon(n, 15.0, p.c(p.muted))))
        .child(
            div()
                .text_size(s(font::M))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(title.to_owned()),
        )
        .child(div().flex_1())
        .children(actions)
}

/// A key/value table row: quiet divider.
pub fn kv_row(p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .min_h(s(crate::theme::row_h()))
        .border_b_1()
        .border_color(p.c(p.hairline))
}

/// Centered icon, title and hint; `action` is usually a primary [`button`].
pub fn empty_state_i(
    icon_name: &str,
    title: &str,
    sub: &str,
    action: Option<AnyElement>,
    p: Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(s(8.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(s(44.))
                .rounded(s(radius::L))
                .bg(p.c(p.raised))
                .child(icon(icon_name, 22.0, p.c(p.muted))),
        )
        .child(
            div()
                .mt(s(4.))
                .text_size(s(font::L))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(420.))
                .text_center()
                .text_size(s(font::S + 0.5))
                .text_color(p.c(p.muted))
                .child(sub.to_owned()),
        )
        .children(action.map(|a| div().mt(s(6.)).child(a)))
}

/// Centered title and subtitle (icon-less callers get a neutral icon).
pub fn empty_state(title: &str, sub: &str, p: Palette) -> Div {
    empty_state_i("inbox", title, sub, None, p)
}

/// A toast: icon + message on a raised card. `err` picks the danger style and adds Copy;
/// `entry` (its error-log entry) adds "Details". `body` replaces the plain message text
/// (an error's selectable text).
pub fn toast(
    msg: &str,
    err: bool,
    entry: Option<u64>,
    body: Option<gpui::AnyElement>,
    p: Palette,
) -> Div {
    let (ic, col) = if err {
        ("circle-x", p.err)
    } else {
        ("circle-check", p.ok)
    };
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .max_w(px(480.))
        .px(s(12.))
        .py(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.raised))
        .border_1()
        .border_color(p.c(col).opacity(0.6))
        .shadow_lg()
        .text_size(s(font::S + 0.5))
        .text_color(p.c(p.text))
        .child(icon(ic, 15.0, p.c(col)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(body.unwrap_or_else(|| msg.to_owned().into_any_element())),
        )
        .when(err, |d| {
            d.child(crate::widgets::errors::copy_btn(
                "toast-copy",
                msg.to_owned(),
                p,
            ))
        })
        .when_some(entry, |d, id| {
            d.child(crate::widgets::errors::details_link("toast-details", id, p))
        })
}

/// Whether a toast message reads as a failure.
pub fn is_error_msg(msg: &str) -> bool {
    let m = msg.to_lowercase();
    [
        "cannot",
        "can't",
        "failed",
        "error",
        "invalid",
        "could not",
        "unable",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/// A menu row: optional icon, label, right-aligned shortcut. Caller adds
/// `.on_click`.
pub fn menu_item(
    id: impl Into<gpui::ElementId>,
    icon_name: Option<&str>,
    label: &str,
    shortcut: Option<&str>,
    danger: bool,
    p: Palette,
) -> Stateful<Div> {
    let fg = if danger { p.err } else { p.text };
    let ic = if danger { p.err } else { p.muted };
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .gap(s(8.))
        .h(s(28.))
        .px(s(8.))
        .rounded(s(radius::S + 1.0))
        .cursor_pointer()
        .text_size(s(font::M))
        .text_color(p.c(fg))
        .hover(move |h| {
            if danger {
                h.bg(p.c(p.err).opacity(0.12))
            } else {
                h.bg(p.c(p.raised))
            }
        })
        .child(
            div()
                .w(s(16.))
                .flex_none()
                .children(icon_name.map(|n| icon(n, 15.0, p.c(ic)))),
        )
        .child(div().flex_1().truncate().child(label.to_owned()))
        .children(shortcut.map(|k| {
            div()
                .text_size(s(font::XS + 0.5))
                .text_color(p.c(p.faint))
                .child(k.to_owned())
        }))
}

/// A hairline between menu groups.
pub fn menu_sep(p: Palette) -> Div {
    div().h(px(1.)).my(s(4.)).mx(s(4.)).bg(p.c(p.hairline))
}

/// A status-bar item: optional icon plus text.
pub fn status_item(icon_name: Option<&str>, text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(s(5.))
        .children(icon_name.map(|n| icon(n, 12.0, p.c(p.faint))))
        .child(text.into())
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
        .border_1()
        .border_color(p.c(p.hairline))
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

/// Convert shortcut spellings in a label to this platform's: on Windows and
/// Linux `⇧⌘N` and `Shift+Cmd+N` become `Ctrl+Shift+N`, `⌥` is `Alt`, `⌘↵`
/// is `Ctrl+Enter`; on macOS textual `Cmd+S` becomes `⌘S`.
pub fn plat(text: &str) -> String {
    spell_shortcuts(text, cfg!(target_os = "macos"))
}

/// [`plat`] for a given platform (pure, so both spellings are tested on every OS).
pub fn spell_shortcuts(text: &str, mac: bool) -> String {
    const MODS: [char; 4] = ['⌘', '⇧', '⌥', '⌃'];
    if mac {
        if !text.contains("Cmd+") {
            return text.to_owned();
        }
        return text
            .replace("Shift+Cmd+", "⇧⌘")
            .replace("Option+Cmd+", "⌥⌘")
            .replace("Cmd+", "⌘");
    }
    let text = if text.contains("Cmd+") || text.contains("Option+") {
        text.replace("Shift+Cmd+", "Ctrl+Shift+")
            .replace("Option+Cmd+", "Ctrl+Alt+")
            .replace("Cmd+", "Ctrl+")
            .replace("Option+", "Alt+")
    } else {
        text.to_owned()
    };
    if !text.contains(MODS) {
        return text;
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !MODS.contains(&c) {
            out.push(c);
            continue;
        }
        // A run of modifier glyphs becomes `Ctrl+Alt+Shift+`.
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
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
        if chars.peek() == Some(&'↵') {
            chars.next();
            out.push_str("Enter");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{spell_shortcuts, split_shortcut};

    #[test]
    fn plat_matches_this_platform() {
        let got = super::plat("Find (⇧⌘G)");
        if cfg!(target_os = "macos") {
            assert_eq!(got, "Find (⇧⌘G)");
        } else {
            assert_eq!(got, "Find (Ctrl+Shift+G)");
        }
    }

    #[test]
    fn windows_and_linux_spell_ctrl_alt_shift() {
        let w = |t| spell_shortcuts(t, false);
        assert_eq!(w("Find (⇧⌘G)"), "Find (Ctrl+Shift+G)");
        assert_eq!(w("Toggle replace (⌥⌘F)"), "Toggle replace (Ctrl+Alt+F)");
        assert_eq!(w("Beautify (⌥⇧F)"), "Beautify (Alt+Shift+F)");
        assert_eq!(w("Send request (⌘↵)"), "Send request (Ctrl+Enter)");
        assert_eq!(w("Press ⌘. to cancel."), "Press Ctrl+. to cancel.");
        assert_eq!(w("Import…  (Shift+Cmd+I)"), "Import…  (Ctrl+Shift+I)");
        assert_eq!(w("save it with Cmd+S"), "save it with Ctrl+S");
        assert_eq!(w("(Cmd+Enter)"), "(Ctrl+Enter)");
        assert_eq!(w("no shortcut here"), "no shortcut here");
        for t in ["Zoom in (⌘+)", "New folder (⇧⌘N)", "Open (⌘O)", "x (Cmd+,)"] {
            let got = w(t);
            assert!(
                !got.contains(['⌘', '⇧', '⌥', '⌃']) && !got.contains("Cmd"),
                "{got}"
            );
        }
    }

    #[test]
    fn macos_spells_glyphs() {
        let m = |t| spell_shortcuts(t, true);
        assert_eq!(m("Find (⇧⌘G)"), "Find (⇧⌘G)");
        assert_eq!(m("save it with Cmd+S"), "save it with ⌘S");
        assert_eq!(m("Import…  (Shift+Cmd+I)"), "Import…  (⇧⌘I)");
    }

    #[test]
    fn long_windows_shortcuts_still_become_key_chips() {
        assert_eq!(
            split_shortcut("Find (Ctrl+Shift+G)"),
            ("Find", Some("Ctrl+Shift+G"))
        );
        assert_eq!(
            split_shortcut("Toggle (Ctrl+Alt+Shift+F)"),
            ("Toggle", Some("Ctrl+Alt+Shift+F"))
        );
        assert_eq!(split_shortcut("Find (⇧⌘G)"), ("Find", Some("⇧⌘G")));
        assert_eq!(
            split_shortcut("A note (not a key)"),
            ("A note (not a key)", None)
        );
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

// ---- settings layout ----------------------------------------------------------

/// Width of the control column in a settings row, so every control lines up.
pub const SETTINGS_CONTROL_W: f32 = 220.0;

/// A titled settings group: title and a one-line description. Follow it with
/// a [`settings_card`] of [`settings_row`]s.
pub fn settings_group(title: &str, desc: &str, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(s(4.))
        .child(
            div()
                .text_size(s(font::L))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(title.to_owned()),
        )
        .child(
            div()
                .pb(s(8.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(desc.to_owned()),
        )
}

/// The bordered card that holds a group's rows.
pub fn settings_card(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .rounded(s(radius::L))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .overflow_hidden()
}

/// One settings row: label and help text on the left (fixed column), the
/// control on the right. `first` suppresses the divider above the row.
pub fn settings_row(
    label: &str,
    help: Option<&str>,
    first: bool,
    control: impl IntoElement,
    p: Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .gap(s(24.))
        .px(s(16.))
        .py(s(12.))
        .min_h(s(52.))
        .when(!first, |d| d.border_t_1().border_color(p.c(p.hairline)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(s(2.))
                .child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.text))
                        .child(label.to_owned()),
                )
                .children(help.map(|h| {
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(plat(h))
                })),
        )
        .child(
            div()
                .flex_none()
                .w(s(SETTINGS_CONTROL_W))
                .flex()
                .items_center()
                .justify_end()
                .gap(s(8.))
                .child(control),
        )
}

/// An on/off switch; chain `.on_click(..)` on the result.
pub fn switch(id: impl Into<gpui::ElementId>, on: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex_none()
        .w(s(34.))
        .h(s(20.))
        .rounded(s(10.))
        .p(s(2.))
        .flex()
        .items_center()
        .when(on, |d| d.justify_end().bg(p.c(p.accent)))
        .when(!on, |d| {
            d.justify_start()
                .bg(p.c(p.raised))
                .border_1()
                .border_color(p.c(p.border))
        })
        .cursor_pointer()
        .tab_index(0)
        .child(div().size(s(14.)).rounded_full().bg(if on {
            p.c(p.on_accent)
        } else {
            p.c(p.faint)
        }))
}

/// A subtle "Reset" action shown beside a value that differs from its default.
pub fn reset_link(id: impl Into<gpui::ElementId>, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex_none()
        .px(s(6.))
        .h(s(22.))
        .flex()
        .items_center()
        .rounded(s(radius::S))
        .cursor_pointer()
        .text_size(s(font::XS + 0.5))
        .text_color(p.c(p.faint))
        .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.accent)))
        .child("Reset")
}

/// A 32px bordered field that holds a text input, filling its control column.
pub fn field_box(p: Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .h(s(32.))
        .px(s(10.))
        .flex()
        .items_center()
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .text_size(s(font::M))
}

/// A select trigger (label plus chevrons) filling its control column; pair
/// with a deferred menu built from [`menu_item`]s, as the auth picker does.
pub fn select_trigger(
    id: impl Into<gpui::ElementId>,
    text: &str,
    open: bool,
    p: Palette,
) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .gap(s(8.))
        .w_full()
        .h(s(32.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(if open { p.c(p.accent) } else { p.c(p.border) })
        .bg(p.c(p.panel))
        .cursor_pointer()
        .hover(move |h| h.border_color(p.c(p.accent)))
        .text_size(s(font::M))
        .text_color(p.c(p.text))
        .child(div().flex_1().truncate().child(text.to_owned()))
        .child(icon("chevrons-up-down", 14.0, p.c(p.muted)))
}
