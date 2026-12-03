//! Shared diff widgets: field-level before/after rows and a coloured raw diff.
//! Used by the Changes tab and the pull request review.

use gpui::prelude::*;
use gpui::{Div, FontWeight, Hsla, div};
use rigel_vcs::{FieldChange, FileDiff};

use crate::theme::{Palette, font, radius, s};
use crate::ui::badge;

/// Longest value shown in a before/after box.
const MAX_CHARS: usize = 900;
const MAX_LINES: usize = 14;

/// Colour for a file status.
pub fn status_color(status: &str, p: Palette) -> Hsla {
    p.c(match status {
        "added" => p.ok,
        "deleted" => p.err,
        "renamed" => p.info,
        _ => p.warn,
    })
}

/// The item badge where the method goes: HTTP method or kind (`KAFKA`, `gRPC`, ...),
/// cased, shortened and coloured as the sidebar draws it.
pub fn item_badge(m: &str, p: Palette, w: f32) -> Div {
    let m = crate::proto_tab::badge_case(m);
    crate::ui::method_label(crate::model::short_method(&m), p, w)
}

/// Badge such as `modified`.
pub fn status_badge(status: &str, p: Palette) -> Div {
    badge(status.to_owned(), status_color(status, p))
}

fn clip(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        if i >= MAX_LINES || out.len() >= MAX_CHARS {
            out.push_str("\n…");
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.is_empty() { text.to_owned() } else { out }
}

fn value_box(text: Option<&str>, tint: Hsla, empty: &str, p: Palette) -> Div {
    let (body, color) = match text {
        Some("") => ("(empty)".to_owned(), p.c(p.faint)),
        Some(t) => (clip(t), p.c(p.text)),
        None => (empty.to_owned(), p.c(p.faint)),
    };
    div()
        .flex_1()
        .min_w_0()
        .px(s(8.))
        .py(s(5.))
        .rounded(s(radius::S))
        .bg(tint.opacity(if text.is_some() { 0.13 } else { 0.04 }))
        .border_1()
        .border_color(tint.opacity(0.35))
        .font_family(font::MONO)
        .text_size(s(font::S))
        .text_color(color)
        .child(body)
}

/// One changed field: group tag, path, then before and after side by side.
pub fn field_row(f: &FieldChange, p: Palette) -> Div {
    let kind = match (&f.before, &f.after) {
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        _ => "changed",
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(s(5.))
        .py(s(8.))
        .border_b_1()
        .border_color(p.c(p.hairline))
        .child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(badge(f.group.to_owned(), p.c(p.accent)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.c(p.text))
                        .child(if f.path == f.group {
                            String::new()
                        } else {
                            f.path.clone()
                        }),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(kind),
                ),
        )
        .child(
            div()
                .flex()
                .gap(s(8.))
                .child(value_box(f.before.as_deref(), p.c(p.err), "(not set)", p))
                .child(value_box(f.after.as_deref(), p.c(p.ok), "(removed)", p)),
        )
}

/// The semantic diff of one file: every changed field, or a note.
pub fn fields(fd: &FileDiff, p: Palette) -> Div {
    let col = div().flex().flex_col().flex_none();
    if fd.fields.is_empty() {
        let note = if fd.kind == "other" {
            "Not a collection file: switch to Raw to see the text diff."
        } else if fd.status == "renamed" {
            "Moved without changing any field."
        } else {
            "No field changed (formatting or ordering only). Switch to Raw for the text diff."
        };
        return col.child(
            div()
                .py(s(10.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(note),
        );
    }
    col.children(fd.fields.iter().map(|f| field_row(f, p)))
}

fn line_style(line: &str, p: Palette) -> (Hsla, Option<Hsla>) {
    match line.chars().next() {
        Some('+') if !line.starts_with("+++") => (p.c(p.ok), Some(p.c(p.ok).opacity(0.10))),
        Some('-') if !line.starts_with("---") => (p.c(p.err), Some(p.c(p.err).opacity(0.10))),
        Some('@') => (p.c(p.info), None),
        _ => (p.c(p.muted), None),
    }
}

/// One raw diff line.
pub fn raw_line(line: &str, p: Palette) -> Div {
    let (fg, bg) = line_style(line, p);
    div()
        .flex_none()
        .px(s(8.))
        .font_family(font::MONO)
        .text_size(s(font::S))
        .text_color(fg)
        .when_some(bg, |d, b| d.bg(b))
        .child(if line.is_empty() {
            " ".to_owned()
        } else {
            line.to_owned()
        })
}

/// A coloured unified diff (header lines skipped).
pub fn raw(text: &str, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .rounded(s(radius::S))
        .border_1()
        .border_color(p.c(p.hairline))
        .bg(p.c(p.panel))
        .py(s(4.))
        .children(
            text.lines()
                .filter(|l| {
                    !(l.starts_with("diff --git")
                        || l.starts_with("index ")
                        || l.starts_with("--- ")
                        || l.starts_with("+++ ")
                        || l.starts_with("new file mode")
                        || l.starts_with("deleted file mode"))
                })
                .map(|l| raw_line(l, p)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_values_are_clipped_to_a_few_lines() {
        let long = (0..40)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let c = clip(&long);
        assert!(c.lines().count() <= MAX_LINES + 1);
        assert!(c.ends_with('…'));
        assert_eq!(clip("short"), "short");
    }
}
