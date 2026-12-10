//! Rendering of the load test window.

use gpui::prelude::*;
use gpui::{AnyElement, Context, Div, Entity, FontWeight, Hsla, Stateful, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_engine::load::LiveStats;
use rigel_engine::load::report::{
    example_detail, example_request, example_response, fmt_ms, human_bytes, thousands,
};
use rigel_model::load::Executor;

use super::chart::{Line, chart};
use super::{LoadView, Picker, Side};
use crate::panels::runs::model::fmt_when;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{
    BtnKind, BtnSize, button, empty_state_i, icon, icon_btn, label, pill, segmented, vscroll,
};

const FIELD_H: f32 = 32.0;
const LABEL_W: f32 = 112.0;

/// A form field with a faint hint on the right (e.g. `0 = auto`).
fn field_hint(input: &Entity<InputState>, hint: &str, p: Palette) -> Div {
    field(input, None, p).child(
        div()
            .flex_none()
            .pl(s(6.))
            .text_size(s(font::XS))
            .text_color(p.c(p.faint))
            .child(hint.to_owned()),
    )
}

/// The form's scroll area: like `ui::vscroll` but the scrollbar always shows,
/// so the fields below the fold are discoverable.
fn form_scroll(
    id: &'static str,
    window: &mut Window,
    cx: &mut gpui::App,
    content: impl IntoElement,
) -> Div {
    use gpui_component::scroll::{Scrollbar, ScrollbarShow};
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
                .child(Scrollbar::vertical(&handle).scrollbar_show(ScrollbarShow::Always)),
        )
}

fn field(input: &Entity<InputState>, w: Option<f32>, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .h(s(FIELD_H))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S + 0.5))
        .map(|d| match w {
            Some(w) => d.w(s(w)),
            None => d.flex_1().min_w_0(),
        })
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

fn row(name: &str, child: impl IntoElement, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .gap(s(8.))
        .min_h(s(FIELD_H))
        .child(
            div()
                .w(s(LABEL_W))
                .flex_none()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(name.to_owned()),
        )
        .child(child)
}

