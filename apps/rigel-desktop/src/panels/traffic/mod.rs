//! Traffic tools: the mock server, the proxy / interceptor and network checks.
//!
//! Three session-long views the tool host keeps alive (so servers keep running
//! while a window is closed). They share the small helpers below so tables,
//! fields and detail panes look the same everywhere.

// Accessors the tests (and the host) use; not every one is called by the binary.
#![allow(dead_code)]

pub mod demo;
pub mod mock;
pub mod netcheck;
pub mod proxy;

use gpui::prelude::*;
use gpui::{Div, Entity, FontWeight, Hsla, SharedString, div};
use gpui_component::input::{Input, InputState};

use crate::theme::{Palette, font, radius, s};

/// A bordered text field with a definite width (never shrinks, never overlaps).
pub fn field(input: &Entity<InputState>, w: f32, p: Palette) -> Div {
    div()
        .w(s(w))
        .flex_none()
        .h(s(crate::theme::control_h()))
        .flex()
        .items_center()
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .px(s(6.))
        .child(Input::new(input).appearance(false).bordered(false))
}

/// Like [`field`] but takes the remaining width of the row.
pub fn field_flex(input: &Entity<InputState>, p: Palette) -> Div {
    div()
        .flex_1()
        .min_w(s(120.))
        .h(s(crate::theme::control_h()))
        .flex()
        .items_center()
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .px(s(6.))
        .child(Input::new(input).appearance(false).bordered(false))
}

/// A small uppercase section label.
pub fn section(text: &str, p: Palette) -> Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

/// A table header cell: `w` is a fixed width, `None` takes the rest.
pub fn th(text: &str, w: Option<f32>, p: Palette) -> Div {
    let d = div()
        .px(s(6.))
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .overflow_hidden()
        .whitespace_nowrap()
        .child(text.to_uppercase());
    cell_width(d, w)
}

/// A table body cell with the same width rule as [`th`].
pub fn td(content: impl Into<SharedString>, w: Option<f32>, color: Hsla) -> Div {
    let d = div()
        .px(s(6.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(s(font::S))
        .text_color(color)
        .child(content.into());
    cell_width(d, w)
}

fn cell_width(d: Div, w: Option<f32>) -> Div {
    match w {
        Some(w) => d.w(s(w)).flex_none(),
        None => d.flex_1().min_w_0(),
    }
}

/// A table header strip.
pub fn thead(p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .h(s(24.))
        .bg(p.c(p.chrome))
        .border_b_1()
        .border_color(p.c(p.hairline))
}

/// Monospace block for bodies and headers.
pub fn mono(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .font_family(font::MONO)
        .text_size(s(font::S))
        .text_color(p.c(p.text))
        .child(text.into())
}

/// `key  value` line used in detail panes.
pub fn kv(key: &str, value: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .flex()
        .gap(s(8.))
        .text_size(s(font::S))
        .child(
            div()
                .w(s(84.))
                .flex_none()
                .text_color(p.c(p.faint))
                .child(key.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(p.c(p.text))
                .child(value.into()),
        )
}

/// Human size: `812 B`, `4.2 KB`.
pub fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// Parse a TCP port field (1-65535, or 0 for "pick one").
pub fn parse_port(text: &str) -> Result<u16, String> {
    text.trim()
        .parse::<u16>()
        .map_err(|_| format!("{:?} is not a port (0-65535)", text.trim()))
}

/// `HH:MM:SS` of a Unix-epoch millisecond time in the local zone.
pub fn clock_s(at_ms: u64, tz_offset_min: i32) -> String {
    const DAY_MS: i64 = 86_400_000;
    let ms = (at_ms as i64 + tz_offset_min as i64 * 60_000).rem_euclid(DAY_MS);
    format!(
        "{:02}:{:02}:{:02}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60
    )
}
