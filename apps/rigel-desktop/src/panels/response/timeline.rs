//! The Timeline tab: where the request's time went (DNS, connect, TLS, wait,
//! download), the redirect target, and what scripts did beyond HTTP (database
//! queries, message waits, probes) on a shared time axis.

use gpui::prelude::*;
use gpui::{Div, div, relative};
use rigel_engine::Step;

use super::happened;
use crate::theme::{Palette, font, radius, s};
use crate::ui::label;

/// Per-phase timings of one response, in milliseconds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Phases {
    /// DNS lookup.
    pub dns: f64,
    /// TCP connect (and proxy tunnel).
    pub connect: f64,
    /// TLS handshake.
    pub tls: f64,
    /// Wait for the first byte.
    pub ttfb: f64,
    /// Body download.
    pub download: f64,
    /// Total wall time.
    pub total: f64,
    /// A pooled connection was reused (no DNS, connect or TLS).
    pub reused: bool,
}

/// Everything the Timeline tab shows for one response.
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    /// HTTP phases.
    pub phases: Phases,
    /// Protocol (`HTTP/1.1`, `HTTP/2`).
    pub http_version: String,
    /// The URL as written in the request (may contain variables).
    pub request_url: String,
    /// The URL after redirects.
    pub final_url: String,
    /// Script steps (db, messages, probes) in order.
    pub steps: Vec<Step>,
    /// Method of the call.
    pub method: String,
    /// Status code (`None` when unknown).
    pub status: Option<u16>,
    /// When the call started, Unix milliseconds (0: not known).
    pub started_ms: u64,
}

/// One bar: label, start and width as fractions of the axis, and its text.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    /// Row label.
    pub label: &'static str,
    /// Start offset, 0..=1.
    pub start: f32,
    /// Width, 0..=1 (at least a sliver when the phase took any time).
    pub width: f32,
    /// Duration in ms.
    pub ms: f64,
}

/// The phase bars laid out one after another on a 0..total axis. Phases that
/// took no time (a reused connection) are kept with zero width so the rows
/// stay stable.
pub fn phase_bars(ph: &Phases) -> Vec<Bar> {
    let parts = [
        ("DNS lookup", ph.dns),
        ("Connect", ph.connect),
        ("TLS handshake", ph.tls),
        ("Wait (TTFB)", ph.ttfb),
        ("Download", ph.download),
    ];
    let sum: f64 = parts.iter().map(|p| p.1).sum();
    let axis = ph.total.max(sum).max(0.001);
    let mut at = 0.0;
    parts
        .iter()
        .map(|&(label, ms)| {
            let width = if ms > 0.0 {
                ((ms / axis) as f32).max(0.006)
            } else {
                0.0
            };
            let bar = Bar {
                label,
                start: (at / axis) as f32,
                width,
                ms,
            };
            at += ms;
            bar
        })
        .collect()
}

/// Layout of script steps on an axis that ends at the last step's end.
/// Returns `(axis_ms, bars)` with fractions per step.
pub fn step_bars(steps: &[Step]) -> (u64, Vec<(f32, f32)>) {
    let axis = steps
        .iter()
        .map(|st| st.at_ms + st.duration_ms)
        .max()
        .unwrap_or(0)
        .max(1);
    let bars = steps
        .iter()
        .map(|st| {
            (
                st.at_ms as f32 / axis as f32,
                (st.duration_ms as f32 / axis as f32).max(0.006),
            )
        })
        .collect();
    (axis, bars)
}

/// Format milliseconds compactly (`0.4 ms`, `12 ms`, `1.20 s`).
pub fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else if ms >= 10.0 {
        format!("{:.0} ms", ms)
    } else {
        format!("{:.1} ms", ms)
    }
}

fn bar_row(
    name: String,
    detail: String,
    start: f32,
    width: f32,
    color: gpui::Hsla,
    dim: bool,
    p: Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(s(12.))
        .h(s(26.))
        .child(
            div()
                .w(s(150.))
                .flex_none()
                .truncate()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(name),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(s(10.))
                .rounded(s(5.))
                .bg(p.c(p.raised))
                .relative()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .h_full()
                        .left(relative(start))
                        .w(relative(width))
                        .rounded(s(5.))
                        .bg(color)
                        .when(dim, |d| d.opacity(0.4)),
                ),
        )
        .child(
            div()
                .w(s(90.))
                .flex_none()
                .text_size(s(font::S))
                .font_family(font::MONO)
                .text_color(p.c(p.text))
                .child(detail),
        )
}

