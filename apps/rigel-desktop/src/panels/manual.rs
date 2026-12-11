//! The editor of a manual step (`*.manual.toml`): its name, the instructions a person
//! follows, and the Validation section. No URL bar and no Send: a manual step is done by
//! a tester when a protocol runs (ADR 0041).

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};

use super::request::{PanelCtx, validation};
use crate::model::{Draft, DraftEvent};
use crate::theme::{font, pal, radius, s};

/// The manual step editor entity.
pub struct ManualEditor {
    draft: Entity<Draft>,
    name: Entity<InputState>,
    instructions: Entity<InputState>,
    /// The Validation panel (an `Entity<ValidationPanel>`).
    pub(crate) validation: AnyView,
    writing: bool,
    _subs: Vec<Subscription>,
}

impl ManualEditor {
    /// Build the editor for the tab's draft.
    pub fn new(
        draft: Entity<Draft>,
        project: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let ctx = PanelCtx {
            draft: draft.clone(),
            root: None,
            project,
            src: None,
        };
        let validation = (validation::DEF.build)(&ctx, window, cx);
        cx.new(|cx| {
            let (name_text, text) = {
                let d = draft.read(cx);
                (
                    d.request.name.clone(),
                    d.request.instructions.clone().unwrap_or_default(),
                )
            };
            let name = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("What this step checks")
                    .default_value(name_text)
            });
            let instructions = cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .placeholder("Write the steps, one per line")
                    .default_value(text)
            });
            let s1 = cx.subscribe(&name, |this: &mut Self, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.write(cx, |d| d.request.name = text);
                }
            });
            let s2 = cx.subscribe(
                &instructions,
                |this: &mut Self, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        this.write(cx, |d| d.request.instructions = Some(text));
                    }
                },
            );
            // The draft changed under us (reloaded from disk): follow it.
            let s3 = cx.subscribe_in(
                &draft,
                window,
                |this: &mut Self, draft, ev: &DraftEvent, window, cx| {
                    if *ev != DraftEvent::Edited || this.writing {
                        return;
                    }
                    let (name, text) = {
                        let d = draft.read(cx);
                        (
                            d.request.name.clone(),
                            d.request.instructions.clone().unwrap_or_default(),
                        )
                    };
                    for (input, want) in [(&this.name, name), (&this.instructions, text)] {
                        if input.read(cx).value().as_ref() != want.as_str() {
                            input.update(cx, |st, cx| st.set_value(want, window, cx));
                        }
                    }
                },
            );
            Self {
                draft,
                name,
                instructions,
                validation,
                writing: false,
                _subs: vec![s1, s2, s3],
            }
        })
    }

    /// Edit the draft (marks the tab dirty, so the normal save and autosave apply).
    fn write(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Draft)) {
        self.writing = true;
        self.draft.update(cx, |d, cx| {
            f(d);
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
        self.writing = false;
    }
}

fn label(text: &str, p: crate::theme::Palette) -> gpui::Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

impl Render for ManualEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(s(6.))
                    .p(s(16.))
                    .child(label("Name", p))
                    .child(
                        crate::qa::idiv("manual-name")
                            .flex_none()
                            .h(s(crate::theme::control_h()))
                            .px(s(6.))
                            .flex()
                            .items_center()
                            .rounded(s(radius::M))
                            .border_1()
                            .border_color(p.c(p.border))
                            .bg(p.c(p.panel))
                            .child(Input::new(&self.name).appearance(false).bordered(false)),
                    )
                    .child(div().mt(s(8.)).child(label("Instructions", p)))
                    .child(
                        crate::qa::idiv("manual-instructions")
                            .flex_1()
                            .min_h(s(140.))
                            .p(s(8.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .child(
                                Input::new(&self.instructions)
                                    .h_full()
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h(s(330.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .child(self.validation.clone()),
            )
    }
}
