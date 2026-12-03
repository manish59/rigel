//! History panel: sent requests grouped by day, with search.
//!
//! The lead wires it: call [`HistoryView::set_history`] when the history
//! changes, and handle [`HistoryEvent`] (open a tab for `Reopen`, empty the
//! store for `Clear`).

pub mod model;

use gpui::prelude::*;
use gpui::{
    Context, Entity, EventEmitter, FontWeight, IntoElement, SharedString, Subscription,
    UniformListScrollHandle, Window, div, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_app_core::state::history::{History, HistoryEntry, Source};

use crate::theme::{font, pal, radius, s};
use crate::ui::{empty_state, icon_btn};

/// Emitted for the host to act on.
#[derive(Debug, Clone)]
pub enum HistoryEvent {
    /// Open this entry's request in a tab.
    Reopen(Box<HistoryEntry>),
    /// The user asked to clear all history.
    Clear,
}

enum Row {
    Day(SharedString),
    Item {
        id: u64,
        time: String,
        method: String,
        url: String,
        outcome: String,
        status: Option<u16>,
        source: &'static str,
    },
}

/// The history view entity.
pub struct HistoryView {
    history: History,
    rows: Vec<Row>,
    search: Entity<InputState>,
    query: String,
    scroll: UniformListScrollHandle,
    now_ms: u64,
    tz_offset_min: i32,
    _sub: Subscription,
}

impl EventEmitter<HistoryEvent> for HistoryView {}

impl HistoryView {
    /// Create an empty view. `tz_offset_min` is the local UTC offset in minutes.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search history (try method:post status:4xx)")
        });
        let sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                this.rebuild(cx);
            }
        });
        Self {
            history: History::new(1),
            rows: Vec::new(),
            search,
            query: String::new(),
            scroll: UniformListScrollHandle::new(),
            now_ms: 0,
            tz_offset_min,
            _sub: sub,
        }
    }

    /// Replace the shown history and the clock used for "Today".
    pub fn set_history(&mut self, history: History, now_ms: u64, cx: &mut Context<Self>) {
        self.history = history;
        self.now_ms = now_ms;
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let groups = model::grouped(&self.history, &self.query, self.now_ms, self.tz_offset_min);
        let mut rows = Vec::new();
        for g in groups {
            rows.push(Row::Day(g.label.into()));
            for e in g.entries {
                rows.push(Row::Item {
                    id: e.id,
                    time: model::clock(e.at_ms, self.tz_offset_min),
                    method: e.request.method.clone(),
                    url: e.url.clone(),
                    outcome: model::outcome(e),
                    status: e.response.as_ref().map(|r| r.status),
                    source: match e.source {
                        Source::User => "",
                        Source::Runner => "runner",
                        Source::Agent(_) => "agent",
                    },
                });
            }
        }
        self.rows = rows;
        cx.notify();
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let header = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(10.))
            .py(s(6.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(s(30.))
                    .px(s(8.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .cleanable(true),
                    ),
            )
            .child(
                icon_btn("history-clear", "Clear", "Clear all history", p)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HistoryEvent::Clear))),
            );

        let body = if self.rows.is_empty() {
            let (t, sub) = if self.history.is_empty() {
                ("No history yet", "Requests you send show up here.")
            } else {
                ("No matches", "Try fewer words or a different filter.")
            };
            empty_state(t, sub, p).into_any_element()
        } else {
            uniform_list(
                "history-rows",
                self.rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                    range
                        .filter_map(|ix| match this.rows.get(ix)? {
                            Row::Day(label) => Some(
                                div()
                                    .id(("history-day", ix))
                                    .flex()
                                    .items_center()
                                    .h(s(26.))
                                    .px(s(12.))
                                    .text_size(s(font::XS))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.c(p.faint))
                                    .bg(p.c(p.chrome))
                                    .child(label.clone().to_uppercase()),
                            ),
                            Row::Item {
                                id,
                                time,
                                method,
                                url,
                                outcome,
                                status,
                                source,
                            } => {
                                let id = *id;
                                let color = status.map(|c| p.status(c)).unwrap_or(p.err);
                                Some(
                                    div()
                                        .id(("history-item", ix))
                                        .flex()
                                        .items_center()
                                        .gap(s(8.))
                                        .h(s(28.))
                                        .px(s(12.))
                                        .cursor_pointer()
                                        .rounded(s(radius::S))
                                        .text_size(s(font::S))
                                        .hover(move |st| st.bg(p.c(p.raised)))
                                        .child(
                                            div()
                                                .w(s(40.))
                                                .flex_none()
                                                .text_color(p.c(p.faint))
                                                .child(time.clone()),
                                        )
                                        .child(
                                            div()
                                                .w(s(52.))
                                                .flex_none()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.c(p.method(method)))
                                                .child(method.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_color(p.c(p.text))
                                                .child(url.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(p.c(color))
                                                .child(outcome.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(s(44.))
                                                .text_color(p.c(p.faint))
                                                .child(*source),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(e) = this.history.get(id) {
                                                cx.emit(HistoryEvent::Reopen(Box::new(e.clone())));
                                            }
                                        })),
                                )
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1()
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(header)
            .child(body)
    }
}
