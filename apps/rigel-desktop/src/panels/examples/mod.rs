//! Examples panel: list, view, rename and delete a request's saved examples.
//!
//! The host calls [`ExamplesView::set_examples`] when the active request
//! changes and applies [`ExamplesEvent::Changed`] to the request's draft.
//! [`host`] adds the "Save response as example" command to `AppView`.
#![allow(dead_code)] // Hosted by the lead after merge.

pub mod host;
pub mod logic;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::Example;

use crate::theme::{font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label};

/// Body text shown at most this long (the full body stays in the model).
const PREVIEW_CHARS: usize = 20_000;

/// What the panel tells its host.
pub enum ExamplesEvent {
    /// The list changed (rename or delete); store it on the request.
    Changed(Vec<Example>),
}

/// The examples panel entity.
pub struct ExamplesView {
    examples: Vec<Example>,
    selected: Option<usize>,
    rename: Entity<InputState>,
    /// Ignore the next input change (set while loading a name into the box).
    loading: bool,
    _sub: Subscription,
}

impl EventEmitter<ExamplesEvent> for ExamplesView {}

impl ExamplesView {
    /// Create an empty panel.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let rename = cx.new(|cx| InputState::new(window, cx).placeholder("Example name"));
        let sub = cx.subscribe(&rename, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && !std::mem::take(&mut this.loading) {
                let name = input.read(cx).value().to_string();
                if let Some(ix) = this.selected
                    && logic::rename(&mut this.examples, ix, &name)
                {
                    cx.emit(ExamplesEvent::Changed(this.examples.clone()));
                    cx.notify();
                }
            }
        });
        Self {
            examples: Vec::new(),
            selected: None,
            rename,
            loading: false,
            _sub: sub,
        }
    }

    /// Replace the listed examples (the request changed).
    pub fn set_examples(
        &mut self,
        examples: Vec<Example>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.examples = examples;
        let sel = self.selected.filter(|i| *i < self.examples.len());
        self.select(sel.or((!self.examples.is_empty()).then_some(0)), window, cx);
    }

    fn select(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = ix;
        if let Some(e) = ix.and_then(|i| self.examples.get(i)) {
            let name = e.name.clone();
            self.loading = true;
            self.rename
                .update(cx, |st, cx| st.set_value(name, window, cx));
        }
        cx.notify();
    }

    fn delete(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if logic::delete(&mut self.examples, ix).is_some() {
            cx.emit(ExamplesEvent::Changed(self.examples.clone()));
            let next = (!self.examples.is_empty()).then(|| ix.min(self.examples.len() - 1));
            self.select(next, window, cx);
        }
    }
}

impl Render for ExamplesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if self.examples.is_empty() {
            return empty_state(
                "No saved examples",
                "Send a request, then run \"Save response as example\" from the command palette.",
                p,
            )
            .into_any_element();
        }

        let mut list = div()
            .flex()
            .flex_col()
            .w(s(220.))
            .flex_none()
            .border_r_1()
            .border_color(p.c(p.border));
        for (ix, e) in self.examples.iter().enumerate() {
            let on = self.selected == Some(ix);
            list = list.child(
                div()
                    .id(("example-row", ix))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(28.))
                    .px(s(10.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.status(e.status)))
                            .child(e.status.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_color(p.c(p.text))
                            .child(e.name.clone()),
                    )
                    .child(
                        icon_btn(("example-del", ix), "Delete", "Delete example", p)
                            .on_click(cx.listener(move |this, _, w, cx| this.delete(ix, w, cx))),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| this.select(Some(ix), w, cx))),
            );
        }

        let detail = match self.selected.and_then(|i| self.examples.get(i)) {
            None => div().flex_1(),
            Some(e) => {
                let mut body: String = e.body.chars().take(PREVIEW_CHARS).collect();
                if e.body.chars().nth(PREVIEW_CHARS).is_some() {
                    body.push_str("\n… (truncated)");
                }
                let mut headers = div().flex().flex_col().gap(s(2.));
                for h in &e.headers {
                    headers = headers.child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("{}: {}", h.key, h.value)),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(8.))
                    .p(s(12.))
                    .overflow_hidden()
                    .child(label("Name", p))
                    .child(
                        div()
                            .rounded(s(radius::S))
                            .border_1()
                            .border_color(p.c(p.border))
                            .px(s(6.))
                            .child(Input::new(&self.rename).appearance(false).bordered(false)),
                    )
                    .child(label("Headers", p))
                    .child(headers)
                    .child(label("Body", p))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(body),
                    )
            }
        };

        div()
            .flex()
            .size_full()
            .bg(p.c(p.bg))
            .child(list)
            .child(detail)
            .into_any_element()
    }
}
