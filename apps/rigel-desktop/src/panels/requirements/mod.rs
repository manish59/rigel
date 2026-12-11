//! Requirements: the project's `requirements.toml` as a table you can edit, and the
//! traceability of each requirement (which tests verify it, and whether it is covered).
//! A tested requirement shows the result of the latest protocol run (or "Not run" before
//! one). "Run protocol" runs the tests, collects manual steps and shows the evidence
//! (ADR 0041; `protocol_ui.rs`).

pub mod evidence;
mod freeze_ui;
pub mod model;
mod protocol_ui;

pub use protocol_ui::{EnvChoice, ProtocolCtx};

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, FontWeight, IntoElement, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_assure::trace::{TraceProblemKind, TraceStatus};
use rigel_model::{Requirement, Risk};

use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, icon, icon_btn, pill, vscroll};
use model::{Loaded, Place};

/// What the screen asks the app to do.
pub enum RequirementsEvent {
    /// Open a test item (top-level folder below the project root, path inside it).
    Open(Place),
    /// The user asked to trust the project (a protocol run needs it).
    Trust,
}

impl EventEmitter<RequirementsEvent> for RequirementsView {}

/// The add / edit card.
pub(crate) struct Form {
    /// Editing this id (`None`: adding a new one).
    pub(crate) editing: Option<String>,
    pub(crate) id: Entity<InputState>,
    pub(crate) text: Entity<InputState>,
    pub(crate) source: Entity<InputState>,
    pub(crate) risk: Risk,
    pub(crate) error: Option<String>,
}

/// The Requirements screen.
pub struct RequirementsView {
    project: Option<PathBuf>,
    data: Loaded,
    pub(crate) loading: bool,
    pub(crate) form: Option<Form>,
    confirm_delete: Option<String>,
    /// Newest load (an older one still running is dropped).
    generation: u64,
    /// The last save or delete failed: why.
    error: Option<String>,
    /// Environments and trust of the open project (for "Run protocol").
    ctx: ProtocolCtx,
    /// What is shown: the requirements, the run card or the evidence of a run.
    screen: protocol_ui::Screen,
    /// The tester's name, shared by the run card and the manual steps.
    tester: Option<Entity<InputState>>,
    /// Freeze status and the "Freeze…" card.
    freeze: freeze_ui::FreezeUi,
}

impl RequirementsView {
    /// An empty screen (no project).
    pub fn new() -> Self {
        Self {
            project: None,
            data: Loaded::default(),
            loading: false,
            form: None,
            confirm_delete: None,
            generation: 0,
            error: None,
            ctx: ProtocolCtx::default(),
            screen: protocol_ui::Screen::Main,
            tester: None,
            freeze: freeze_ui::FreezeUi::default(),
        }
    }

    /// Show the project at `root` (loads off the UI thread).
    pub fn set_project(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project != root {
            self.data = Loaded::default();
            self.form = None;
            self.confirm_delete = None;
            self.screen = protocol_ui::Screen::Main;
            // Trust belongs to the project: the host pushes the new project's after this.
            self.ctx = ProtocolCtx::default();
            self.freeze.reset();
        }
        self.project = root;
        self.error = None;
        self.reload(cx);
    }

