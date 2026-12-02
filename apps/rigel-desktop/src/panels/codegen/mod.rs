//! Code generation panel: language picker over every `rigel-codegen` target
//! and a live snippet for the active draft. Call [`CodegenView::set_request`]
//! whenever the draft changes.
#![allow(dead_code)] // Hosted by the lead after merge (palette command).

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, EventEmitter, FontWeight, IntoElement, Window, div};
use rigel_codegen::Target;
use rigel_model::{Auth, Request};
use rigel_script::VariableScopes;

use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::label;

pub mod logic;

/// What the panel tells its host.
pub enum CodegenEvent {
    /// The user dismissed the panel.
    Close,
}

/// The code generation entity.
pub struct CodegenView {
    request: Request,
    inherited: Auth,
    vars: VariableScopes,
    base_dir: PathBuf,
    target: Target,
    snippet: Result<String, String>,
    generation: u64,
    note: Option<String>,
}

impl EventEmitter<CodegenEvent> for CodegenView {}

impl CodegenView {
    /// Create the panel for `request` and generate the first snippet.
    pub fn new(
        request: Request,
        inherited: Auth,
        vars: VariableScopes,
        base_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut v = Self {
            request,
            inherited,
            vars,
            base_dir,
            target: logic::default_target(),
            snippet: Ok(String::new()),
            generation: 0,
            note: None,
        };
        v.regenerate(cx);
        v
    }

    /// Replace the request (live updates as the draft is edited).
    pub fn set_request(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.request != request {
            self.request = request;
            self.regenerate(cx);
        }
    }

    /// Pick the output language.
    pub fn set_target(&mut self, target: Target, cx: &mut Context<Self>) {
        self.target = target;
        self.regenerate(cx);
    }

    /// The current snippet text, if generation succeeded.
    pub fn text(&self) -> Option<&str> {
        self.snippet.as_deref().ok()
    }

    fn regenerate(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let (req, inh, vars, dir, target) = (
            self.request.clone(),
            self.inherited.clone(),
            self.vars.clone(),
            self.base_dir.clone(),
            self.target,
        );
        let job = runtime().spawn(async move {
            logic::snippet(
                &req,
                &inh,
                &vars,
                &dir,
                target,
                &logic::options(rigel_codegen::Indent::Spaces(4)),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.snippet = res;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.text() {
            cx.write_to_clipboard(ClipboardItem::new_string(t.to_owned()));
            self.note = Some("Copied".into());
            cx.notify();
        }
    }
}

impl Render for CodegenView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let langs = logic::all_targets().iter().map(|t| {
            let on = t.target == self.target;
            let target = t.target;
            div()
                .id(t.id)
                .h(s(26.))
                .px(s(10.))
                .flex()
                .items_center()
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.set_target(target, cx)))
                .child(t.label)
        });
        let body = match &self.snippet {
            Ok(text) => div()
                .text_size(s(font::S))
                .font_family(crate::theme::font::MONO)
                .text_color(p.c(p.text))
                .whitespace_nowrap()
                .children(
                    text.lines()
                        .map(|l| div().min_h(s(16.)).child(l.to_owned()))
                        .collect::<Vec<_>>(),
                ),
            Err(e) => div()
                .text_size(s(font::S))
                .text_color(p.c(p.err))
                .child(e.clone()),
        };
        div()
            .id("codegen")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(760.))
            .h(s(520.))
            .p(s(16.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Code snippet"),
                    )
                    .children(self.note.clone().map(|n| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.accent))
                            .child(n)
                    }))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("cg-copy")
                            .h(s(26.))
                            .px(s(10.))
                            .flex()
                            .items_center()
                            .rounded(s(6.))
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
                            .child("Copy"),
                    )
                    .child(
                        div()
                            .id("cg-close")
                            .h(s(26.))
                            .px(s(10.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CodegenEvent::Close)))
                            .child("Close"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(s(10.))
                    .child(
                        div()
                            .id("cg-langs")
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(s(190.))
                            .overflow_y_scroll()
                            .child(label("Language", p))
                            .children(langs),
                    )
                    .child(
                        div()
                            .id("cg-body")
                            .flex_1()
                            .min_w_0()
                            .p(s(10.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.bg))
                            .overflow_scroll()
                            .child(body),
                    ),
            )
    }
}