/// Render the Timeline tab.
pub fn view(t: &Timeline, p: Palette) -> Div {
    let ph = &t.phases;
    let colors = [p.accent, p.ok, p.warn, p.accent_hi, p.ok];
    let rows = phase_bars(ph).into_iter().enumerate().map(|(i, b)| {
        let skipped = ph.reused && i < 3;
        bar_row(
            b.label.to_owned(),
            if skipped {
                "reused".to_owned()
            } else {
                fmt_ms(b.ms)
            },
            b.start,
            b.width,
            p.c(colors[i]),
            skipped,
            p,
        )
    });
    let redirected = !t.request_url.is_empty()
        && !t.request_url.contains("{{")
        && t.final_url != t.request_url
        && !t.final_url.is_empty();
    let call = happened::HttpCall {
        method: t.method.clone(),
        url: t.request_url.clone(),
        status: t.status,
        ms: ph.total.round() as u64,
    };
    let events = happened::from_send(Some(&call), &t.steps);
    let mut col = div()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .p(s(16.))
        .gap(s(4.))
        .child(label("What happened", p))
        .child(happened::view(
            &events,
            t.started_ms,
            crate::panels::host::tz_offset_min(),
            p,
        ))
        .child(div().h(s(10.)))
        .child(label("Request phases", p))
        .child(div().h(s(4.)))
        .children(rows)
        .child(
            div()
                .mt(s(6.))
                .flex()
                .gap(s(14.))
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(format!("Total {}", fmt_ms(ph.total)))
                .when(!t.http_version.is_empty(), |d| {
                    d.child(t.http_version.clone())
                })
                .when(ph.reused, |d| d.child("Connection reused")),
        );
    if redirected {
        col = col
            .child(div().h(s(10.)))
            .child(label("Redirects", p))
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!("{}  ->  {}", t.request_url, t.final_url)),
            );
    }
    if !t.steps.is_empty() {
        let (axis, bars) = step_bars(&t.steps);
        col = col
            .child(div().h(s(10.)))
            .child(label("Script steps", p))
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!(
                        "Time axis 0 to {} ms from the start of the request",
                        axis
                    )),
            )
            .children(t.steps.iter().zip(bars).map(|(st, (start, width))| {
                let color = if st.ok { p.c(p.accent) } else { p.c(p.err) };
                bar_row(
                    format!("{} {}", st.kind, st.name),
                    format!("{} ms", st.duration_ms),
                    start,
                    width,
                    color,
                    false,
                    p,
                )
                .id(gpui::SharedString::from(format!("step-{}", st.at_ms)))
                .rounded(s(radius::S))
                .tooltip(crate::ui::tip(format!("{}: {}", st.target, st.outcome)))
            }));
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_lay_out_in_sequence_on_the_total() {
        let ph = Phases {
            dns: 10.0,
            connect: 20.0,
            tls: 30.0,
            ttfb: 40.0,
            download: 0.0,
            total: 100.0,
            reused: false,
        };
        let b = phase_bars(&ph);
        assert_eq!(b.len(), 5);
        assert!((b[1].start - 0.1).abs() < 1e-6);
        assert!((b[3].start - 0.6).abs() < 1e-6);
        assert!((b[3].width - 0.4).abs() < 1e-6);
        assert_eq!(b[4].width, 0.0);
    }

    #[test]
    fn reused_connection_has_empty_connect_phases() {
        let ph = Phases {
            ttfb: 5.0,
            download: 1.0,
            total: 6.0,
            reused: true,
            ..Phases::default()
        };
        let b = phase_bars(&ph);
        assert!(b[..3].iter().all(|x| x.width == 0.0));
        assert!(b[3].start.abs() < 1e-6);
    }

    #[test]
    fn axis_never_collapses() {
        let b = phase_bars(&Phases::default());
        assert!(b.iter().all(|x| x.width == 0.0 && x.start == 0.0));
    }

    #[test]
    fn steps_scale_to_the_last_end() {
        let st = |at, d| Step {
            kind: "db".into(),
            name: "query".into(),
            target: String::new(),
            at_ms: at,
            duration_ms: d,
            ok: true,
            outcome: String::new(),
            artifact: None,
        };
        let (axis, bars) = step_bars(&[st(0, 50), st(50, 50)]);
        assert_eq!(axis, 100);
        assert!((bars[1].0 - 0.5).abs() < 1e-6);
        assert!((bars[1].1 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn formats_durations() {
        assert_eq!(fmt_ms(0.42), "0.4 ms");
        assert_eq!(fmt_ms(12.4), "12 ms");
        assert_eq!(fmt_ms(1200.0), "1.20 s");
    }
}