    /// Read the requirements and the tests again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.clone() else {
            self.loading = false;
            cx.notify();
            return;
        };
        self.generation += 1;
        let gen_ = self.generation;
        self.loading = true;
        self.refresh_freeze(cx);
        let job = runtime().spawn_blocking(move || model::load(&root));
        cx.spawn(async move |this, cx| {
            let loaded = job.await.ok();
            this.update(cx, |t, cx| {
                if t.generation != gen_ {
                    return;
                }
                t.loading = false;
                if let Some(l) = loaded {
                    t.data = l;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The loaded data (tests).
    pub fn data(&self) -> &Loaded {
        &self.data
    }

    /// Run a file change off the UI thread, then reload.
    fn mutate(
        &mut self,
        job: impl FnOnce(&std::path::Path) -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.project.clone() else {
            return;
        };
        let task = runtime().spawn_blocking(move || job(&root));
        cx.spawn(async move |this, cx| {
            let res = task.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                match res {
                    Ok(()) => {
                        t.error = None;
                        t.form = None;
                    }
                    Err(e) => match &mut t.form {
                        Some(f) => f.error = Some(e),
                        None => t.error = Some(e),
                    },
                }
                t.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn open_form(
        &mut self,
        existing: Option<&Requirement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, text, source, risk) = match existing {
            Some(r) => (
                r.id.clone(),
                r.text.clone(),
                r.source.clone().unwrap_or_default(),
                r.risk,
            ),
            None => (
                model::next_id(&self.data.reqs),
                String::new(),
                String::new(),
                Risk::Medium,
            ),
        };
        let input = |ph: &'static str, v: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
        };
        let text_in = input("What the system must do", text, window, cx);
        let id_in = input("REQ-001", id, window, cx);
        let source_in = input("URS v2 section 4.1 (optional)", source, window, cx);
        text_in.update(cx, |s, cx| s.focus(window, cx));
        self.form = Some(Form {
            editing: existing.map(|r| r.id.clone()),
            id: id_in,
            text: text_in,
            source: source_in,
            risk,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn save_form(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &mut self.form else { return };
        let r = Requirement {
            id: f.id.read(cx).value().trim().to_owned(),
            text: f.text.read(cx).value().trim().to_owned(),
            risk: f.risk,
            source: Some(f.source.read(cx).value().trim().to_owned()).filter(|s| !s.is_empty()),
        };
        let new = f.editing.is_none();
        if let Err(e) = model::check(&self.data.reqs, &r, new) {
            f.error = Some(e);
            cx.notify();
            return;
        }
        f.error = None;
        self.mutate(
            move |root| {
                if new {
                    model::add(root, r)
                } else {
                    model::update(root, r)
                }
            },
            cx,
        );
    }

    pub(crate) fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        self.mutate(move |root| model::delete(root, &id), cx);
    }
}

impl Default for RequirementsView {
    fn default() -> Self {
        Self::new()
    }
}

/// Colour of a coverage status.
fn status_color(p: Palette, s: TraceStatus) -> gpui::Hsla {
    p.c(match s {
        TraceStatus::Untested => p.warn,
        TraceStatus::NotRun => p.muted,
        TraceStatus::Pass => p.ok,
        TraceStatus::Fail => p.err,
    })
}

/// Colour of a risk.
fn risk_color(p: Palette, r: Risk) -> gpui::Hsla {
    p.c(match r {
        Risk::Low => p.muted,
        Risk::Medium => p.warn,
        Risk::High => p.err,
    })
}

fn heading(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

impl Render for RequirementsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !matches!(self.screen, protocol_ui::Screen::Main) {
            return self.render_protocol(window, cx);
        }
        let p = pal(cx);
        let rows = model::rows(&self.data);
        let untested = rows
            .iter()
            .filter(|r| r.status == TraceStatus::Untested)
            .count();
        let summary = if self.project.is_none() {
            "Open a project to see its requirements.".to_owned()
        } else if self.loading && rows.is_empty() {
            "Loading…".to_owned()
        } else if rows.is_empty() {
            "No requirements yet.".to_owned()
        } else {
            format!(
                "{} requirement{}, {} untested",
                rows.len(),
                if rows.len() == 1 { "" } else { "s" },
                untested
            )
        };
        let can_edit = self.project.is_some() && self.data.error.is_none();

        let toolbar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .px(s(14.))
            .h(s(44.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_1()
                    .text_size(s(font::M))
                    .text_color(p.c(p.muted))
                    .child(summary),
            )
            .child(
                icon_btn("req-refresh", "@refresh-cw", "Read the files again", p)
                    .on_click(cx.listener(|t, _, _, cx| t.reload(cx))),
            )
            .child(
                button(
                    "proto-run",
                    "Run protocol",
                    Some("play"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(self.project.is_none(), |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, w, cx| t.open_run_dialog(w, cx))),
            )
            .child(
                button(
                    "req-add",
                    "Add requirement",
                    Some("plus"),
                    BtnKind::Primary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(!can_edit, |d| d.opacity(0.5))
                .on_click(cx.listener(move |t, _, w, cx| {
                    if can_edit {
                        t.open_form(None, w, cx)
                    }
                })),
            );

        // Left: the table (with the form on top).
        let mut left = div().flex().flex_col().gap(s(10.)).p(s(14.));
        if let Some(e) = &self.data.error {
            left = left.child(
                div()
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.err))
                    .bg(p.c(p.err).opacity(0.08))
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .child(format!(
                        "requirements.toml cannot be read, so it is not editable here. {e}"
                    )),
            );
        }
        if let Some(e) = &self.error {
            left = left.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        if let Some(f) = &self.form {
            left = left.child(self.render_form(f, p, cx));
        }
        left = left.child(heading("Requirements", p));
        if rows.is_empty() && self.data.error.is_none() && !self.loading {
            left = left.child(div().text_size(s(font::S)).text_color(p.c(p.faint)).child(
                "Add the first requirement. Tests then cite its id in their Validation tab.",
            ));
        }
        for (ix, row) in rows.iter().enumerate() {
            let r = &row.req;
            let id = r.id.clone();
            let confirming = self.confirm_delete.as_deref() == Some(r.id.as_str());
            let r_edit = r.clone();
            let actions = if confirming {
                let id2 = id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .child(
                        button(
                            ("req-del-yes", ix),
                            "Delete",
                            None,
                            BtnKind::Danger,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |t, _, _, cx| t.delete(id2.clone(), cx))),
                    )
                    .child(
                        button(
                            ("req-del-no", ix),
                            "Keep",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.confirm_delete = None;
                            cx.notify();
                        })),
                    )
            } else {
                div()
                    .flex()
                    .items_center()
                    .child(icon_btn(("req-edit", ix), "@pencil", "Edit", p).on_click(
                        cx.listener(move |t, _, w, cx| t.open_form(Some(&r_edit), w, cx)),
                    ))
                    .child(icon_btn(("req-del", ix), "@trash-2", "Delete", p).on_click(
                        cx.listener(move |t, _, _, cx| {
                            t.confirm_delete = Some(id.clone());
                            cx.notify();
                        }),
                    ))
            };
            left = left.child(
                crate::qa::idiv(("req-row", ix))
                    .flex()
                    .items_start()
                    .gap(s(10.))
                    .py(s(6.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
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
                            .flex()
                            .flex_col()
                            .gap(s(2.))
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.text))
                                    .child(r.text.clone()),
                            )
                            .children(r.source.clone().map(|src| {
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(src)
                            })),
                    )
                    .child(badge(model::risk_label(r.risk), risk_color(p, r.risk)))
                    .child(actions),
            );
        }

        // Right: traceability and problems.
        let mut right = div().flex().flex_col().gap(s(8.)).p(s(14.));
        right = right.child(heading("Traceability", p));
        if let Some(l) = &self.data.run_label {
            right = right.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(l.clone()),
            );
        }
        if rows.is_empty() {
            right = right.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Nothing to trace yet."),
            );
        }
        for (ix, row) in rows.iter().enumerate() {
            let mut card = crate::qa::idiv(("trace-row", ix))
                .flex()
                .flex_col()
                .gap(s(4.))
                .p(s(10.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .flex_1()
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(row.req.id.clone()),
                        )
                        .child(pill(
                            model::status_label(row.status),
                            status_color(p, row.status),
                        )),
                );
            if row.tests.is_empty() {
                card = card.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child("No test verifies this yet."),
                );
            }
            for (tx, (path, name)) in row.tests.iter().enumerate() {
                card =
                    card.child(self.test_link(("trace-test", ix * 1000 + tx), path, name, p, cx));
            }
            right = right.child(card);
        }

        right = right.child(self.render_past_runs(p, cx));
        let problems = &self.data.trace.problems;
        right = right.child(div().mt(s(8.)).child(heading("Problems", p)));
        if problems.is_empty() {
            right = right.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(icon("circle-check", 14.0, p.c(p.ok)))
                    .child("No problems found."),
            );
        }
        for (ix, prob) in problems.iter().enumerate() {
            let err = prob.kind == TraceProblemKind::UnknownRequirement;
            let tone = if err { p.err } else { p.warn };
            let mut card = crate::qa::idiv(("trace-problem", ix))
                .flex()
                .items_start()
                .gap(s(8.))
                .child(div().mt(s(2.)).child(icon(
                    if err {
                        "circle-alert"
                    } else {
                        "triangle-alert"
                    },
                    14.0,
                    p.c(tone),
                )))
                .child({
                    let mut col = div().flex().flex_col().gap(s(1.)).flex_1().min_w_0().child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(format!("{}: {}", model::problem_label(prob), prob.message)),
                    );
                    col = col.child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(prob.hint.clone()),
                    );
                    if let Some(t) = &prob.test {
                        let name = self
                            .data
                            .tests
                            .get(t)
                            .map_or_else(|| t.clone(), |x| x.0.clone());
                        col = col.child(self.test_link(("problem-test", ix), t, &name, p, cx));
                    }
                    col
                });
            card = card.py(s(2.));
            right = right.child(card);
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(toolbar)
            .child(self.render_freeze(p, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .border_r_1()
                            .border_color(p.c(p.hairline))
                            .child(vscroll("req-left", window, cx, left)),
                    )
                    .child(div().w(s(420.)).flex_none().h_full().child(vscroll(
                        "req-right",
                        window,
                        cx,
                        right,
                    ))),
            )
            .into_any_element()
    }
}

