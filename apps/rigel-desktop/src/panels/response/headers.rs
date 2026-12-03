//! Response Headers view: a two-column table.

use gpui::prelude::*;
use gpui::{App, FontWeight, IntoElement, Window, div};

use crate::theme::{Palette, font, s};

/// Render the headers table.
pub fn view(
    headers: &[(String, String)],
    p: Palette,
    on_set: impl Fn(String, String, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_set = std::rc::Rc::new(on_set);
    div()
        .id("resp-headers")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py(s(6.))
        .children(headers.iter().enumerate().map(|(ix, (k, v))| {
            let copy_text = format!("{k}: {v}");
            let (set_name, set_value, cb) = (k.clone(), v.clone(), on_set.clone());
            div()
                .id(("hdr-row", ix))
                .group("hdr-row")
                .flex()
                .items_start()
                .gap(s(16.))
                .px(s(16.))
                .py(s(5.))
                .text_size(s(font::S + 0.5))
                .child(
                    div()
                        .w(s(210.))
                        .flex_none()
                        .font_family(font::MONO)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.c(p.tok_key))
                        .child(k.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(font::MONO)
                        .text_color(p.c(p.text))
                        .child(v.clone()),
                )
                .child(
                    div()
                        .id(("hdr-set", ix))
                        .flex_none()
                        .px(s(6.))
                        .h(s(18.))
                        .flex()
                        .items_center()
                        .rounded(s(4.))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .bg(p.c(p.raised))
                        .cursor_pointer()
                        .invisible()
                        .group_hover("hdr-row", |g| g.visible())
                        .on_click(move |_, window, cx| {
                            cb(set_name.clone(), set_value.clone(), window, cx)
                        })
                        .child("Set variable"),
                )
                .child(
                    div()
                        .id(("hdr-copy", ix))
                        .flex_none()
                        .px(s(6.))
                        .h(s(18.))
                        .flex()
                        .items_center()
                        .rounded(s(4.))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .bg(p.c(p.raised))
                        .cursor_pointer()
                        .invisible()
                        .group_hover("hdr-row", |g| g.visible())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_text.clone(),
                            ))
                        })
                        .child("Copy"),
                )
        }))
}
