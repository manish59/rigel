//! Line charts for the load view, drawn with gpui paths and quads.

use gpui::prelude::*;
use gpui::{Div, Hsla, PathBuilder, canvas, div, fill, point, px, size};

use crate::theme::{Palette, font, radius, s};

/// One line of a chart.
pub struct Line {
    /// Legend text.
    pub name: &'static str,
    /// Stroke color.
    pub color: Hsla,
    /// One value per second.
    pub values: Vec<f64>,
}

/// Round `v` up to a tidy axis maximum (1, 2, 5 times a power of ten).
pub fn nice_max(v: f64) -> f64 {
    if v <= 0.0 || !v.is_finite() {
        return 1.0;
    }
    let mag = 10f64.powf(v.log10().floor());
    let n = v / mag;
    let step = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * mag
}

fn axis(v: f64, unit: &str) -> String {
    let n = if v >= 10.0 || v == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    format!("{n}{unit}")
}

/// A titled chart card of fixed height. `x_secs` is the width of the x axis
/// in seconds (the planned run length, or what has been drawn so far).
pub fn chart(title: &str, unit: &str, lines: Vec<Line>, x_secs: usize, p: Palette) -> Div {
    let ymax = nice_max(
        lines
            .iter()
            .flat_map(|l| l.values.iter().copied())
            .fold(0.0, f64::max),
    );
    let grid = p.c(p.hairline);
    let legend = lines.iter().map(|l| {
        div()
            .flex()
            .items_center()
            .gap(s(5.))
            .child(div().w(s(10.)).h(s(3.)).rounded(s(2.)).bg(l.color))
            .child(l.name)
    });
    let legend: Vec<_> = legend.collect();
    let paint_lines: Vec<(Hsla, Vec<f64>)> =
        lines.into_iter().map(|l| (l.color, l.values)).collect();
    let xmax = x_secs.max(1) as f32;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .h(s(158.))
        .p(s(10.))
        .gap(s(6.))
        .rounded(s(radius::L))
        .border_1()
        .border_color(p.c(p.hairline))
        .bg(p.c(p.panel))
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(s(12.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(
                    div()
                        .text_color(p.c(p.text))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .children(legend),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(s(6.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .justify_between()
                        .items_end()
                        .w(s(44.))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(axis(ymax, unit))
                        .child(axis(ymax / 2.0, unit))
                        .child(axis(0.0, unit)),
                )
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            for i in 0..3 {
                                let y = bounds.origin.y + bounds.size.height * (i as f32 / 2.0);
                                window.paint_quad(fill(
                                    gpui::Bounds {
                                        origin: point(bounds.origin.x, y - px(0.5)),
                                        size: size(bounds.size.width, px(1.0)),
                                    },
                                    grid,
                                ));
                            }
                            for (color, values) in &paint_lines {
                                let at = |i: usize, v: f64| {
                                    let fx = (i as f32 / xmax).clamp(0.0, 1.0);
                                    let fy = (v / ymax).clamp(0.0, 1.0) as f32;
                                    point(
                                        bounds.origin.x + bounds.size.width * fx,
                                        bounds.origin.y + bounds.size.height * (1.0 - fy),
                                    )
                                };
                                match values.len() {
                                    0 => {}
                                    1 => {
                                        let pt = at(0, values[0]);
                                        window.paint_quad(fill(
                                            gpui::Bounds {
                                                origin: point(pt.x - px(2.0), pt.y - px(2.0)),
                                                size: size(px(4.0), px(4.0)),
                                            },
                                            *color,
                                        ));
                                    }
                                    _ => {
                                        let mut pb = PathBuilder::stroke(px(1.75));
                                        for (i, v) in values.iter().enumerate() {
                                            if i == 0 {
                                                pb.move_to(at(i, *v));
                                            } else {
                                                pb.line_to(at(i, *v));
                                            }
                                        }
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, *color);
                                        }
                                    }
                                }
                            }
                        },
                    )
                    .flex_1()
                    .h_full(),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .justify_between()
                .pl(s(50.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child("0s")
                .child(format!("{}s", x_secs.max(1))),
        )
}

#[cfg(test)]
mod tests {
    use super::nice_max;

    #[test]
    fn axis_maxima_are_tidy() {
        assert_eq!(nice_max(0.0), 1.0);
        assert_eq!(nice_max(0.7), 1.0);
        assert_eq!(nice_max(130.0), 200.0);
        assert_eq!(nice_max(4200.0), 5000.0);
        assert_eq!(nice_max(7.0), 10.0);
    }
}
