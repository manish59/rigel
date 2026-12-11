//! Freezing a protocol from the Requirements screen: the freeze status of the project (the
//! newest freeze tag, and what changed since) and the "Freeze…" card that creates the tag.
//!
//! The git work is `rigel_assure::freeze`, the same code as `rigel protocol freeze`, and runs
//! off the UI thread. Rigel only creates the tag; publishing it stays with the user's own git.

use gpui::prelude::*;
use gpui::{AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, Window, div};
use gpui_component::input::InputState;
use rigel_assure::freeze::{FreezeOutcome, FreezeStatus, freeze, status};

use super::RequirementsView;
use super::protocol_ui::{field, label, note};
use crate::exec::runtime;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon};

/// What is known about the project's freeze state.
#[derive(Default)]
pub(crate) enum FreezeInfo {
    /// Not asked (no project, or it is not trusted).
    #[default]
    Unknown,
    /// Asked; the answer is on its way.
    Checking,
    /// Answered.
    Known(Box<FreezeStatus>),
}

/// The "Freeze…" card.
pub(crate) struct FreezeForm {
    tag: Entity<InputState>,
    message: Entity<InputState>,
    /// Why the freeze was refused, one plain sentence each.
    reasons: Vec<String>,
    busy: bool,
}

/// Everything the Requirements screen keeps about freezing.
#[derive(Default)]
pub(crate) struct FreezeUi {
    pub(crate) info: FreezeInfo,
    form: Option<FreezeForm>,
    /// The last freeze that worked (shows how to publish it).
    done: Option<FreezeOutcome>,
    /// Newest status request (an older one still running is dropped).
    generation: u64,
}

impl FreezeUi {
    /// Forget everything about the previous project. The counter keeps growing, so an answer
    /// still on its way for the old project is dropped.
    pub(crate) fn reset(&mut self) {
        let generation = self.generation + 1;
        *self = Self::default();
        self.generation = generation;
    }
}

