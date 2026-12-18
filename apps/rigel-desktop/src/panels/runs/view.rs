//! Rendering of the Runs window.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, Hsla, SharedString, Stateful, Window, div,
    relative, uniform_list,
};
use gpui_component::input::Input;
use rigel_engine::run_store::diff::{ChangeKind, StepChangeKind};
use rigel_engine::run_store::{self, RunMeta};
use rigel_script::TestStatus;

use super::model::{self, Row};
use super::{DetailTab, InspectTab, NoteKind, Pane, RunsView, Sel};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label, pill, vscroll};

/// Button emphasis.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The one main action of a pane.
    Primary,
    /// Everything else.
    Normal,
    /// Destructive.
    Danger,
}

/// A text button.
pub fn btn(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    kind: Kind,
    p: Palette,
) -> Stateful<Div> {
    let (fg, bg, border) = match kind {
        Kind::Primary => (p.on_accent, Some(p.accent), p.accent),
        Kind::Normal => (p.text, None, p.border),
        Kind::Danger => (p.err, None, p.err),
    };
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(26.))
        .px(s(11.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .font_weight(if kind == Kind::Primary {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(p.c(fg))
        .border_1()
        .border_color(p.c(border))
        .when_some(bg, |d, b| d.bg(p.c(b)))
        .hover(move |st| {
            if kind == Kind::Primary {
                st.bg(p.c(p.accent_hi))
            } else {
                st.bg(p.c(p.raised))
            }
        })
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .whitespace_nowrap()
        .child(text.into())
}

fn chip(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    on: bool,
    p: Palette,
) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .h(s(24.))
        .px(s(9.))
        .rounded(s(radius::S))
        .cursor_pointer()
        .text_size(s(font::S))
        .border_1()
        .border_color(p.c(if on { p.accent } else { p.border }))
        .text_color(p.c(if on { p.accent } else { p.muted }))
        .when(on, |d| d.bg(p.c(p.accent).opacity(0.12)))
        .hover(move |st| st.bg(p.c(p.raised)))
        .whitespace_nowrap()
        .child(text.into())
}

fn dot(color: Hsla) -> Div {
    div().size(s(8.)).flex_none().rounded_full().bg(color)
}

fn stat_card(title: &str, value: impl Into<SharedString>, color: u32, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(s(2.))
        .px(s(12.))
        .py(s(8.))
        .min_w(s(104.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .child(label(title, p))
        .child(
            div()
                .text_size(s(font::L + 3.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(color))
                .child(value.into()),
        )
}

fn note_color(kind: NoteKind, p: Palette) -> u32 {
    match kind {
        NoteKind::Info => p.muted,
        NoteKind::Ok => p.ok,
        NoteKind::Err => p.err,
    }
}

fn header_bar(p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .flex_none()
        .min_h(s(44.))
        .px(s(14.))
        .border_b_1()
        .border_color(p.c(p.border))
}

/// Height of the "Last runs" chart.
const SPARK_H: f32 = 40.0;

fn spark(bars: &[model::Bar], tz_offset_min: i32, p: Palette) -> Div {
    let now = run_store::now_ms();
    div()
        .flex()
        .items_end()
        .gap(s(4.))
        .h(s(SPARK_H))
        .children(bars.iter().enumerate().map(|(i, b)| {
            let color = p.c(if b.ok { p.ok } else { p.err });
            crate::qa::idiv(("runs-spark", i))
                .flex()
                .items_end()
                .h_full()
                .w(s(10.))
                .tooltip(crate::ui::tip(model::bar_tip(b, now, tz_offset_min)))
                .child(
                    div()
                        .w_full()
                        .h(s(SPARK_H) * b.height)
                        .rounded_t(s(2.))
                        .bg(color.opacity(0.85))
                        .hover(move |st| st.bg(color)),
                )
        }))
}

fn field_label(text: &str, p: Palette) -> Div {
    div().w(s(120.)).flex_none().child(label(text, p))
}

fn input_box(
    p: Palette,
    input: &gpui::Entity<gpui_component::input::InputState>,
    h: Option<f32>,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .when_some(h, |d, h| d.h(s(h)))
        .px(s(8.))
        .py(s(3.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S + 0.5))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

impl RunsView {
    // ---- left: configurations -------------------------------------------------

    fn left(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().p(s(8.)).gap(s(4.));
        let all_on = self.sel == Sel::All;
        list = list.child(
            crate::qa::idiv("runs-all")
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(34.))
                .px(s(10.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .bg(p.c(if all_on { p.raised } else { p.chrome }))
                .hover(move |st| st.bg(p.c(p.raised)))
                .text_size(s(font::M))
                .on_click(cx.listener(|this, _, _, cx| this.select(Sel::All, cx)))
                .child(div().flex_1().child("All runs"))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(self.all_runs.len().to_string()),
                ),
        );
        list = list.child(
            div()
                .px(s(10.))
                .pt(s(8.))
                .pb(s(2.))
                .child(label("Saved configurations", p)),
        );
        for (i, (_, c)) in self.configs.iter().enumerate() {
            let on = self.sel == Sel::Config(i);
            let latest = self.latest_of(&c.name);
            let status = latest
                .map(|m| if m.success { p.ok } else { p.err })
                .unwrap_or(p.faint);
            let scope = if c.selection.is_empty() {
                "Whole folder".to_owned()
            } else {
                format!("{} selected", c.selection.len())
            };
            let mut meta = vec![scope];
            if let Some(e) = &c.environment {
                meta.push(e.clone());
            }
            if !c.matrix.is_empty() {
                meta.push(format!("{} combos", c.matrix_combinations().len()));
            }
            list = list.child(
                crate::qa::idiv(("runs-cfg", i))
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .px(s(10.))
                    .py(s(7.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .bg(p.c(if on { p.raised } else { p.chrome }))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(Sel::Config(i), cx)))
                    .child(div().pt(s(5.)).child(dot(p.c(status))))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(s(1.))
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(c.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .truncate()
                                    .child(meta.join("  ·  ")),
                            )
                            .children((!c.description.is_empty()).then(|| {
                                crate::qa::idiv(("runs-cfg-desc", i))
                                    .tooltip(crate::ui::tip(c.description.clone()))
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .truncate()
                                    .child(c.description.clone())
                            })),
                    ),
            );
        }
        if self.configs.is_empty() {
            list = list.child(
                div()
                    .px(s(10.))
                    .py(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(
                        "No saved runs yet. Create one, or use \"Save as run configuration\" in the Runner.",
                    ),
            );
        }
        let busy = self.live.is_some();
        div()
            .flex()
            .flex_col()
            .w(s(268.))
            .flex_none()
            .h_full()
            .bg(p.c(p.chrome))
            .border_r_1()
            .border_color(p.c(p.border))
            .child(
                header_bar(p)
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Runs"),
                    )
                    .child(
                        btn("runs-new", "New", Kind::Normal, p)
                            .on_click(cx.listener(|this, _, w, cx| this.new_config(w, cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("runs-left", window, cx, list)),
            )
            .children(self.selected_config().map(|_| {
                let ix = match self.sel {
                    Sel::Config(i) => i,
                    Sel::All => 0,
                };
                let confirm = self.confirm_delete == Some(ix);
                div()
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .p(s(10.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .child(
                                btn("runs-run", "Run", Kind::Primary, p)
                                    .when(busy, |d| d.opacity(0.5))
                                    .on_click(cx.listener(|this, _, _, cx| this.run_selected(cx))),
                            )
                            .child(
                                btn("runs-run-with", "Run with...", Kind::Normal, p)
                                    .when(busy, |d| d.opacity(0.5))
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.open_run_with(w, cx)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .child(
                                btn("runs-edit", "Edit", Kind::Normal, p).on_click(
                                    cx.listener(|this, _, w, cx| this.edit_config(w, cx)),
                                ),
                            )
                            .child(
                                btn("runs-dup", "Duplicate", Kind::Normal, p).on_click(
                                    cx.listener(|this, _, _, cx| this.duplicate_config(cx)),
                                ),
                            )
                            .child(
                                btn(
                                    "runs-del",
                                    if confirm { "Confirm delete" } else { "Delete" },
                                    Kind::Danger,
                                    p,
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.delete_config(ix, cx)),
                                ),
                            ),
                    )
            }))
            .into_any_element()
    }

    // ---- middle: history ------------------------------------------------------

    fn history_row(
        &self,
        m: &RunMeta,
        ix: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open = self.detail.as_ref().is_some_and(|d| d.meta.id == m.id)
            && matches!(self.pane, Pane::Detail);
        let picked = self.compare_pick.as_deref() == Some(m.id.as_str());
        let id = m.id.clone();
        let id2 = m.id.clone();
        let color = if m.cancelled {
            p.warn
        } else if m.success {
            p.ok
        } else {
            p.err
        };
        let name = match (&self.sel, &m.config) {
            (Sel::All, Some(c)) => c.clone(),
            (Sel::All, None) => "Ad hoc run".to_owned(),
            _ => model::fmt_when(m.started_ms, run_store::now_ms(), self.tz_offset_min),
        };
        let sub = match self.sel {
            Sel::All => model::fmt_when(m.started_ms, run_store::now_ms(), self.tz_offset_min),
            _ => m
                .environment
                .clone()
                .unwrap_or_else(|| "No environment".into()),
        };
        crate::qa::idiv(("runs-hist", ix))
            .w_full()
            .flex()
            .items_center()
            .gap(s(10.))
            .h(s(54.))
            .px(s(12.))
            .cursor_pointer()
            .border_b_1()
            .border_color(p.c(p.border))
            .bg(p.c(if open { p.raised } else { p.bg }))
            .hover(move |st| st.bg(p.c(p.raised)))
            .on_click(cx.listener(move |this, _, _, cx| this.open_run(&id, cx)))
            .child(dot(p.c(color)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(2.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(name),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(sub)
                            .child(div().text_color(p.c(p.faint)).child(m.source.clone())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(s(2.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .child(
                                div()
                                    .text_color(p.c(p.ok))
                                    .child(format!("{} passed", m.tests_passed)),
                            )
                            .children((m.tests_failed > 0).then(|| {
                                div()
                                    .text_color(p.c(p.err))
                                    .child(format!("{} failed", m.tests_failed))
                            })),
                    )
                    .child(
                        div()
                            .text_color(p.c(p.faint))
                            .child(model::fmt_duration(m.duration_ms)),
                    ),
            )
            .child(
                icon_btn(
                    ("runs-cmp", ix),
                    if picked { "@check Picked" } else { "Compare" },
                    if picked {
                        "Picked for compare: pick a second run, or click again to cancel"
                    } else {
                        "Compare this run with another one"
                    },
                    p,
                )
                .flex_none()
                .when(picked, |d| d.text_color(p.c(p.accent)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.pick_for_compare(&id2, cx)
                })),
            )
    }

    fn middle(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let hist: Vec<RunMeta> = self.history().into_iter().cloned().collect();
        let (title, is_config) = match self.selected_config() {
            Some((_, c)) => (c.name.clone(), true),
            None => ("All runs".to_owned(), false),
        };
        let bars = model::sparkline(&hist, 24);
        let rate = model::pass_rate(&hist.iter().take(24).cloned().collect::<Vec<_>>());
        let count = hist.len();
        let body: AnyElement = if hist.is_empty() {
            empty_state(
                "No runs yet",
                "Every run from the desktop app or `rigel run --save-results` shows up here.",
                p,
            )
            .into_any_element()
        } else {
            let hist = std::sync::Arc::new(hist);
            uniform_list(
                "runs-history",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                    range
                        .filter_map(|ix| {
                            let m = hist.get(ix)?;
                            Some(this.history_row(m, ix, p, cx))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll_history.clone())
            .w_full()
            .flex_1()
            .into_any_element()
        };
        let keep = self.retention.keep_last.unwrap_or(0);
        div()
            .flex()
            .flex_col()
            .w(s(372.))
            .flex_none()
            .h_full()
            .bg(p.c(p.bg))
            .border_r_1()
            .border_color(p.c(p.border))
            .child(
                header_bar(p)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .gap(s(6.))
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().min_w_0().truncate().child(title))
                            .children(is_config.then(|| {
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(p.c(p.muted))
                                    .child("· History")
                            })),
                    )
                    .child(
                        crate::ui::button(
                            "runs-load-test",
                            "Load test",
                            Some("zap"),
                            crate::ui::BtnKind::Secondary,
                            crate::ui::BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::ToggleLoad), cx)
                        }),
                    )
                    .children(rate.map(|r| {
                        pill(
                            format!("{:.0}% pass", r * 100.0),
                            p.c(if r >= 0.999 {
                                p.ok
                            } else if r >= 0.8 {
                                p.warn
                            } else {
                                p.err
                            }),
                        )
                    })),
            )
            .children((!bars.is_empty()).then(|| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(s(14.))
                    .py(s(8.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(2.))
                            .gap(s(6.))
                            .child(label("Last runs (bar height is duration)", p))
                            .child(spark(&bars, self.tz_offset_min, p)),
                    )
            }))
            .child(body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .flex_none()
                    .h(s(36.))
                    .px(s(14.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Keep last")
                    .child(
                        icon_btn("runs-keep-dec", "-", "Keep fewer runs", p).on_click(cx.listener(
                            move |this, _, _, cx| this.set_retention(keep.saturating_sub(10), cx),
                        )),
                    )
                    .child(div().text_color(p.c(p.text)).child(keep.to_string()))
                    .child(
                        icon_btn("runs-keep-inc", "+", "Keep more runs", p).on_click(
                            cx.listener(move |this, _, _, cx| this.set_retention(keep + 10, cx)),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(p.c(p.faint))
                            .child("runs per folder, local only"),
                    ),
            )
            .into_any_element()
    }

    // ---- right ----------------------------------------------------------------

    fn right(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.pane {
            Pane::Empty => div()
                .flex()
                .flex_col()
                .flex_1()
                .child(
                    self.note
                        .clone()
                        .map(|(kind, n)| {
                            div()
                                .px(s(14.))
                                .py(s(8.))
                                .text_size(s(font::S))
                                .text_color(p.c(note_color(kind, p)))
                                .child(n)
                        })
                        .unwrap_or_else(div),
                )
                .child(empty_state(
                    "Pick a run",
                    "Select a run from the history to see its requests, assertions and timings, or press Run on a configuration.",
                    p,
                ))
                .into_any_element(),
            Pane::Live => self.live_pane(p, cx),
            Pane::Detail => self.detail_pane(p, window, cx),
            Pane::Compare => self.compare_pane(p, window, cx),
            Pane::Editor => self.editor_pane(p, window, cx),
            Pane::RunWith => self.run_with_pane(p, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(body)
            .into_any_element()
    }

    fn live_pane(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(l) = &self.live else {
            return div().into_any_element();
        };
        let frac = if l.expected == 0 {
            0.0
        } else {
            (l.done as f32 / l.expected as f32).min(1.0)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .child(
                header_bar(p)
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Running {}", l.name)),
                    )
                    .child(
                        btn("runs-stop", "Stop", Kind::Danger, p)
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(10.))
                    .p(s(16.))
                    .child(
                        div()
                            .h(s(6.))
                            .w_full()
                            .rounded(s(3.))
                            .bg(p.c(p.raised))
                            .child(
                                div()
                                    .h_full()
                                    .rounded(s(3.))
                                    .bg(p.c(if l.failed > 0 { p.err } else { p.ok }))
                                    .w(relative(frac)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(10.))
                            .child(stat_card(
                                "Done",
                                format!("{} / {}", l.done, l.expected.max(l.done)),
                                p.text,
                                p,
                            ))
                            .child(stat_card(
                                "Failing",
                                l.failed.to_string(),
                                if l.failed > 0 { p.err } else { p.ok },
                                p,
                            )),
                    )
                    .children(l.failures.iter().map(|f| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .truncate()
                            .child(f.clone())
                    })),
            )
            .into_any_element()
    }

    // ---- detail ---------------------------------------------------------------

    fn detail_pane(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(d) = &self.detail else {
            return div().into_any_element();
        };
        let m = d.meta.clone();
        let cfg_name = m.config.clone().unwrap_or_else(|| "Ad hoc run".into());
        let failed_any = model::has_detail_failures(&m, &d.summary);
        let packet_copied = self.packet_copied.is_some();
        let (color, word) = if m.cancelled {
            (p.warn, "Cancelled")
        } else if m.success {
            (p.ok, "Passed")
        } else {
            (p.err, "Failed")
        };
        let slowest = d.summary.results.iter().max_by_key(|r| r.time_ms);
        let (is_baseline, has_responses) = (d.is_baseline, d.has_responses);
        let check = d.baseline_check.clone();
        let tab = self.detail_tab;
        let header = header_bar(p)
            .flex_wrap()
            .py(s(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(s(220.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(
                                div()
                                    .text_size(s(font::L))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(cfg_name),
                            )
                            .child(pill(word, p.c(color))),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!(
                                "{}  ·  {}  ·  seed {}  ·  {}",
                                model::fmt_when(
                                    m.started_ms,
                                    run_store::now_ms(),
                                    self.tz_offset_min
                                ),
                                m.environment
                                    .clone()
                                    .unwrap_or_else(|| "no environment".into()),
                                m.seed,
                                m.source
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(s(6.))
                    .child(
                        btn("run-again", "Re-run", Kind::Primary, p)
                            .when(self.live.is_some(), |d| d.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.rerun(false, cx))),
                    )
                    .child(
                        btn("run-failed", "Re-run failed only", Kind::Normal, p)
                            .when(!failed_any, |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _, _, cx| this.rerun(true, cx))),
                    )
                    .children(failed_any.then(|| {
                        btn(
                            "run-copy-packet",
                            if packet_copied {
                                "Copied failure packet"
                            } else {
                                "Copy Failure Packet for Agent"
                            },
                            Kind::Normal,
                            p,
                        )
                        .when(packet_copied, |d| {
                            d.border_color(p.c(p.ok)).text_color(p.c(p.ok))
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_failure_packet(cx);
                        }))
                    }))
                    .child(
                        btn("run-compare-prev", "Compare with previous", Kind::Normal, p)
                            .on_click(cx.listener(|this, _, _, cx| this.compare_with_previous(cx))),
                    )
                    .child(if is_baseline {
                        btn("run-unpin", "Unpin baseline", Kind::Normal, p)
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_baseline(cx)))
                    } else {
                        btn("run-pin", "Pin as baseline", Kind::Normal, p)
                            .when(!has_responses, |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _, _, cx| this.pin_baseline(cx)))
                    })
                    .child(
                        btn("run-report", "Open HTML report", Kind::Normal, p)
                            .on_click(cx.listener(|this, _, _, cx| this.open_report(cx))),
                    )
                    .child(
                        btn("run-cli", "Copy CLI command", Kind::Normal, p)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_cli(cx))),
                    ),
            );
        let export_bar = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(14.))
            .py(s(6.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(label("Export", p))
            .child(
                chip("exp-junit", "JUnit", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.export("junit.xml", cx))),
            )
            .child(
                chip("exp-json", "JSON", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.export("summary.json", cx))),
            )
            .child(
                chip("exp-html", "HTML", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.export("report.html", cx))),
            )
            .child(div().flex_1())
            .children(self.note.clone().map(|(kind, n)| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(note_color(kind, p)))
                    .truncate()
                    .child(n)
            }))
            .child(
                btn("run-del", "Delete record", Kind::Danger, p)
                    .on_click(cx.listener(|this, _, _, cx| this.delete_run(cx))),
            );
        let cards = div()
            .flex()
            .flex_wrap()
            .gap(s(8.))
            .px(s(14.))
            .py(s(10.))
            .child(stat_card("Requests", m.requests.to_string(), p.text, p))
            .child(stat_card(
                "Assertions passed",
                m.tests_passed.to_string(),
                p.ok,
                p,
            ))
            .child(stat_card(
                "Assertions failed",
                m.tests_failed.to_string(),
                if m.tests_failed > 0 { p.err } else { p.muted },
                p,
            ))
            .child(stat_card(
                "Failed requests",
                m.requests_failed.to_string(),
                if m.requests_failed > 0 {
                    p.err
                } else {
                    p.muted
                },
                p,
            ))
            .child(stat_card(
                "Flaky",
                m.flaky.to_string(),
                if m.flaky > 0 { p.warn } else { p.muted },
                p,
            ))
            .child(stat_card(
                "Duration",
                model::fmt_duration(m.duration_ms),
                p.text,
                p,
            ))
            .children(
                slowest.map(|r| stat_card("Slowest", format!("{} ms", r.time_ms), p.text, p)),
            );
        let baseline_line = if is_baseline {
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(14.))
                    .pb(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(dot(p.c(p.info)))
                    .child("This run is the baseline: later runs of this configuration are compared with it."),
            )
        } else {
            check.map(|c| {
                let color = if c.differing == 0 { p.ok } else { p.warn };
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(14.))
                    .pb(s(8.))
                    .text_size(s(font::S))
                    .child(dot(p.c(color)))
                    .child(model::baseline_note(c.differing))
                    .when(c.differing > 0, |d| {
                        d.child(
                            btn("run-show-baseline", "Show differences", Kind::Normal, p).on_click(
                                cx.listener(|this, _, _, cx| this.compare_with_baseline(cx)),
                            ),
                        )
                    })
            })
        };
        let tabs = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(14.))
            .pb(s(6.))
            .child(
                chip("tab-results", "Results", tab == DetailTab::Results, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.detail_tab = DetailTab::Results;
                        cx.notify();
                    },
                )),
            )
            .child(
                chip("tab-timeline", "Timeline", tab == DetailTab::Timeline, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.detail_tab = DetailTab::Timeline;
                        cx.notify();
                    }),
                ),
            )
            .child(
                chip(
                    "tab-snapshot",
                    "Config and environment",
                    tab == DetailTab::Snapshot,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.detail_tab = DetailTab::Snapshot;
                    cx.notify();
                })),
            )
            .child(
                chip("tab-trends", "Trends", tab == DetailTab::Trends, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.detail_tab = DetailTab::Trends;
                        if this.trends.is_none() {
                            this.load_trends(cx);
                        }
                        cx.notify();
                    },
                )),
            )
            .child(div().flex_1())
            .children((tab == DetailTab::Results).then(|| {
                chip("only-failed", "Failures only", self.only_failed, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.only_failed = !this.only_failed;
                        this.rebuild_rows();
                        cx.notify();
                    },
                ))
            }));
        let content: AnyElement = match tab {
            DetailTab::Results => self.results_tab(p, window, cx),
            DetailTab::Timeline => self.timeline_tab(p, cx),
            DetailTab::Snapshot => self.snapshot_tab(p, window, cx),
            DetailTab::Trends => self.trends_tab(p, window, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(export_bar)
            .child(cards)
            .children(baseline_line)
            .child(tabs)
            .child(content)
            .into_any_element()
    }

    fn results_tab(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.rows.is_empty() {
            return empty_state(
                if self.only_failed {
                    "No failures"
                } else {
                    "No results"
                },
                if self.only_failed {
                    "Every request in this run passed."
                } else {
                    "This run recorded no requests."
                },
                p,
            )
            .into_any_element();
        }
        let list = uniform_list(
            "runs-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .filter_map(|ix| {
                        let row = this.rows.get(ix)?.clone();
                        Some(this.result_row(row, ix, p, cx))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll_rows.clone())
        .flex_1();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(list)
            .child(self.inspector(p, window, cx))
            .into_any_element()
    }

    fn result_row(&self, row: Row, ix: usize, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let base = crate::qa::idiv(("runs-row", ix))
            .flex()
            .items_center()
            .gap(s(8.))
            .h(s(27.))
            .px(s(14.))
            .text_size(s(font::S));
        let Some(d) = &self.detail else { return base };
        match row {
            Row::Iteration {
                n,
                requests,
                failed,
            } => base
                .bg(p.c(p.panel))
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Iteration {}", n + 1))
                .child(
                    div()
                        .text_color(p.c(p.muted))
                        .font_weight(FontWeight::NORMAL)
                        .child(format!("{requests} requests")),
                )
                .children((failed > 0).then(|| {
                    div()
                        .text_color(p.c(p.err))
                        .font_weight(FontWeight::NORMAL)
                        .child(format!("{failed} failing"))
                })),
            Row::Request { index, open } => {
                let Some(r) = d.summary.results.get(index) else {
                    return base;
                };
                let selected = d.selected == Some(index);
                let failed = r.failed();
                let passed = r
                    .tests
                    .iter()
                    .filter(|t| t.status == TestStatus::Passed)
                    .count();
                let mut crumbs = r.folders.join(" / ");
                if !crumbs.is_empty() {
                    crumbs.push_str(" / ");
                }
                base.cursor_pointer()
                    .bg(p.c(if selected { p.raised } else { p.bg }))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.toggled.insert(model::row_key(index)) {
                            this.toggled.remove(&model::row_key(index));
                        }
                        if let Some(d) = this.detail.as_mut() {
                            d.selected = Some(index);
                        }
                        this.rebuild_rows();
                        cx.notify();
                    }))
                    .child(div().w(s(10.)).text_color(p.c(p.faint)).child(if open {
                        "v"
                    } else {
                        ">"
                    }))
                    .child(dot(p.c(if r.skipped {
                        p.faint
                    } else if failed {
                        p.err
                    } else {
                        p.ok
                    })))
                    .child(
                        div()
                            .w(s(52.))
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.method(&r.method)))
                            .child(r.method.clone()),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "{crumbs}{}{}{}",
                        r.name,
                        if r.iteration > 0 {
                            format!("  #{}", r.iteration + 1)
                        } else {
                            String::new()
                        },
                        if r.flaky { "  (flaky)" } else { "" }
                    )))
                    .child(
                        div()
                            .w(s(44.))
                            .flex_none()
                            .text_color(p.c(r.status.map(|c| p.status(c)).unwrap_or(p.faint)))
                            .child(
                                r.status
                                    .map(|c| c.to_string())
                                    .unwrap_or_else(|| "-".into()),
                            ),
                    )
                    .child(
                        div()
                            .w(s(64.))
                            .flex_none()
                            .text_color(p.c(p.muted))
                            .child(model::fmt_duration(r.time_ms)),
                    )
                    .child(
                        div()
                            .w(s(44.))
                            .flex_none()
                            .text_color(p.c(p.muted))
                            .child(format!("{passed}/{}", r.tests.len())),
                    )
            }
            Row::Test { index, test } => {
                let Some(t) = d.summary.results.get(index).and_then(|r| r.tests.get(test)) else {
                    return base;
                };
                let (color, word) = match t.status {
                    TestStatus::Passed => (p.ok, "PASS"),
                    TestStatus::Failed => (p.err, "FAIL"),
                    TestStatus::Skipped => (p.faint, "SKIP"),
                };
                base.pl(s(56.))
                    .child(
                        div()
                            .w(s(34.))
                            .flex_none()
                            .text_size(s(font::XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(color))
                            .child(word),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(relative(0.5))
                            .truncate()
                            .child(t.name.clone()),
                    )
                    .children(t.error.clone().map(|e| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(p.c(p.err))
                            .child(e)
                    }))
            }
        }
    }

    fn inspect_chips(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let t = self.inspect_tab;
        let mut row = div().flex().items_center().gap(s(6.));
        for (id, text, which) in [
            ("insp-details", "Assertions", InspectTab::Details),
            ("insp-body", "Response body", InspectTab::Body),
            ("insp-headers", "Response headers", InspectTab::Headers),
        ] {
            row = row.child(
                chip(id, text, t == which, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_inspect_tab(which, cx))),
            );
        }
        row
    }

    /// The stored response of the inspected request (body or headers).
    fn stored_response_view(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewer = if self.inspect_tab == InspectTab::Body {
            self.body_viewer(cx)
        } else {
            None
        };
        let chips = self.inspect_chips(p, cx);
        let headers_tab = self.inspect_tab == InspectTab::Headers;
        let Some(d) = &self.detail else {
            return div().into_any_element();
        };
        let faint = |t: &str| {
            div()
                .px(s(14.))
                .py(s(10.))
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(t.to_owned())
        };
        let content: AnyElement = if !d.has_responses {
            faint("This run kept no responses (responses were off, or it was recorded before they were kept).")
                .into_any_element()
        } else if d.responses.is_none() {
            faint("Loading the stored response...").into_any_element()
        } else {
            match d.selected.and_then(|ix| d.stored_response(ix)) {
                None => faint("No stored response for this request.").into_any_element(),
                Some(r) if !r.stored => {
                    faint("This run keeps responses of failing requests only; this one passed.")
                        .into_any_element()
                }
                Some(r) => {
                    let mut flags = Vec::new();
                    if r.truncated {
                        flags.push("cut at the 1 MiB cap".to_owned());
                    }
                    if r.omitted {
                        flags.push("not kept: run size cap reached".to_owned());
                    }
                    if r.binary {
                        flags.push("binary".to_owned());
                    }
                    let status = format!(
                        "{}  ·  {}  ·  {} bytes{}",
                        r.status
                            .map(|c| format!("{c} {}", r.status_text))
                            .unwrap_or_else(|| "no response".into()),
                        model::fmt_duration(r.time_ms),
                        r.size,
                        if flags.is_empty() {
                            String::new()
                        } else {
                            format!("  ·  {}", flags.join(", "))
                        }
                    );
                    let top = div()
                        .px(s(14.))
                        .pb(s(4.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(status);
                    let inner: AnyElement = if headers_tab {
                        let mut list = div().flex().flex_col().gap(s(2.)).px(s(14.)).pb(s(10.));
                        for (k, v) in &r.headers {
                            list = list.child(
                                div()
                                    .flex()
                                    .gap(s(10.))
                                    .font_family(font::MONO)
                                    .text_size(s(font::S))
                                    .child(
                                        div()
                                            .w(s(200.))
                                            .flex_none()
                                            .truncate()
                                            .text_color(p.c(p.muted))
                                            .child(k.clone()),
                                    )
                                    .child(div().flex_1().min_w_0().child(v.clone())),
                            );
                        }
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(vscroll("runs-resp-headers", window, cx, list))
                            .into_any_element()
                    } else {
                        match viewer {
                            Some(v) => div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .child(v)
                                .into_any_element(),
                            None => faint(if r.body.as_deref() == Some("") {
                                "Empty body."
                            } else {
                                "No body text kept (binary, or over the run size cap)."
                            })
                            .into_any_element(),
                        }
                    };
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(top)
                        .child(inner)
                        .into_any_element()
                }
            }
        };
        div()
            .h(s(320.))
            .flex_none()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(div().px(s(14.)).py(s(8.)).child(chips))
            .child(content)
            .into_any_element()
    }

    fn inspector(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.detail.as_ref().and_then(|d| d.selected).is_none() {
            return div().into_any_element();
        }
        if self.inspect_tab != InspectTab::Details {
            return self.stored_response_view(p, window, cx);
        }
        let chips = self.inspect_chips(p, cx);
        let Some(d) = &self.detail else {
            return div().into_any_element();
        };
        let Some(r) = d.selected.and_then(|i| d.summary.results.get(i)) else {
            return div().into_any_element();
        };
        let mut body = div().flex().flex_col().gap(s(6.)).px(s(14.)).py(s(10.));
        body = body.child(chips);
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.method(&r.method)))
                        .child(r.method.clone()),
                )
                .child(div().flex_1().min_w_0().truncate().child(r.url.clone())),
        );
        body = body.child(
            div()
                .flex()
                .gap(s(14.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(
                    r.status
                        .map(|c| format!("{c} {}", r.status_text))
                        .unwrap_or_else(|| "no response".into()),
                )
                .child(model::fmt_duration(r.time_ms))
                .child(format!("{} bytes", r.size))
                .children((r.attempts > 1).then(|| format!("{} attempts", r.attempts))),
        );
        if let Some(e) = &r.error {
            body = body.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        if !r.tests.is_empty() {
            let passed = r
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Passed)
                .count();
            body = body.child(label(
                &format!("Assertions  {passed}/{} passed", r.tests.len()),
                p,
            ));
        }
        for t in r.tests.iter().filter(|t| t.status != TestStatus::Failed) {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(dot(p.c(if t.status == TestStatus::Passed {
                        p.ok
                    } else {
                        p.faint
                    })))
                    .child(div().text_color(p.c(p.muted)).child(t.name.clone()))
                    .children(
                        (t.status == TestStatus::Skipped)
                            .then(|| div().text_color(p.c(p.faint)).child("skipped")),
                    ),
            );
        }
        for t in r.tests.iter().filter(|t| t.status == TestStatus::Failed) {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(1.))
                    .px(s(8.))
                    .py(s(5.))
                    .rounded(s(radius::S))
                    .bg(p.c(p.err).opacity(0.1))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.err))
                            .child(t.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(font::MONO)
                            .text_color(p.c(p.text))
                            .child(t.error.clone().unwrap_or_default()),
                    ),
            );
        }
        if !r.console.is_empty() {
            body = body.child(label("Console", p));
            for c in r.console.iter().take(40) {
                body = body.child(
                    div()
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!("{}  {}", c.level, c.message)),
                );
            }
        }
        if !r.steps.is_empty() {
            body = body.child(label("Steps", p));
            for st in &r.steps {
                body = body.child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .text_size(s(font::S))
                        .child(dot(p.c(if st.ok { p.ok } else { p.err })))
                        .child(
                            div()
                                .w(s(104.))
                                .flex_none()
                                .text_color(p.c(p.muted))
                                .child(format!("{} {}", st.kind, st.name)),
                        )
                        .child(div().flex_1().min_w_0().child(st.target.clone()))
                        .child(
                            div()
                                .flex_none()
                                .text_color(p.c(p.faint))
                                .child(format!("+{} ms  {} ms", st.at_ms, st.duration_ms)),
                        )
                        .child(
                            div()
                                .max_w(s(260.))
                                .text_color(p.c(if st.ok { p.muted } else { p.err }))
                                .child(st.outcome.clone()),
                        ),
                );
                // A browser screenshot is a file next to the run; show it under its step.
                if let Some(path) = st.artifact.as_ref().filter(|a| a.ends_with(".png")) {
                    body = body.child(
                        div()
                            .pl(s(16.))
                            .pb(s(6.))
                            .child(
                                gpui::img(std::path::PathBuf::from(path))
                                    .max_h(s(180.))
                                    .object_fit(gpui::ObjectFit::Contain),
                            )
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(path.clone()),
                            ),
                    );
                }
            }
        }
        div()
            .h(s(210.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(vscroll("runs-inspector", window, cx, body))
            .into_any_element()
    }

    fn trends_tab(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(list) = &self.trends else {
            return empty_state("Loading trends...", "Reading the saved runs.", p)
                .into_any_element();
        };
        if list.is_empty() {
            return empty_state(
                "No history yet",
                "Trends appear after a few saved runs of this configuration.",
                p,
            )
            .into_any_element();
        }
        let runs = list.iter().map(|t| t.runs).max().unwrap_or(0);
        let col = |w: f32, t: String, c: Hsla| {
            div()
                .w(s(w))
                .flex_none()
                .text_size(s(font::S))
                .text_color(c)
                .child(t)
        };
        let head = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .h(s(24.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(col(60., "Status".into(), p.c(p.faint)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!("Request  (last {runs} runs)")),
            )
            .child(col(110., "Pass rate".into(), p.c(p.faint)))
            .child(col(64., "p50".into(), p.c(p.faint)))
            .child(col(64., "p95".into(), p.c(p.faint)))
            .child(col(170., "Recent runs".into(), p.c(p.faint)));
        let rows = list.iter().take(300).enumerate().map(|(i, t)| {
            let (word, color) = if t.flaky {
                ("flaky", p.warn)
            } else if t.passed == 0 {
                ("failing", p.err)
            } else if t.passed < t.runs {
                ("failed", p.err)
            } else {
                ("stable", p.ok)
            };
            crate::qa::idiv(("trend-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(s(10.))
                .h(s(30.))
                .px(s(14.))
                .hover(move |h| h.bg(p.c(p.raised)))
                .child(div().w(s(60.)).flex_none().child(pill(word, p.c(color))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(s(font::S + 0.5))
                        .text_color(p.c(p.text))
                        .child(t.name.clone()),
                )
                .child(col(
                    110.,
                    format!("{}/{}  {:.0}%", t.passed, t.runs, t.pass_rate() * 100.0),
                    p.c(p.muted),
                ))
                .child(col(64., model::fmt_duration(t.p50_ms), p.c(p.muted)))
                .child(col(64., model::fmt_duration(t.p95_ms), p.c(p.muted)))
                .child(div().w(s(170.)).flex_none().flex().gap(s(2.)).children(
                    t.outcomes.iter().rev().take(20).rev().map(|ok| {
                        div().w(s(6.)).h(s(14.)).rounded(s(2.)).bg(p.c(if *ok {
                            p.ok
                        } else {
                            p.err
                        }))
                    }),
                ))
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(head)
            .child(vscroll(
                "runs-trends",
                window,
                cx,
                div().flex().flex_col().children(rows),
            ))
            .into_any_element()
    }

    fn timeline_tab(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = &self.detail else {
            return div().into_any_element();
        };
        if d.timeline.is_empty() {
            return empty_state("No timings", "This run recorded no requests.", p)
                .into_any_element();
        }
        uniform_list(
            "runs-timeline",
            d.timeline.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _w, _cx| {
                let Some(d) = &this.detail else { return vec![] };
                range
                    .filter_map(|ix| {
                        let &(ri, si) = d.timeline.get(ix)?;
                        let r = d.summary.results.get(ri)?;
                        let max = d.max_ms as f32;
                        let (name, off, w, color, indent) = match si {
                            None => (
                                format!("{} {}", r.method, r.name),
                                0.0,
                                r.time_ms as f32 / max,
                                if r.failed() { p.err } else { p.info },
                                0.0,
                            ),
                            Some(si) => {
                                let st = r.steps.get(si)?;
                                (
                                    format!(
                                        "{}  {} {}",
                                        crate::panels::response::happened::kind_of_step(st).label(),
                                        st.name,
                                        st.target
                                    ),
                                    st.at_ms as f32 / max,
                                    st.duration_ms as f32 / max,
                                    if st.ok { p.violet } else { p.err },
                                    18.0,
                                )
                            }
                        };
                        let ms = si
                            .and_then(|i| r.steps.get(i).map(|s| s.duration_ms))
                            .unwrap_or(r.time_ms);
                        let at = si
                            .and_then(|i| r.steps.get(i).map(|s| s.at_ms))
                            .unwrap_or(0);
                        Some(
                            crate::qa::idiv(("tl", ix))
                                .flex()
                                .items_center()
                                .gap(s(10.))
                                .h(s(24.))
                                .px(s(14.))
                                .text_size(s(font::S))
                                .child(
                                    div()
                                        .w(s(300.))
                                        .flex_none()
                                        .pl(s(indent))
                                        .truncate()
                                        .text_color(p.c(if si.is_some() {
                                            p.muted
                                        } else {
                                            p.text
                                        }))
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .w(s(72.))
                                        .flex_none()
                                        .text_color(p.c(p.faint))
                                        .child(crate::panels::response::happened::offset(at)),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .h(s(8.))
                                        .rounded(s(3.))
                                        .bg(p.c(p.raised))
                                        .child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .h_full()
                                                .rounded(s(3.))
                                                .left(relative(off.min(0.98)))
                                                .w(relative(w.clamp(0.01, 1.0 - off.min(0.98))))
                                                .bg(p.c(color)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(s(64.))
                                        .flex_none()
                                        .text_color(p.c(p.muted))
                                        .child(model::fmt_duration(ms)),
                                ),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll_timeline.clone())
        .flex_1()
        .border_t_1()
        .border_color(p.c(p.border))
        .into_any_element()
    }

    fn snapshot_tab(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(d) = &self.detail else {
            return div().into_any_element();
        };
        let mono = |t: String| {
            div()
                .font_family(font::MONO)
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(t)
        };
        let mut body = div().flex().flex_col().gap(s(10.)).p(s(14.));
        body = body.child(label("Run configuration", p));
        body = body.child(match &d.snapshot.config {
            Some(c) => div().flex().flex_col().children(
                toml::to_string_pretty(c)
                    .unwrap_or_default()
                    .lines()
                    .map(|l| mono(l.to_owned()))
                    .collect::<Vec<_>>(),
            ),
            None => div()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child("This run did not come from a saved configuration."),
        });
        body = body.child(label(
            &format!(
                "Environment {}",
                d.snapshot
                    .environment
                    .clone()
                    .unwrap_or_else(|| "(none)".into())
            ),
            p,
        ));
        body = body.child(
            div().flex().flex_col().children(
                d.snapshot
                    .variables
                    .iter()
                    .map(|(k, v)| mono(format!("{k} = {v}")))
                    .collect::<Vec<_>>(),
            ),
        );
        if !d.snapshot.overrides.is_empty() {
            body = body.child(label("Overrides for this run", p));
            body = body.child(
                div().flex().flex_col().children(
                    d.snapshot
                        .overrides
                        .iter()
                        .map(|(k, v)| mono(format!("{k} = {v}")))
                        .collect::<Vec<_>>(),
                ),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(vscroll("runs-snapshot", window, cx, body))
            .into_any_element()
    }

    // ---- compare --------------------------------------------------------------

    fn compare_pane(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(c) = &self.compare else {
            return div().into_any_element();
        };
        let when = |m: &RunMeta| {
            format!(
                "{}  {}",
                m.config.clone().unwrap_or_else(|| "Ad hoc".into()),
                model::fmt_when(m.started_ms, run_store::now_ms(), self.tz_offset_min)
            )
        };
        let (da, db) = (c.cmp.duration_ms.0 as i64, c.cmp.duration_ms.1 as i64);
        let section =
            |title: &str, color: u32, items: &[run_store::TestChange], p: Palette| -> Div {
                let mut d = div().flex().flex_col().gap(s(2.)).px(s(14.)).pb(s(10.));
                d = d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .py(s(6.))
                        .child(dot(p.c(color)))
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{title} ({})", items.len())),
                        ),
                );
                if items.is_empty() {
                    return d.child(
                        div()
                            .pl(s(16.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("None"),
                    );
                }
                for t in items.iter().take(100) {
                    d = d.child(
                        div()
                            .flex()
                            .gap(s(10.))
                            .pl(s(16.))
                            .text_size(s(font::S))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(p.c(p.muted))
                                    .child(t.request.clone()),
                            )
                            .child(div().flex_none().child(t.test.clone()))
                            .children(t.message.clone().map(|m| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(p.c(p.err))
                                    .child(m)
                            })),
                    );
                }
                if items.len() > 100 {
                    d = d.child(
                        div()
                            .pl(s(16.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child(format!("and {} more", items.len() - 100)),
                    );
                }
                d
            };
        let mut body = div().flex().flex_col();
        body = body.child(self.response_changes(p, cx));
        let Some(c) = &self.compare else {
            return div().into_any_element();
        };
        let step_diffs_count = c.cross_service.steps.len();
        let step_regs_count = c.cross_service.step_regressions().count();
        let latency_regs_count = c.cross_service.latency_regressions().count();
        let has_regressions = model::has_compare_regressions(&c.cmp, &c.cross_service, &c.b);
        let packet_copied = self.packet_copied.is_some();
        body = body
            .child(div().px(s(14.)).pt(s(6.)).child(label("Assertions", p)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(s(8.))
                    .p(s(14.))
                    .child(stat_card(
                        "Newly failing",
                        c.cmp.newly_failing.len().to_string(),
                        if c.cmp.newly_failing.is_empty() {
                            p.muted
                        } else {
                            p.err
                        },
                        p,
                    ))
                    .child(stat_card(
                        "Fixed",
                        c.cmp.fixed.len().to_string(),
                        if c.cmp.fixed.is_empty() {
                            p.muted
                        } else {
                            p.ok
                        },
                        p,
                    ))
                    .child(stat_card(
                        "Still failing",
                        c.cmp.still_failing.len().to_string(),
                        p.warn,
                        p,
                    ))
                    .child(stat_card("Added", c.cmp.added.len().to_string(), p.info, p))
                    .child(stat_card(
                        "Removed",
                        c.cmp.removed.len().to_string(),
                        p.muted,
                        p,
                    ))
                    .child(stat_card(
                        "Step diffs",
                        step_diffs_count.to_string(),
                        if step_regs_count > 0 {
                            p.err
                        } else if step_diffs_count > 0 {
                            p.warn
                        } else {
                            p.muted
                        },
                        p,
                    ))
                    .child(stat_card(
                        "Latency regressions",
                        latency_regs_count.to_string(),
                        if latency_regs_count > 0 {
                            p.warn
                        } else {
                            p.muted
                        },
                        p,
                    ))
                    .child(stat_card(
                        "Duration",
                        model::fmt_delta(db - da),
                        if db > da { p.warn } else { p.ok },
                        p,
                    )),
            )
            .child(section("Newly failing", p.err, &c.cmp.newly_failing, p))
            .child(section("Fixed", p.ok, &c.cmp.fixed, p))
            .child(section("Still failing", p.warn, &c.cmp.still_failing, p))
            .child(section("Added", p.info, &c.cmp.added, p))
            .child(section("Removed", p.muted, &c.cmp.removed, p));

        // Cross-service step diffs & published evidence diffs.
        if !c.cross_service.steps.is_empty() || !c.cross_service.published.is_empty() {
            body = body.child(
                div()
                    .px(s(14.))
                    .pt(s(8.))
                    .pb(s(4.))
                    .child(label("Cross-service steps & evidence", p)),
            );
            for st in c.cross_service.steps.iter().take(60) {
                let change_color = match st.change {
                    StepChangeKind::NewlyFailing => p.err,
                    StepChangeKind::NewlyPassing => p.ok,
                    StepChangeKind::Added if st.ok.1 == Some(false) => p.err,
                    StepChangeKind::Added => p.info,
                    StepChangeKind::Removed => p.muted,
                    StepChangeKind::OutcomeChanged | StepChangeKind::TargetChanged => p.warn,
                };
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .px(s(22.))
                        .py(s(3.))
                        .text_size(s(font::S))
                        .child(dot(p.c(change_color)))
                        .child(pill(st.service.clone(), p.c(p.violet)))
                        .child(pill(model::step_change_label(st.change), p.c(change_color)))
                        .child(
                            div()
                                .flex_none()
                                .text_color(p.c(p.muted))
                                .child(st.key.label()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .child(st.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(font::MONO)
                                .text_color(p.c(if st.is_regression() { p.err } else { p.muted }))
                                .child(model::step_diff_detail(st)),
                        ),
                );
            }
            if c.cross_service.steps.len() > 60 {
                body = body.child(
                    div()
                        .px(s(30.))
                        .py(s(2.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(format!(
                            "and {} more step diffs",
                            c.cross_service.steps.len() - 60
                        )),
                );
            }
            for pd in c.cross_service.published.iter().take(40) {
                let color = match pd.kind {
                    ChangeKind::Added => p.ok,
                    ChangeKind::Removed => p.err,
                    ChangeKind::Changed => p.warn,
                };
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .px(s(22.))
                        .py(s(3.))
                        .text_size(s(font::S))
                        .child(dot(p.c(color)))
                        .child(pill("evidence", p.c(p.info)))
                        .child(
                            div()
                                .flex_none()
                                .text_color(p.c(p.muted))
                                .child(pd.key.label()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .child(pd.evidence_key.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(font::MONO)
                                .text_color(p.c(p.muted))
                                .child(model::published_diff_detail(pd)),
                        ),
                );
            }
        }

        // Timing & latency regression section (mean per request from `cmp.timings`).
        let mean_regs_count = c.cmp.timings.iter().filter(|t| t.is_regression()).count();
        let display_regs_count = mean_regs_count.max(latency_regs_count);
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .px(s(14.))
                .pt(s(10.))
                .pb(s(6.))
                .child(label("Latency & timing changes (mean per request)", p))
                .children((display_regs_count > 0).then(|| {
                    pill(
                        if display_regs_count == 1 {
                            "1 regression (>= +50% & +50 ms)".to_owned()
                        } else {
                            format!("{display_regs_count} regressions (>= +50% & +50 ms)")
                        },
                        p.c(p.warn),
                    )
                })),
        );
        let mut timing_rows: Vec<&run_store::TimingDelta> = c
            .cmp
            .timings
            .iter()
            .filter(|t| t.delta() != 0 || t.is_regression())
            .collect();
        timing_rows.sort_by(|x, y| {
            y.is_regression()
                .cmp(&x.is_regression())
                .then_with(|| y.delta().cmp(&x.delta()))
                .then_with(|| x.request.cmp(&y.request))
        });
        timing_rows.truncate(15);
        if timing_rows.is_empty() {
            body = body.child(
                div()
                    .px(s(30.))
                    .pb(s(10.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("No request timing changes."),
            );
        } else {
            for t in timing_rows {
                let d = t.delta();
                let reg = t.is_regression();
                let color = if reg {
                    p.err
                } else if d > 0 {
                    p.warn
                } else {
                    p.ok
                };
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .px(s(30.))
                        .py(s(2.))
                        .text_size(s(font::S))
                        .child(
                            div()
                                .w(s(76.))
                                .flex_none()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(color))
                                .child(model::fmt_delta(d)),
                        )
                        .child(
                            div()
                                .w(s(64.))
                                .flex_none()
                                .text_color(p.c(if reg { p.err } else { p.muted }))
                                .child(model::fmt_pct(t.percent_change())),
                        )
                        .children(reg.then(|| pill("regression", p.c(p.err))))
                        .child(div().flex_1().min_w_0().truncate().child(t.request.clone()))
                        .child(div().text_color(p.c(p.muted)).child(format!(
                            "{} -> {}",
                            model::fmt_duration(t.a_ms),
                            model::fmt_duration(t.b_ms)
                        ))),
                );
            }
        }
        let (a_id, b_id) = (c.a.id.clone(), c.b.id.clone());
        let title = if c.against_baseline {
            "Compare with baseline"
        } else {
            "Compare runs"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                header_bar(p)
                    .flex_wrap()
                    .py(s(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(s(200.))
                            .child(
                                div()
                                    .text_size(s(font::L))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .truncate()
                                    .child(format!("{}  ->  {}", when(&c.a), when(&c.b))),
                            ),
                    )
                    .children(has_regressions.then(|| {
                        btn(
                            "cmp-copy-packet",
                            if packet_copied {
                                "Copied failure packet"
                            } else {
                                "Copy Failure Packet for Agent"
                            },
                            Kind::Normal,
                            p,
                        )
                        .when(packet_copied, |d| {
                            d.border_color(p.c(p.ok)).text_color(p.c(p.ok))
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_failure_packet(cx);
                        }))
                    }))
                    .child(
                        btn("cmp-open-b", "Open newer run", Kind::Normal, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.open_run(&b_id, cx))),
                    )
                    .child(
                        btn("cmp-open-a", "Open older run", Kind::Normal, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.open_run(&a_id, cx))),
                    ),
            )
            .children(self.note.clone().map(|(kind, n)| {
                let col = note_color(kind, p);
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(14.))
                    .py(s(6.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .text_size(s(font::S))
                    .text_color(p.c(col))
                    .child(dot(p.c(col)))
                    .child(n)
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("runs-compare", window, cx, body)),
            )
            .into_any_element()
    }

    /// What each request returned differently: a list with change counts; the
    /// open request shows its changed fields before and after.
    fn response_changes(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().px(s(14.)).pt(s(12.)).pb(s(6.));
        let Some(c) = &self.compare else {
            return col;
        };
        col = col.child(label("Responses", p));
        let d = match &c.responses {
            Ok(d) => d,
            Err(e) => {
                return col.child(
                    div()
                        .py(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(format!("No response diff: {e}")),
                );
            }
        };
        let differing = d.differing();
        col = col.child(
            div()
                .py(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(if differing == 0 { p.ok } else { p.text }))
                .child(if differing == 0 {
                    format!("All {} responses match.", d.requests.len())
                } else {
                    format!(
                        "{differing} of {} requests differ{}. Ignore fields in runs/diff.toml.",
                        d.requests.len(),
                        if c.against_baseline {
                            " from the baseline"
                        } else {
                            ""
                        }
                    )
                }),
        );
        for (i, r) in d.requests.iter().enumerate().filter(|(_, r)| r.differs()) {
            let open = c.open_req == Some(i);
            col = col.child(
                crate::qa::idiv(ElementId::Name(format!("resp-diff-{i}").into()))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .py(s(5.))
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_compare_req(i, cx)))
                    .child(div().w(s(12.)).text_color(p.c(p.faint)).child(if open {
                        "▾"
                    } else {
                        "▸"
                    }))
                    .child(crate::panels::vcs::diff::item_badge(&r.method, p, 44.))
                    .child(div().flex_1().min_w_0().truncate().child(r.label.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(s(font::S))
                            .text_color(p.c(p.warn))
                            .child(if r.change_count() == 1 {
                                "1 change".to_owned()
                            } else {
                                format!("{} changes", r.change_count())
                            }),
                    ),
            );
            if open {
                let mut fields = div().flex().flex_col().pl(s(20.)).pb(s(8.));
                for f in model::field_changes(r) {
                    fields = fields.child(crate::panels::vcs::diff::field_row(&f, p));
                }
                if r.more {
                    fields = fields.child(
                        div()
                            .py(s(4.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("More body changes not listed."),
                    );
                }
                for n in &r.notes {
                    fields = fields.child(
                        div()
                            .py(s(4.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child(n.clone()),
                    );
                }
                col = col.child(fields);
            }
        }
        col
    }

    // ---- editor ---------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn stepper(
        &self,
        id: &'static str,
        title: &str,
        value: String,
        hint: &str,
        f: impl Fn(&mut super::Editor, i64) + Clone + 'static,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (f1, f2) = (f.clone(), f);
        div()
            .flex()
            .items_center()
            .gap(s(8.))
            .child(field_label(title, p))
            .child(
                icon_btn((id, 0usize), "-", "Decrease", p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(e) = this.editor.as_mut() {
                            f1(e, -1);
                        }
                        cx.notify();
                    },
                )),
            )
            .child(div().min_w(s(64.)).text_size(s(font::M)).child(value))
            .child(
                icon_btn((id, 1usize), "+", "Increase", p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(e) = this.editor.as_mut() {
                            f2(e, 1);
                        }
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(hint.to_owned()),
            )
    }

    fn editor_pane(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(ed) = &self.editor else {
            return div().into_any_element();
        };
        let cfg = &ed.cfg;
        let envs = self.env_names.clone();
        let mut form = div().flex().flex_col().gap(s(12.)).p(s(16.));
        form = form
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_label("Name", p))
                    .child(input_box(p, &ed.name, None)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_label("Description", p))
                    .child(input_box(p, &ed.desc, None)),
            );
        // Selection (ordered).
        let mut sel = div().flex().flex_col().gap(s(4.)).flex_1().min_w_0();
        if cfg.selection.is_empty() {
            sel = sel.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Whole folder, in order"),
            );
        }
        let n = cfg.selection.len();
        for (i, path) in cfg.selection.iter().enumerate() {
            sel = sel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .px(s(8.))
                    .h(s(26.))
                    .rounded(s(radius::S))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .w(s(18.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child((i + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::S))
                            .child(path.clone()),
                    )
                    .child(
                        icon_btn(("sel-up", i), "Up", "Move up", p)
                            .when(i == 0, |d| d.opacity(0.3))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(e) = this.editor.as_mut().filter(|_| i > 0) {
                                    e.cfg.selection.swap(i, i - 1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_btn(("sel-dn", i), "Down", "Move down", p)
                            .when(i + 1 == n, |d| d.opacity(0.3))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(e) = this
                                    .editor
                                    .as_mut()
                                    .filter(|e| i + 1 < e.cfg.selection.len())
                                {
                                    e.cfg.selection.swap(i, i + 1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_btn(("sel-rm", i), "x", "Remove", p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(e) =
                                    this.editor.as_mut().filter(|e| i < e.cfg.selection.len())
                                {
                                    e.cfg.selection.remove(i);
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        sel = sel.child(
            div().flex().gap(s(6.)).child(
                chip(
                    "sel-add",
                    if ed.picker {
                        "Close list"
                    } else {
                        "Add folder or request"
                    },
                    ed.picker,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(e) = this.editor.as_mut() {
                        e.picker = !e.picker;
                    }
                    cx.notify();
                })),
            ),
        );
        if ed.picker {
            let items = self.pick_items.clone();
            let chosen: std::collections::HashSet<&String> = cfg.selection.iter().collect();
            let mut list = div().flex().flex_col();
            for (i, it) in items.iter().enumerate() {
                let path = it.path.clone();
                let on = chosen.contains(&it.path);
                list = list.child(
                    crate::qa::idiv(("pick", i))
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .h(s(24.))
                        .px(s(8.))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(if it.folder { p.text } else { p.muted }))
                        .when(it.folder, |d| d.font_weight(FontWeight::MEDIUM))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(e) = this.editor.as_mut() {
                                if let Some(pos) = e.cfg.selection.iter().position(|x| *x == path) {
                                    e.cfg.selection.remove(pos);
                                } else {
                                    e.cfg.selection.push(path.clone());
                                }
                            }
                            cx.notify();
                        }))
                        .child(div().w(s(12.)).text_color(p.c(p.accent)).child(if on {
                            "x"
                        } else {
                            ""
                        }))
                        .child(it.label.clone()),
                );
            }
            sel = sel.child(
                div()
                    .h(s(180.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .child(vscroll("runs-picker", window, cx, list)),
            );
        }
        form = form.child(
            div()
                .flex()
                .items_start()
                .gap(s(8.))
                .child(field_label("Selection", p))
                .child(sel),
        );
        // Environment chips.
        let mut env_row = div().flex().flex_wrap().gap(s(6.)).flex_1();
        env_row = env_row.child(
            chip("env-none", "None", cfg.environment.is_none(), p).on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(e) = this.editor.as_mut() {
                        e.cfg.environment = None;
                    }
                    cx.notify();
                },
            )),
        );
        for (i, name) in envs.iter().enumerate() {
            let n2 = name.clone();
            env_row = env_row.child(
                chip(
                    ("env", i),
                    name.clone(),
                    cfg.environment.as_deref() == Some(name.as_str()),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(e) = this.editor.as_mut() {
                        e.cfg.environment = Some(n2.clone());
                    }
                    cx.notify();
                })),
            );
        }
        form = form.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(field_label("Environment", p))
                .child(env_row),
        );
        form = form
            .child(self.stepper(
                "st-iter",
                "Iterations",
                if cfg.iterations == 0 {
                    "auto".into()
                } else {
                    cfg.iterations.to_string()
                },
                "auto: one per data row",
                |e, d| e.cfg.iterations = (e.cfg.iterations as i64 + d).clamp(0, 10_000) as u32,
                p,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_label("Data file", p))
                    .child(input_box(p, &ed.data, None)),
            )
            .child(self.stepper(
                "st-delay",
                "Delay",
                format!("{} ms", cfg.delay_ms),
                "between requests",
                |e, d| e.cfg.delay_ms = (e.cfg.delay_ms as i64 + d * 100).clamp(0, 60_000) as u64,
                p,
                cx,
            ))
            .child(self.stepper(
                "st-retry",
                "Retries",
                cfg.retries.map_or("default".into(), |r| r.to_string()),
                "for failed requests",
                |e, d| {
                    let v = e.cfg.retries.map_or(-1, i64::from) + d;
                    e.cfg.retries = (v >= 0).then_some(v.min(10) as u32);
                },
                p,
                cx,
            ))
            .child(
                self.stepper(
                    "st-timeout",
                    "Timeout",
                    cfg.timeout_ms
                        .map_or("default".into(), |t| format!("{t} ms")),
                    "per request",
                    |e, d| {
                        let v = e.cfg.timeout_ms.map_or(0, |t| t as i64) + d * 1000;
                        e.cfg.timeout_ms = (v > 0).then_some(v.min(600_000) as u64);
                    },
                    p,
                    cx,
                ),
            )
            .child(self.stepper(
                "st-par",
                "Parallel",
                cfg.parallel.map_or("off".into(), |n| n.to_string()),
                "requests at once in parallel folders",
                |e, d| {
                    let v = e.cfg.parallel.map_or(0, |n| n as i64) + d;
                    e.cfg.parallel = (v > 0).then_some(v.min(64) as usize);
                },
                p,
                cx,
            ));
        let mut rep_row = div().flex().gap(s(6.));
        rep_row = rep_row.child(
            chip("opt-bail", "Stop on first failure", cfg.bail, p).on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(e) = this.editor.as_mut() {
                        e.cfg.bail = !e.cfg.bail;
                    }
                    cx.notify();
                },
            )),
        );
        form = form.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(field_label("Options", p))
                .child(rep_row),
        );
        let mut reps = div().flex().gap(s(6.));
        for (i, r) in ["junit", "html", "json", "markdown"]
            .into_iter()
            .enumerate()
        {
            let on = cfg.reporters.iter().any(|x| x == r);
            reps = reps.child(chip(("rep", i), r, on, p).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(e) = this.editor.as_mut() {
                        if let Some(pos) = e.cfg.reporters.iter().position(|x| x == r) {
                            e.cfg.reporters.remove(pos);
                        } else {
                            e.cfg.reporters.push(r.to_owned());
                        }
                    }
                    cx.notify();
                },
            )));
        }
        form = form
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_label("Reporters", p))
                    .child(reps)
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("extra files for `rigel run --config`; the desktop always stores all of them"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .child(field_label("Variables", p))
                    .child(input_box(p, &ed.vars, Some(76.))),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .child(field_label("Matrix", p))
                    .child(input_box(p, &ed.matrix, Some(62.))),
            );
        let err = ed.error.clone();
        let title = if ed.path.is_some() {
            "Edit run configuration"
        } else {
            "New run configuration"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                header_bar(p)
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(
                        err.map(|e| div().text_size(s(font::S)).text_color(p.c(p.err)).child(e)),
                    )
                    .child(
                        btn("ed-cancel", "Cancel", Kind::Normal, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.editor = None;
                                this.pane = Pane::Empty;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        btn("ed-save", "Save", Kind::Primary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.save_editor(cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("runs-editor", window, cx, form)),
            )
            .into_any_element()
    }

    fn run_with_pane(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(rw) = &self.run_with else {
            return div().into_any_element();
        };
        let name = self
            .configs
            .get(rw.index)
            .map(|(_, c)| c.name.clone())
            .unwrap_or_default();
        let mut envs = div().flex().flex_wrap().gap(s(6.)).flex_1();
        envs = envs.child(
            chip("rw-env-none", "None", rw.env.is_none(), p).on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(r) = this.run_with.as_mut() {
                        r.env = None;
                    }
                    cx.notify();
                },
            )),
        );
        for (i, n) in self.env_names.iter().enumerate() {
            let n2 = n.clone();
            envs = envs.child(
                chip(
                    ("rw-env", i),
                    n.clone(),
                    rw.env.as_deref() == Some(n.as_str()),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(r) = this.run_with.as_mut() {
                        r.env = Some(n2.clone());
                    }
                    cx.notify();
                })),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .child(
                header_bar(p)
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Run {name} with...")),
                    )
                    .child(
                        btn("rw-cancel", "Cancel", Kind::Normal, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.run_with = None;
                                this.pane = Pane::Empty;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        btn("rw-run", "Run", Kind::Primary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.submit_run_with(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(12.))
                    .p(s(16.))
                    .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                        "Changes apply to this run only. The saved configuration is not modified.",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(field_label("Environment", p))
                            .child(envs),
                    )
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(s(8.))
                            .child(field_label("Variables", p))
                            .child(input_box(p, &rw.vars, Some(110.))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for RunsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let left = self.left(p, window, cx);
        let middle = self.middle(p, cx);
        let right = self.right(p, window, cx);
        div()
            .flex()
            .size_full()
            .bg(p.c(p.bg))
            .text_color(p.c(p.text))
            .child(left)
            .child(middle)
            .child(right)
    }
}
