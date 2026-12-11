//! Validation panel: which requirements this item verifies, its risk, qualification phase
//! and the result it expects (the `[validation]` table, ADR 0041). An empty panel saves no
//! `[validation]` table.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::{Phase, Requirement, Risk, Validation};

use super::{PanelCtx, PanelDef, count_badge};
use crate::exec::runtime;
use crate::model::{Draft, DraftEvent};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, icon};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "validation",
    title: "Validation",
    badge: |r| {
        r.validation
            .as_ref()
            .and_then(|v| count_badge(v.verifies.len()))
    },
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    let project = ctx.project.clone();
    cx.new(|cx| ValidationPanel::new(draft, project, window, cx))
        .into()
}

/// What to store: `None` when nothing is set (the file then has no `[validation]` table).
pub(crate) fn tidy(mut v: Validation) -> Option<Validation> {
    v.expected = v.expected.filter(|t| !t.trim().is_empty());
    let empty =
        v.verifies.is_empty() && v.risk.is_none() && v.phase.is_none() && v.expected.is_none();
    (!empty).then_some(v)
}

/// Add `id` to the verified requirements unless it is there.
pub(crate) fn add_id(v: &mut Validation, id: &str) {
    if !v.verifies.iter().any(|x| x == id) {
        v.verifies.push(id.to_owned());
    }
}

/// Requirement ids that `reqs` does not know (shown in red).
pub(crate) fn unknown_ids<'a>(v: &'a Validation, reqs: &[Requirement]) -> Vec<&'a str> {
    v.verifies
        .iter()
        .map(String::as_str)
        .filter(|id| !reqs.iter().any(|r| r.id == *id))
        .collect()
}

const RISKS: [Risk; 3] = [Risk::Low, Risk::Medium, Risk::High];
const PHASES: [Phase; 3] = [Phase::Iq, Phase::Oq, Phase::Pq];

/// The Validation panel entity.
pub struct ValidationPanel {
    draft: Entity<Draft>,
    project: Option<PathBuf>,
    /// The project's requirements; `None` until read.
    known: Option<Vec<Requirement>>,
    picking: bool,
    expected: Entity<InputState>,
    writing: bool,
    generation: u64,
    _subs: [Subscription; 2],
}