impl RequirementsView {
    /// A clickable test name that opens the item.
    fn test_link(
        &self,
        id: (&'static str, usize),
        path: &str,
        name: &str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let place = self.data.tests.get(path).map(|t| t.1.clone());
        crate::qa::idiv(id)
            .flex()
            .items_center()
            .gap(s(6.))
            .cursor_pointer()
            .text_size(s(font::S))
            .text_color(p.c(p.accent))
            .hover(|h| h.underline())
            .child(icon("file-text", 13.0, p.c(p.muted)))
            .child(div().truncate().child(name.to_owned()))
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(pl) = place.clone() {
                    cx.emit(RequirementsEvent::Open(pl));
                }
            }))
    }

    fn render_form(&self, f: &Form, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let field = |label: &str, input: &Entity<InputState>, w: Option<f32>| {
            div()
                .flex()
                .flex_col()
                .gap(s(3.))
                .when_some(w, |d, w| d.w(s(w)).flex_none())
                .when(w.is_none(), |d| d.flex_1().min_w_0())
                .child(heading(label, p))
                .child(
                    div()
                        .h(s(crate::theme::control_h()))
                        .px(s(6.))
                        .flex()
                        .items_center()
                        .rounded(s(radius::M))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.bg))
                        .child(Input::new(input).appearance(false).bordered(false)),
                )
        };
        let risk_ix = match f.risk {
            Risk::Low => 0,
            Risk::Medium => 1,
            Risk::High => 2,
        };
        let me = cx.entity();
        let editing = f.editing.is_some();
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(12.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.accent))
            .bg(p.c(p.panel))
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(if editing {
                        "Edit requirement"
                    } else {
                        "New requirement"
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    .child(if editing {
                        // Tests cite the id: it is fixed once created.
                        div()
                            .w(s(120.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(s(3.))
                            .child(heading("Id", p))
                            .child(
                                div()
                                    .h(s(crate::theme::control_h()))
                                    .flex()
                                    .items_center()
                                    .font_family(font::MONO)
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.muted))
                                    .child(f.id.read(cx).value().to_string()),
                            )
                    } else {
                        field("Id", &f.id, Some(120.))
                    })
                    .child(field("Text", &f.text, None)),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(s(8.))
                    .child(field("Source", &f.source, None))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(3.))
                            .child(heading("Risk", p))
                            .child(crate::ui::segmented(
                                "req-risk",
                                &["Low", "Medium", "High"],
                                risk_ix,
                                p,
                                move |i, _, cx| {
                                    me.update(cx, |t, cx| {
                                        if let Some(f) = &mut t.form {
                                            f.risk = [Risk::Low, Risk::Medium, Risk::High][i];
                                            cx.notify();
                                        }
                                    })
                                },
                            )),
                    ),
            )
            .children(
                f.error
                    .clone()
                    .map(|e| div().text_size(s(font::S)).text_color(p.c(p.err)).child(e)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(s(6.))
                    .child(
                        button(
                            "req-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.form = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            "req-save",
                            "Save",
                            None,
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.save_form(cx))),
                    ),
            )
            .into_any_element()
    }
}