fn select_row(id: &'static str, text: String, open: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .flex_1()
        .min_w_0()
        .h(s(FIELD_H))
        .px(s(8.))
        .gap(s(6.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(if open { p.accent } else { p.border }))
        .cursor_pointer()
        .text_size(s(font::S + 0.5))
        .child(div().flex_1().min_w_0().truncate().child(text))
        .child(icon("chevron-down", 13.0, p.c(p.muted)))
}

fn section(text: &str, p: Palette) -> Div {
    div().flex_none().pt(s(10.)).child(label(text, p))
}

fn tile(name: &str, value: String, color: Hsla, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(s(2.))
        .p(s(10.))
        .rounded(s(radius::L))
        .border_1()
        .border_color(p.c(p.hairline))
        .bg(p.c(p.panel))
        .child(
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(name.to_uppercase()),
        )
        .child(
            div()
                .text_size(s(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(value),
        )
}

fn chip(id: &'static str, text: &str, on: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .px(s(8.))
        .py(s(3.))
        .rounded(s(radius::S))
        .cursor_pointer()
        .text_size(s(font::S))
        .border_1()
        .border_color(p.c(if on { p.accent } else { p.hairline }))
        .bg(p.c(if on { p.raised } else { p.panel }))
        .text_color(p.c(if on { p.text } else { p.muted }))
        .hover(move |st| st.bg(p.c(p.raised)))
        .child(text.to_owned())
}

fn cell(text: String, w: f32, color: Hsla) -> Div {
    div()
        .w(s(w))
        .flex_none()
        .text_right()
        .text_color(color)
        .child(text)
}

impl LoadView {
    // ---- left ------------------------------------------------------------------

    fn left(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let side = self.side;
        let head = div()
            .flex()
            .items_center()
            .flex_none()
            .h(s(44.))
            .px(s(12.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child({
                let this = cx.entity();
                segmented(
                    "load-side",
                    &["Profile", "Past runs"],
                    usize::from(side == Side::Past),
                    p,
                    move |i, _, cx| {
                        this.update(cx, |t, cx| {
                            t.side = if i == 0 { Side::Profile } else { Side::Past };
                            cx.notify();
                        })
                    },
                )
            });
        let body = match side {
            Side::Profile => {
                let form = self.form(p, window, cx);
                form_scroll("load-form", window, cx, form).into_any_element()
            }
            Side::Past => {
                let list = self.past_list(p, cx);
                vscroll("load-past", window, cx, list).into_any_element()
            }
        };
        let running = self.running.is_some();
        let stopping = self.running.as_ref().is_some_and(|r| r.stopping);
        let foot = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(52.))
            .px(s(12.))
            .border_t_1()
            .border_color(p.c(p.hairline))
            .child(if running {
                button(
                    "load-stop",
                    if stopping { "Stopping…" } else { "Stop" },
                    Some("circle-stop"),
                    BtnKind::Danger,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element()
            } else {
                button(
                    "load-start",
                    "Start",
                    Some("play"),
                    BtnKind::Primary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
                .into_any_element()
            })
            .child(
                button(
                    "load-save",
                    "Save profile",
                    Some("file-plus"),
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.save_profile(cx))),
            );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(372.))
            .h_full()
            .bg(p.c(p.chrome))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(head)
            .child(div().flex_1().min_h_0().child(body))
            .children((side == Side::Profile).then_some(foot))
            .into_any_element()
    }

    fn target_label(&self) -> String {
        if self.target.is_empty() {
            return "Whole folder".into();
        }
        self.targets
            .iter()
            .find(|t| t.path == self.target)
            .map(|t| t.label.trim().to_owned())
            .unwrap_or_else(|| self.target.clone())
    }

    fn setup_label(&self) -> String {
        if self.setup.is_empty() {
            return "None".into();
        }
        self.targets
            .iter()
            .find(|t| t.path == self.setup)
            .map(|t| t.label.trim().to_owned())
            .unwrap_or_else(|| self.setup.clone())
    }

    fn pick_setup(&mut self, path: String, cx: &mut Context<Self>) {
        self.setup = path;
        self.picker = None;
        self.missing = None;
        cx.notify();
    }

    /// The setup step row and its list.
    fn setup_rows(&self, mut col: Div, p: Palette, cx: &mut Context<Self>) -> Div {
        let open = self.picker == Some(Picker::Setup);
        col = col.child(row(
            "Setup",
            select_row("load-setup", self.setup_label(), open, p)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Setup, cx))),
            p,
        ));
        if !open {
            return col;
        }
        let item = |id: (&'static str, usize)| {
            crate::qa::idiv(id)
                .flex_none()
                .px(s(8.))
                .h(s(26.))
                .flex()
                .items_center()
                .gap(s(6.))
                .rounded(s(radius::S))
                .cursor_pointer()
                .text_size(s(font::S))
                .hover(move |st| st.bg(p.c(p.raised)))
        };
        let mut items: Vec<AnyElement> = vec![
            item(("load-s-none", 0))
                .on_click(cx.listener(|this, _, _, cx| this.pick_setup(String::new(), cx)))
                .child("None (each journey starts from the environment)")
                .into_any_element(),
        ];
        for (i, t) in self.targets.iter().enumerate() {
            let path = t.path.clone();
            items.push(
                item(("load-s", i))
                    .text_color(p.c(if t.folder { p.text } else { p.muted }))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_setup(path.clone(), cx)))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .child(t.label.replace("    ", "\u{2003}")),
                    )
                    .into_any_element(),
            );
        }
        col.child(self.list_box("load-setup-list", items, p)).child(
            div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                "Runs once per virtual user before its journeys (e.g. a login); \
                     the values it sets stay with that user.",
            ),
        )
    }

    /// Unset variables found before starting, with the way out.
    fn missing_banner(&self, p: Palette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let m = self.missing.as_ref()?;
        let text = super::missing_message(&m.names, !m.profile.setup.is_empty());
        Some(
            crate::qa::idiv("load-missing")
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(8.))
                .m(s(14.))
                .mb(s(0.))
                .p(s(12.))
                .rounded(s(radius::L))
                .border_1()
                .border_color(p.c(p.warn))
                .bg(p.c(p.panel))
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(icon("triangle-alert", 14., p.c(p.warn)))
                        .child(div().flex_1().text_size(s(font::S)).child(text)),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(s(8.))
                        .child(
                            button(
                                "load-missing-anyway",
                                "Start anyway",
                                None,
                                BtnKind::Secondary,
                                BtnSize::Md,
                                false,
                                p,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_anyway(window, cx)),
                            ),
                        )
                        .child(
                            button(
                                "load-missing-setup",
                                "Add a setup step",
                                Some("plus"),
                                BtnKind::Primary,
                                BtnSize::Md,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.side = Side::Profile;
                                this.picker = Some(Picker::Setup);
                                cx.notify();
                            })),
                        ),
                ),
        )
    }

    /// The most frequent errors (`401 Unauthorized × 9,812`); a row opens its first
    /// examples with the response headers, body, error and script output.
    fn top_errors(
        &self,
        st: &LiveStats,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if st.top_errors.is_empty() {
            return None;
        }
        let mut table = crate::qa::idiv("load-top-errors")
            .flex()
            .flex_col()
            .flex_none()
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.hairline))
            .bg(p.c(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(s(26.))
                    .px(s(10.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("TOP ERRORS"),
            );
        for (ix, t) in st.top_errors.iter().enumerate() {
            let open = self.open_error.as_deref() == Some(t.key.as_str());
            let key = t.key.clone();
            let mut row = div()
                .flex()
                .flex_col()
                .gap(s(2.))
                .px(s(10.))
                .py(s(6.))
                .border_t_1()
                .border_color(p.c(p.hairline))
                .child(
                    crate::ui::id_div(("load-err-row", ix))
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .cursor_pointer()
                        .text_size(s(font::S + 0.5))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_error = if this.open_error.as_deref() == Some(&key) {
                                None
                            } else {
                                Some(key.clone())
                            };
                            cx.notify();
                        }))
                        .child(icon(
                            if open {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            13.0,
                            p.c(p.faint),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(p.c(p.err))
                                .child(t.key.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child(format!("{} example(s)", t.examples.len())),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("\u{00d7} {}", thousands(t.count))),
                        ),
                )
                .children(t.example().map(|e| {
                    div()
                        .truncate()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "e.g. {} \u{2192} {}",
                            example_request(e),
                            example_response(e)
                        ))
                }));
            if open {
                for (n, e) in t.examples.iter().enumerate() {
                    let detail = example_detail(e);
                    row = row.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(4.))
                            .mt(s(6.))
                            .p(s(8.))
                            .rounded(s(radius::M))
                            .border_1()
                            .border_color(p.c(p.hairline))
                            .bg(p.c(p.bg))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(s(font::XS))
                                            .text_color(p.c(p.faint))
                                            .child(format!(
                                                "EXAMPLE {}{}",
                                                n + 1,
                                                if e.sample.is_some() {
                                                    ""
                                                } else {
                                                    " (no response kept)"
                                                }
                                            )),
                                    )
                                    .child(crate::widgets::errors::copy_btn(
                                        ("load-err-copy", ix * 100 + n),
                                        detail.clone(),
                                        p,
                                    )),
                            )
                            .child(
                                div()
                                    .font_family(font::MONO)
                                    .text_size(s(font::S))
                                    .whitespace_normal()
                                    .text_color(p.c(p.text))
                                    .child(detail),
                            ),
                    );
                }
            }
            table = table.child(row);
        }
        Some(table)
    }

    fn form(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let _ = window;
        let f = &self.fields;
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(12.))
            .pr(s(16.))
            .pb(s(20.));

        // ---- what to load
        col = col.child(row("Name", field(&f.name, None, p), p));
        for (i, e) in self.broken.iter().enumerate() {
            col = col.child(
                crate::qa::idiv(("load-prof-broken", i))
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(format!("Profile not loaded: {e}")),
            );
        }
        if !self.profiles.is_empty() {
            let open = self.picker == Some(Picker::Profiles);
            col = col.child(row(
                "Saved",
                select_row(
                    "load-profiles",
                    format!("{} saved profile(s)", self.profiles.len()),
                    open,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Profiles, cx))),
                p,
            ));
            if open {
                let items = self.profiles.iter().enumerate().map(|(i, (_, pr))| {
                    crate::qa::idiv(("load-prof", i))
                        .flex_none()
                        .px(s(8.))
                        .h(s(28.))
                        .flex()
                        .items_center()
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some((_, prof)) = this.profiles.get(i).cloned() {
                                this.apply_profile(&prof, window, cx);
                            }
                            this.picker = None;
                        }))
                        .child(pr.name.clone())
                });
                col = col.child(self.list_box("load-prof-list", items, p));
            }
        }
        let open = self.picker == Some(Picker::Target);
        col = col.child(row(
            "Target",
            select_row("load-target", self.target_label(), open, p)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Target, cx))),
            p,
        ));
        if open {
            let mut items: Vec<AnyElement> = vec![
                crate::qa::idiv("load-t-all")
                    .flex_none()
                    .px(s(8.))
                    .h(s(28.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::S))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_target(String::new(), cx)))
                    .child("Whole folder (all requests as one journey)")
                    .into_any_element(),
            ];
            for (i, t) in self.targets.iter().enumerate() {
                let path = t.path.clone();
                items.push(
                    crate::qa::idiv(("load-t", i))
                        .flex_none()
                        .px(s(8.))
                        .h(s(26.))
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(if t.folder { p.text } else { p.muted }))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.pick_target(path.clone(), cx)),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .child(t.label.replace("    ", "\u{2003}")),
                        )
                        .into_any_element(),
                );
            }
            col = col.child(self.list_box("load-target-list", items, p));
        }
        col = self.setup_rows(col, p, cx);
        if !self.env_names.is_empty() {
            let open = self.picker == Some(Picker::Env);
            col = col.child(row(
                "Environment",
                select_row(
                    "load-env",
                    // The project's selected environment; there is no "No environment".
                    self.env.clone().unwrap_or_default(),
                    open,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Env, cx))),
                p,
            ));
            if open {
                let names = self.env_names.clone();
                let items = names.into_iter().enumerate().map(|(i, n)| {
                    let shown = n.clone();
                    crate::qa::idiv(("load-e", i))
                        .flex_none()
                        .px(s(8.))
                        .h(s(28.))
                        .flex()
                        .items_center()
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.env = Some(n.clone());
                            this.picker = None;
                            cx.notify();
                        }))
                        .child(shown)
                });
                col = col.child(self.list_box("load-env-list", items, p));
            }
        }

        // ---- load shape
        col = col.child(section("Load", p));
        let this = cx.entity();
        col = col.child(div().flex_none().child(segmented(
            "load-exec",
            &["Virtual users", "Iterations", "Arrival rate"],
            match self.executor {
                Executor::Vus => 0,
                Executor::Iterations => 1,
                Executor::ArrivalRate => 2,
            },
            p,
            move |i, _, cx| {
                this.update(cx, |t, cx| {
                    t.executor = [Executor::Vus, Executor::Iterations, Executor::ArrivalRate][i];
                    cx.notify();
                })
            },
        )));
        let has_stages = !self.stages.is_empty();
        match self.executor {
            Executor::Vus => {
                col = col.child(row("Virtual users", field(&f.vus, None, p), p));
                if !has_stages {
                    col = col.child(row("Duration", field(&f.duration, None, p), p));
                }
            }
            Executor::Iterations => {
                col = col.child(row("Virtual users", field(&f.vus, None, p), p));
                col = col.child(row("Iterations", field(&f.iterations, None, p), p));
            }
            Executor::ArrivalRate => {
                col = col.child(row("Journeys / s", field(&f.rate, None, p), p));
                col = col.child(row("Max VUs", field(&f.max_vus, None, p), p));
                if !has_stages {
                    col = col.child(row("Duration", field(&f.duration, None, p), p));
                }
            }
        }
        if self.executor != Executor::Iterations {
            col = col.child(section(
                if self.executor == Executor::Vus {
                    "Stages (VUs)"
                } else {
                    "Stages (journeys/s)"
                },
                p,
            ));
            for (i, r) in self.stages.iter().enumerate() {
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap(s(8.))
                        .child(field(&r.dur, None, p))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.faint))
                                .child("to"),
                        )
                        .child(field(&r.target, None, p))
                        .child(
                            icon_btn(("load-stage-x", i), "@x", "Remove stage", p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if i < this.stages.len() {
                                        this.stages.remove(i);
                                    }
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            }
            col = col.child(
                div().flex().flex_none().child(
                    button(
                        "load-add-stage",
                        "Add stage",
                        Some("plus"),
                        BtnKind::Ghost,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.add_stage(window, cx))),
                ),
            );
        }

        // ---- pacing and data
        col = col.child(section("Pacing and data", p));
        col = col.child(row("Think time", field(&f.think, None, p), p));
        col = col.child(row("Data file", field(&f.data, None, p), p));
        col = col.child(row("Seed", field(&f.seed, None, p), p));

        // ---- engine limits
        col = col.child(section("Limits", p));
        col = col.child(row("Workers", field_hint(&f.workers, "0 = auto", p), p));
        col = col.child(row("Max users (cap)", field(&f.cap_vus, None, p), p));
        col = col.child(row("Max rate (cap)", field(&f.cap_rate, None, p), p));

        // ---- thresholds
        col = col.child(section("Thresholds", p));
        for (i, t) in self.thresholds.iter().enumerate() {
            let abort = t.abort;
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(6.))
                    .child(field(&t.expr, None, p))
                    .child(
                        chip(
                            match i {
                                0 => "load-ab-0",
                                1 => "load-ab-1",
                                2 => "load-ab-2",
                                _ => "load-ab-n",
                            },
                            "abort",
                            abort,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(r) = this.thresholds.get_mut(i) {
                                r.abort = !r.abort;
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_btn(("load-thr-x", i), "@x", "Remove threshold", p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if i < this.thresholds.len() {
                                    this.thresholds.remove(i);
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        col =
            col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .gap(s(6.))
                    .child(
                        button(
                            "load-add-thr",
                            "Add threshold",
                            Some("plus"),
                            BtnKind::Ghost,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_threshold("", window, cx)),
                        ),
                    )
                    .children(
                        [
                            ("load-q-p95", "p95<300ms"),
                            ("load-q-err", "error_rate<1%"),
                            ("load-q-rps", "rps>100"),
                        ]
                        .into_iter()
                        .map(|(id, e)| {
                            chip(id, e, false, p).on_click(cx.listener(
                                move |this, _, window, cx| this.add_threshold(e, window, cx),
                            ))
                        }),
                    ),
            );
        col
    }

    fn list_box(
        &self,
        id: &'static str,
        items: impl IntoIterator<Item = impl IntoElement>,
        p: Palette,
    ) -> Stateful<Div> {
        crate::qa::idiv(id)
            .flex()
            .flex_col()
            .flex_none()
            .max_h(s(190.))
            .overflow_y_scroll()
            .p(s(4.))
            .rounded(s(radius::M))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .children(items)
    }

    fn toggle_picker(&mut self, which: Picker, cx: &mut Context<Self>) {
        self.picker = if self.picker == Some(which) {
            None
        } else {
            Some(which)
        };
        cx.notify();
    }

    fn pick_target(&mut self, path: String, cx: &mut Context<Self>) {
        self.target = path;
        self.picker = None;
        cx.notify();
    }

    fn past_list(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap(s(6.)).p(s(12.));
        if self.past.is_empty() {
            return col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("No load runs yet. Finished runs are kept here."),
            );
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let tz = crate::panels::host::tz_offset_min();
        for (i, e) in self.past.iter().enumerate() {
            let path = e.path.clone();
            col = col.child(
                crate::qa::idiv(("load-past-row", i))
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(s(3.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.hairline))
                    .bg(p.c(p.panel))
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.show_past(path.clone(), cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(s(font::M))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(e.name.clone()),
                            )
                            .child(pill(
                                if e.passed { "pass" } else { "fail" },
                                p.c(if e.passed { p.ok } else { p.err }),
                            )),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!(
                                "{} · {:.0} req/s · p95 {} · {:.1}% errors",
                                fmt_when(e.started_at * 1000, now, tz),
                                e.rps,
                                fmt_ms(e.p95_ms),
                                e.error_pct
                            )),
                    ),
            );
        }
        col
    }

    // ---- right -----------------------------------------------------------------

    fn right(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let title = match (&self.report, running, self.viewing_past) {
            (_, true, _) => "Running".to_owned(),
            (Some(r), _, true) => format!("Past run · {}", r.name),
            (Some(_), _, _) => "Finished".to_owned(),
            _ => "Results".to_owned(),
        };
        let verdict = self.report.as_ref().map(|r| r.passed);
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(44.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(self.scope_label().map(|l| {
                crate::qa::idiv("load-scope")
                    .flex_none()
                    .max_w(s(280.))
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(l)
            }))
            .children(self.note.clone().map(|n| {
                div()
                    .max_w(s(360.))
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(p.c(if self.note_err.is_some() {
                        p.err
                    } else {
                        p.muted
                    }))
                    .child(n.clone())
            }))
            .children(self.note_err.and_then(|id| {
                let n = self.note.clone()?;
                Some(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(crate::widgets::errors::copy_btn("load-note-copy", n, p))
                        .child(crate::widgets::errors::details_link(
                            "load-note-details",
                            id,
                            p,
                        )),
                )
            }))
            .children(verdict.map(|ok| {
                pill(
                    if ok { "Passed" } else { "Failed" },
                    p.c(if ok { p.ok } else { p.err }),
                )
            }))
            .children(self.report.as_ref().and_then(|r| {
                r.aborted_by
                    .as_ref()
                    .map(|a| pill(format!("aborted by {a}"), p.c(p.warn)))
            }))
            .children(self.report.is_some().then(|| {
                div()
                    .flex()
                    .gap(s(4.))
                    .child(
                        icon_btn("load-exp-json", "@download JSON", "Export JSON report", p)
                            .on_click(cx.listener(|this, _, _, cx| this.export(false, cx))),
                    )
                    .child(
                        icon_btn("load-exp-html", "@download HTML", "Export HTML report", p)
                            .on_click(cx.listener(|this, _, _, cx| this.export(true, cx))),
                    )
            }));
        let body: AnyElement = match self.live.clone() {
            None => empty_state_i(
                "zap",
                "No load test yet",
                "Pick a target, set the load and press Start. Results stream in here.",
                None,
                p,
            )
            .flex_1()
            .into_any_element(),
            Some(stats) => {
                let content = self.results(&stats, p, cx);
                vscroll("load-results", window, cx, content).into_any_element()
            }
        };
        let banner = self.missing_banner(p, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .children(banner)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn results(&self, st: &LiveStats, p: Palette, cx: &mut Context<Self>) -> Div {
        let secs = self.planned_secs.max(st.series.len()).max(1);
        let rps_now = if self.running.is_some() {
            st.rps_now
        } else {
            st.rps_avg
        };
        let err_c = if st.error_pct > 0.0 {
            p.c(p.err)
        } else {
            p.c(p.text)
        };
        let tiles = div()
            .flex()
            .flex_none()
            .gap(s(8.))
            .child(tile(
                "Requests/s",
                format!("{rps_now:.1}"),
                p.c(p.accent),
                p,
            ))
            .child(tile("p50", fmt_ms(st.latency.p50_ms), p.c(p.text), p))
            .child(tile("p95", fmt_ms(st.latency.p95_ms), p.c(p.text), p))
            .child(tile("p99", fmt_ms(st.latency.p99_ms), p.c(p.text), p))
            .child(tile("Errors", format!("{:.2}%", st.error_pct), err_c, p))
            .child(tile("Users", st.vus.to_string(), p.c(p.text), p));
        let series = &st.series;
        let rps = Line {
            name: "requests/s",
            color: p.c(p.accent),
            values: series.iter().map(|x| x.requests as f64).collect(),
            secondary: false,
        };
        let vus = Line {
            name: "users",
            color: p.c(p.warn),
            values: series.iter().map(|x| f64::from(x.vus)).collect(),
            secondary: true,
        };
        let lat =
            [("p50", p.ok, 0), ("p95", p.warn, 1), ("p99", p.violet, 2)].map(|(name, c, k)| Line {
                name,
                color: p.c(c),
                values: series
                    .iter()
                    .map(|x| [x.p50_ms, x.p95_ms, x.p99_ms][k])
                    .collect(),
                secondary: false,
            });
        let errs = Line {
            name: "errors %",
            color: p.c(p.err),
            values: series.iter().map(|x| x.error_pct).collect(),
            secondary: false,
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .p(s(14.))
            .child(tiles)
            .child(chart("Throughput", "", vec![rps, vus], secs, p))
            .child(chart("Latency", "ms", lat.into(), secs, p))
            .child(chart("Error rate", "%", vec![errs], secs, p));

        if !st.thresholds.is_empty() {
            col = col.child(div().flex().flex_wrap().flex_none().gap(s(6.)).children(
                st.thresholds.iter().map(|t| {
                    pill(
                        format!(
                            "{} {}{}",
                            t.expr,
                            if t.passed { "· " } else { "· measured " },
                            if t.passed {
                                "pass".to_owned()
                            } else {
                                fmt_value(&t.unit, t.value)
                            }
                        ),
                        p.c(if t.passed { p.ok } else { p.err }),
                    )
                }),
            ));
        }

        // Per-request breakdown.
        let head = div()
            .flex()
            .items_center()
            .flex_none()
            .h(s(26.))
            .px(s(10.))
            .gap(s(8.))
            .text_size(s(font::XS))
            .text_color(p.c(p.faint))
            .child(div().flex_1().child("REQUEST"))
            .child(cell("COUNT".into(), 64., p.c(p.faint)))
            .child(cell("FAILED".into(), 56., p.c(p.faint)))
            .child(cell("P50".into(), 68., p.c(p.faint)))
            .child(cell("P95".into(), 68., p.c(p.faint)))
            .child(cell("P99".into(), 68., p.c(p.faint)));
        let mut table = div()
            .flex()
            .flex_col()
            .flex_none()
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.hairline))
            .bg(p.c(p.panel))
            .child(head);
        for q in &st.per_request {
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .min_h(s(crate::theme::row_h()))
                    .px(s(10.))
                    .gap(s(8.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .text_size(s(font::S + 0.5))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap(s(6.))
                            .child(
                                div()
                                    .w(s(44.))
                                    .flex_none()
                                    .text_color(p.c(p.method(&q.method)))
                                    .child(q.method.clone()),
                            )
                            .child(div().truncate().child(q.name.clone())),
                    )
                    .child(cell(q.requests.to_string(), 64., p.c(p.text)))
                    .child(cell(
                        q.failed.to_string(),
                        56.,
                        if q.failed > 0 {
                            p.c(p.err)
                        } else {
                            p.c(p.muted)
                        },
                    ))
                    .child(cell(fmt_ms(q.latency.p50_ms), 68., p.c(p.text)))
                    .child(cell(fmt_ms(q.latency.p95_ms), 68., p.c(p.text)))
                    .child(cell(fmt_ms(q.latency.p99_ms), 68., p.c(p.text))),
            );
        }
        col = col.child(table);
        if let Some(top) = self.top_errors(st, p, cx) {
            col = col.child(top);
        }
        let e = &st.errors;
        col.child(
            div()
                .flex_none()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(format!(
                    "{} requests · {} · {} iterations · errors: http {}, timeout {}, connect {}, assertion {}, other {}{}{}",
                    st.requests,
                    human_bytes(st.bytes_in),
                    st.iterations,
                    e.http,
                    e.timeout,
                    e.connect,
                    e.assertion,
                    e.other,
                    if st.dropped_iterations > 0 {
                        format!(" · dropped {}", st.dropped_iterations)
                    } else {
                        String::new()
                    },
                    if st.setup_runs > 0 {
                        format!(" · setup {} run, {} failed", st.setup_runs, st.setup_failed)
                    } else {
                        String::new()
                    }
                )),
        )
    }

    fn confirm_dialog(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.confirm.as_ref()?;
        let peak = format!(
            "{} {}",
            c.peak,
            if c.open_model {
                "journeys per second"
            } else {
                "virtual users"
            }
        );
        let hosts = c.hosts.join(", ");
        Some(
            crate::qa::idiv("load-confirm")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .bg(gpui::black().opacity(0.45))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(10.))
                        .w(s(440.))
                        .p(s(18.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .text_size(s(font::L))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(icon("triangle-alert", 18.0, p.c(p.warn)))
                                .child("Send load to a non-local host?"),
                        )
                        .child(
                            div()
                                .text_size(s(font::M))
                                .text_color(p.c(p.muted))
                                .child(format!(
                                    "This run will send traffic to {hosts} at up to {peak}. Only load test systems you own or have permission to test."
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(s(8.))
                                .child(
                                    button(
                                        "load-confirm-no",
                                        "Cancel",
                                        None,
                                        BtnKind::Secondary,
                                        BtnSize::Lg,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    button(
                                        "load-confirm-yes",
                                        "Start load test",
                                        Some("play"),
                                        BtnKind::Danger,
                                        BtnSize::Lg,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(c) = this.confirm.take() {
                                            this.start_with(
                                                c.profile,
                                                true,
                                                c.skip_missing,
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn fmt_value(unit: &str, v: f64) -> String {
    match unit {
        "ms" => fmt_ms(v),
        "%" => format!("{v:.2}%"),
        "req/s" => format!("{v:.1}/s"),
        _ => format!("{v:.0}"),
    }
}

impl LoadView {
    /// `<project> / <environment>` shown in the results header (ADR 0030): a past run's
    /// own, else the one the next run uses (once the collection is known).
    pub(crate) fn scope_label(&self) -> Option<String> {
        if self.viewing_past
            && let Some(r) = &self.report
        {
            return Some(r.scope_label());
        }
        self.project
            .as_deref()
            .map(|p| rigel_engine::scope::label(p, self.env.as_deref()))
    }
}

impl Render for LoadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let left = self.left(p, window, cx);
        let right = self.right(p, window, cx);
        let confirm = self.confirm_dialog(p, cx);
        div()
            .relative()
            .flex()
            .size_full()
            .bg(p.c(p.bg))
            .text_color(p.c(p.text))
            .child(left)
            .child(right)
            .children(confirm)
    }
}