impl ValidationPanel {
    fn new(
        draft: Entity<Draft>,
        project: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = current(&draft, cx).expected.unwrap_or_default();
        let expected = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("What a correct result looks like, in plain words")
        });
        expected.update(cx, |st, cx| st.set_value(text, window, cx));
        let s1 = cx.subscribe(&expected, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                this.writing = true;
                this.edit(cx, |v| v.expected = Some(text));
                this.writing = false;
            }
        });
        let s2 = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, draft, ev: &DraftEvent, window, cx| {
                if *ev == DraftEvent::Edited && !this.writing {
                    let want = current(draft, cx).expected.unwrap_or_default();
                    if this.expected.read(cx).value().as_ref() != want.as_str() {
                        this.expected
                            .update(cx, |st, cx| st.set_value(want, window, cx));
                    }
                    cx.notify();
                }
            },
        );
        let mut me = Self {
            draft,
            project,
            known: None,
            picking: false,
            expected,
            writing: false,
            generation: 0,
            _subs: [s1, s2],
        };
        me.reload(cx);
        me
    }

    /// Read `requirements.toml` off the UI thread.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.clone() else {
            self.known = Some(Vec::new());
            return;
        };
        self.generation += 1;
        let gen_ = self.generation;
        let job = runtime().spawn_blocking(move || {
            rigel_model::validation::load_requirements(&root).unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let reqs = job.await.unwrap_or_default();
            this.update(cx, |t, cx| {
                if t.generation == gen_ {
                    t.known = Some(reqs);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Change the `[validation]` table and mark the tab dirty.
    pub(crate) fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Validation)) {
        self.draft.update(cx, |d, cx| {
            let mut v = d.request.validation.clone().unwrap_or_default();
            f(&mut v);
            let new = tidy(v);
            if d.request.validation != new {
                d.request.validation = new;
                d.dirty = true;
                cx.emit(DraftEvent::Edited);
                cx.notify();
            }
        });
        cx.notify();
    }
}

fn current(draft: &Entity<Draft>, cx: &App) -> Validation {
    draft
        .read(cx)
        .request
        .validation
        .clone()
        .unwrap_or_default()
}

fn heading(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

impl Render for ValidationPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let v = current(&self.draft, cx);
        let known = self.known.clone().unwrap_or_default();
        let loaded = self.known.is_some();
        let risk_ix = v
            .risk
            .and_then(|r| RISKS.iter().position(|x| *x == r))
            .map_or(0, |i| i + 1);
        let phase_ix = v
            .phase
            .and_then(|r| PHASES.iter().position(|x| *x == r))
            .map_or(0, |i| i + 1);

        let unknown: Vec<String> = if loaded {
            unknown_ids(&v, &known)
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let chips = v.verifies.iter().enumerate().map(|(ix, id)| {
            let bad = unknown.contains(id);
            let tone = if bad { p.err } else { p.accent };
            let drop_id = id.clone();
            crate::qa::idiv(("val-chip", ix))
                .flex()
                .items_center()
                .gap(s(4.))
                .h(s(24.))
                .pl(s(8.))
                .pr(s(4.))
                .rounded(s(radius::S))
                .bg(p.c(tone).opacity(0.14))
                .text_color(p.c(tone))
                .font_family(font::MONO)
                .text_size(s(font::S))
                .when(bad, |d| {
                    d.tooltip(crate::ui::tip("Not in requirements.toml"))
                })
                .child(id.clone())
                .child(
                    crate::qa::idiv(("val-chip-x", ix))
                        .cursor_pointer()
                        .rounded(s(radius::S))
                        .hover(move |h| h.bg(p.c(tone).opacity(0.25)))
                        .child(icon("x", 13.0, p.c(tone)))
                        .on_click(cx.listener(move |t, _, _, cx| {
                            let id = drop_id.clone();
                            t.edit(cx, |v| v.verifies.retain(|x| *x != id));
                        })),
                )
        });

        let picker = self.picking.then(|| {
            let free: Vec<&Requirement> = known
                .iter()
                .filter(|r| !v.verifies.contains(&r.id))
                .collect();
            let mut list = div()
                .id("val-picker")
                .flex()
                .flex_col()
                .max_h(s(220.))
                .overflow_y_scroll()
                .p(s(4.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel));
            if free.is_empty() {
                list = list.child(
                    div()
                        .p(s(8.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(if known.is_empty() {
                            "No requirements yet. Add them in Requirements, from the project menu."
                        } else {
                            "Every requirement is already added."
                        }),
                );
            }
            for (ix, r) in free.into_iter().enumerate() {
                let id = r.id.clone();
                list = list.child(
                    crate::qa::idiv(("val-pick", ix))
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .px(s(8.))
                        .py(s(5.))
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .hover(move |h| h.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |t, _, _, cx| {
                            let id = id.clone();
                            t.edit(cx, |v| add_id(v, &id));
                        }))
                        .child(
                            div()
                                .w(s(80.))
                                .flex_none()
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(r.id.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(r.text.clone()),
                        )
                        .child(badge(
                            r.risk.as_str(),
                            p.c(match r.risk {
                                Risk::Low => p.muted,
                                Risk::Medium => p.warn,
                                Risk::High => p.err,
                            }),
                        )),
                );
            }
            list
        });

        let me = cx.entity();
        let me2 = cx.entity();
        crate::qa::idiv("validation-panel")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(s(16.))
            .gap(s(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(heading("Verifies", p))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(s(6.))
                            .children(chips)
                            .child(
                                button(
                                    "val-add",
                                    "Add requirement",
                                    Some("plus"),
                                    BtnKind::Secondary,
                                    BtnSize::Sm,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |t, _, _, cx| {
                                        t.picking = !t.picking;
                                        if t.picking {
                                            t.reload(cx);
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .children(picker),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(s(24.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(6.))
                            .child(heading("Risk", p))
                            .child(crate::ui::segmented(
                                "val-risk",
                                &["Not set", "Low", "Medium", "High"],
                                risk_ix,
                                p,
                                move |i, _, cx| {
                                    me.update(cx, |t, cx| {
                                        t.edit(cx, |v| v.risk = i.checked_sub(1).map(|i| RISKS[i]))
                                    })
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(6.))
                            .child(heading("Phase", p))
                            .child(crate::ui::segmented(
                                "val-phase",
                                &["Not set", "IQ", "OQ", "PQ"],
                                phase_ix,
                                p,
                                move |i, _, cx| {
                                    me2.update(cx, |t, cx| {
                                        t.edit(cx, |v| {
                                            v.phase = i.checked_sub(1).map(|i| PHASES[i])
                                        })
                                    })
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(heading("Expected", p))
                    .child(
                        crate::qa::idiv("val-expected")
                            .h(s(110.))
                            .p(s(8.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .text_size(s(font::S))
                            .child(
                                Input::new(&self.expected)
                                    .h_full()
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str) -> Requirement {
        Requirement {
            id: id.into(),
            text: "t".into(),
            risk: Risk::Low,
            source: None,
        }
    }

    #[test]
    fn empty_validation_is_not_stored() {
        assert_eq!(tidy(Validation::default()), None);
        let blank = Validation {
            expected: Some("  \n".into()),
            ..Validation::default()
        };
        assert_eq!(tidy(blank), None);
        let one = Validation {
            phase: Some(Phase::Oq),
            ..Validation::default()
        };
        assert_eq!(tidy(one.clone()), Some(one));
    }

    #[test]
    fn ids_are_added_once_and_unknown_ones_found() {
        let mut v = Validation::default();
        add_id(&mut v, "REQ-001");
        add_id(&mut v, "REQ-001");
        add_id(&mut v, "REQ-9");
        assert_eq!(v.verifies, ["REQ-001", "REQ-9"]);
        assert_eq!(unknown_ids(&v, &[req("REQ-001")]), ["REQ-9"]);
    }

    #[test]
    fn saved_item_has_a_validation_table_only_when_set() {
        let mut r = rigel_model::Request::new("r", "GET", "http://x");
        assert!(!toml::to_string(&r).unwrap().contains("validation"));
        r.validation = tidy(Validation {
            verifies: vec!["REQ-001".into()],
            risk: Some(Risk::High),
            phase: Some(Phase::Pq),
            expected: Some("Totals match.".into()),
        });
        let text = toml::to_string(&r).unwrap();
        assert!(text.contains("[validation]"), "{text}");
        let back: rigel_model::Request = toml::from_str(&text).unwrap();
        assert_eq!(back.validation, r.validation);
    }
}
