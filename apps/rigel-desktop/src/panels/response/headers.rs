//! Response Headers view: a two-column table.

use gpui::prelude::*;
use gpui::{FontWeight, IntoElement, div};

use crate::theme::{Palette, font, s};

/// Render the headers table.
pub fn view(headers: &[(String, String)], p: Palette) -> impl IntoElement {
    div()
        .id("resp-headers")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py(s(6.))
        .children(headers.iter().map(|(k, v)| {
            div()
                .flex()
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
        }))
}