impl RequirementsView {
    /// Ask git for the freeze status, off the UI thread. Only for a trusted project: git
    /// reads the repository's configuration.
    pub(crate) fn refresh_freeze(&mut self, cx: &mut Context<Self>) {
        let (Some(root), true) = (self.project.clone(), self.ctx.trusted) else {
            self.freeze.info = FreezeInfo::Unknown;
            return;
        };
        self.freeze.generation += 1;
        let gen_ = self.freeze.generation;
        if matches!(self.freeze.info, FreezeInfo::Unknown) {
            self.freeze.info = FreezeInfo::Checking;
        }
        let asked = root.clone();
        let job = runtime().spawn_blocking(move || status(&root));
        cx.spawn(async move |this, cx| {
            let st = job.await.ok();
            this.update(cx, |t, cx| {
                if t.freeze.generation == gen_
                    && t.project.as_ref() == Some(&asked)
                    && t.ctx.trusted
                    && let Some(st) = st
                {
                    t.freeze.info = FreezeInfo::Known(Box::new(st));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open the "Freeze…" card.
    pub fn open_freeze_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.is_none() || !self.ctx.trusted || self.freeze.form.is_some() {
            return;
        }
        let tag = cx.new(|cx| InputState::new(window, cx).placeholder("protocol-v1"));
        let message = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Why this is approved (optional)")
        });
        tag.update(cx, |st, cx| st.focus(window, cx));
        self.freeze.done = None;
        self.freeze.form = Some(FreezeForm {
            tag,
            message,
            reasons: Vec::new(),
            busy: false,
        });
        cx.notify();
    }

    /// Close the "Freeze…" card.
    pub(crate) fn close_freeze_form(&mut self, cx: &mut Context<Self>) {
        self.freeze.form = None;
        cx.notify();
    }

    /// Create the tag with what the card says.
    pub(crate) fn submit_freeze(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.clone() else {
            return;
        };
        let trusted = self.ctx.trusted;
        let Some(f) = &mut self.freeze.form else {
            return;
        };
        if f.busy {
            return;
        }
        if !trusted {
            f.reasons =
                vec!["Trust this project first: git reads the project's configuration.".into()];
            cx.notify();
            return;
        }
        let tag = f.tag.read(cx).value().trim().to_owned();
        let message = f.message.read(cx).value().trim().to_owned();
        if tag.is_empty() {
            f.reasons = vec!["Enter a name for the tag, for example protocol-v1.".into()];
            cx.notify();
            return;
        }
        f.reasons.clear();
        f.busy = true;
        let asked = root.clone();
        let job = runtime().spawn_blocking(move || {
            freeze(
                &root,
                &tag,
                Some(&message).filter(|m| !m.is_empty()).map(String::as_str),
            )
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |t, cx| {
                if t.project.as_ref() != Some(&asked) {
                    return;
                }
                match res {
                    Ok(Ok(out)) => {
                        t.freeze.form = None;
                        t.freeze.done = Some(out);
                    }
                    Ok(Err(refusal)) => {
                        if let Some(f) = &mut t.freeze.form {
                            f.busy = false;
                            f.reasons = refusal.reasons;
                        }
                    }
                    Err(e) => {
                        if let Some(f) = &mut t.freeze.form {
                            f.busy = false;
                            f.reasons = vec![format!("The freeze did not finish: {e}")];
                        }
                    }
                }
                t.refresh_freeze(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The freeze status line, the "Freeze…" card and the note after a freeze.
    pub(crate) fn render_freeze(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let (text, tone, detail) = if self.project.is_none() {
            (
                "Open a project to see its freeze status.".to_owned(),
                p.c(p.muted),
                None,
            )
        } else if !self.ctx.trusted {
            (
                "Trust this project to see its freeze status: git reads the project's \
                 configuration."
                    .to_owned(),
                p.c(p.muted),
                None,
            )
        } else {
            match &self.freeze.info {
                FreezeInfo::Unknown | FreezeInfo::Checking => {
                    ("Checking the freeze status…".to_owned(), p.c(p.faint), None)
                }
                FreezeInfo::Known(st) => {
                    let tone = if st.is_frozen() {
                        p.c(p.ok)
                    } else if st.latest.is_some() {
                        p.c(p.warn)
                    } else {
                        p.c(p.muted)
                    };
                    let detail = (!st.changed.is_empty()).then(|| {
                        let shown: Vec<&str> =
                            st.changed.iter().take(5).map(String::as_str).collect();
                        let more = st.changed.len().saturating_sub(shown.len());
                        let mut line = shown.join(", ");
                        if more > 0 {
                            line.push_str(&format!(" and {more} more"));
                        }
                        line
                    });
                    (st.headline(), tone, detail)
                }
            }
        };
        let can = self.project.is_some() && self.ctx.trusted && self.freeze.form.is_none();
        let mut col = div().flex().flex_col().flex_none().gap(s(8.));
        col = col.child(
            crate::qa::idiv("freeze-status")
                .flex()
                .items_center()
                .gap(s(8.))
                .px(s(14.))
                .py(s(6.))
                .border_b_1()
                .border_color(p.c(p.hairline))
                .child(icon("lock", 14.0, tone))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tone)
                                .child(text),
                        )
                        .children(detail.map(|d| {
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(format!("Changed: {d}"))
                        })),
                )
                .child(
                    button(
                        "freeze-open",
                        "Freeze…",
                        Some("lock"),
                        BtnKind::Secondary,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .when(!can, |d| d.opacity(0.5))
                    .on_click(cx.listener(|t, _, w, cx| t.open_freeze_form(w, cx))),
                ),
        );
        if let Some(out) = &self.freeze.done {
            let cmd = out.push_command.clone();
            col = col.child(
                div().mx(s(14.)).child(
                    note(
                        "circle-check",
                        p.c(p.ok),
                        format!(
                            "Frozen as {} ({} requirement{}, {} test{}). Nothing was pushed. \
                                 To publish it, run: {}. On GitHub, add a tag protection rule \
                                 for the tag name so nobody can move it.",
                            out.tag,
                            out.requirements,
                            if out.requirements == 1 { "" } else { "s" },
                            out.tests,
                            if out.tests == 1 { "" } else { "s" },
                            out.push_command
                        ),
                        p,
                    )
                    .child(
                        button(
                            "freeze-copy",
                            "Copy command",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(cmd.clone()));
                        })),
                    ),
                ),
            );
        }
        if let Some(f) = &self.freeze.form {
            col = col.child(div().px(s(14.)).child(self.render_freeze_form(f, p, cx)));
        }
        col.into_any_element()
    }

    fn render_freeze_form(&self, f: &FreezeForm, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut card = crate::qa::idiv("freeze-form")
            .flex()
            .flex_col()
            .gap(s(10.))
            .max_w(s(560.))
            .p(s(16.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child("Freeze the protocol"),
            )
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "Creates a git tag on the current commit. Do this after the tests are reviewed \
                 and approved: later runs record the tag, and any change after it is shown. \
                 Nothing is pushed.",
            ))
            .child(field("freeze-tag", "Tag name", &f.tag, p))
            .child(field("freeze-message", "Message (optional)", &f.message, p));
        if !f.reasons.is_empty() {
            card = card.child(
                crate::qa::idiv("freeze-refused")
                    .flex()
                    .flex_col()
                    .gap(s(3.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(label("Not frozen", p))
                    .children(f.reasons.iter().map(|r| div().child(format!("- {r}")))),
            );
        }
        card.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(s(8.))
                .child(
                    button(
                        "freeze-cancel",
                        "Cancel",
                        None,
                        BtnKind::Ghost,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|t, _, _, cx| t.close_freeze_form(cx))),
                )
                .child(
                    button(
                        "freeze-go",
                        if f.busy { "Freezing…" } else { "Freeze" },
                        Some("lock"),
                        BtnKind::Primary,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .when(f.busy, |d| d.opacity(0.5))
                    .on_click(cx.listener(|t, _, _, cx| t.submit_freeze(cx))),
                ),
        )
        .into_any_element()
    }

    /// What the freeze card holds (tests and QA).
    #[cfg(test)]
    pub fn type_freeze(
        &mut self,
        tag: &str,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(f) = &self.freeze.form {
            f.tag
                .update(cx, |st, cx| st.set_value(tag.to_owned(), window, cx));
            f.message
                .update(cx, |st, cx| st.set_value(message.to_owned(), window, cx));
        }
    }

    /// The freeze status shown (tests).
    #[cfg(test)]
    pub fn freeze_status(&self) -> Option<&FreezeStatus> {
        match &self.freeze.info {
            FreezeInfo::Known(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    /// Why the last freeze was refused (tests).
    #[cfg(test)]
    pub fn freeze_reasons(&self) -> Vec<String> {
        self.freeze
            .form
            .as_ref()
            .map(|f| f.reasons.clone())
            .unwrap_or_default()
    }

    /// The freeze that worked last (tests).
    #[cfg(test)]
    pub fn freeze_done(&self) -> Option<&FreezeOutcome> {
        self.freeze.done.as_ref()
    }
}
