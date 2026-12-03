//! Console panel: script `console.*` lines plus request/response lines.
//!
//! The lead wires it after merge: call [`ConsoleView::set_script_lines`] with
//! `&resp.console` (C1) and the `push_*` helpers around a send.

pub mod model;

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, FontWeight, IntoElement, Subscription, UniformListScrollHandle,
    Window, div, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_script::ConsoleLine;

use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn};
use model::{Console, Level};

/// The console view entity.
pub struct ConsoleView {
    console: Console,
    shown: Vec<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    follow: bool,
    _sub: Subscription,
}

impl ConsoleView {
    /// Create an empty console.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search console"));
        let sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.console.search = input.read(cx).value().to_string();
                this.refresh(cx);
            }
        });
        Self {
            console: Console::new(),
            shown: Vec::new(),
            search,
            scroll: UniformListScrollHandle::new(),
            follow: true,
            _sub: sub,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.shown = self.console.visible_indices();
        if self.follow && !self.shown.is_empty() {
            self.scroll
                .scroll_to_item(self.shown.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    /// Replace the buffer with the script console of the latest send (C1).
    #[allow(dead_code)] // replaces the whole buffer; the app appends instead
    pub fn set_script_lines(&mut self, lines: &[ConsoleLine], cx: &mut Context<Self>) {
        self.console.set_script_lines(lines);
        self.refresh(cx);
    }

    /// Append script lines without clearing.
    pub fn append_script_lines(&mut self, lines: &[ConsoleLine], cx: &mut Context<Self>) {
        self.console.push_script(lines);
        self.refresh(cx);
    }

    /// Log a request about to be sent.
    pub fn log_request(&mut self, method: &str, url: &str, cx: &mut Context<Self>) {
        self.console.push_request(method, url);
        self.refresh(cx);
    }

    /// Log a received response.
    pub fn log_response(
        &mut self,
        status: u16,
        status_text: &str,
        time_ms: u64,
        size: u64,
        cx: &mut Context<Self>,
    ) {
        self.console
            .push_response(status, status_text, time_ms, size);
        self.refresh(cx);
    }

    /// Log a transport error.
    pub fn log_error(&mut self, msg: &str, cx: &mut Context<Self>) {
        self.console.push_error(msg);
        self.refresh(cx);
    }

    /// Remove every line.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.console.clear();
        self.refresh(cx);
    }

    /// Copy the visible lines to the clipboard.
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.console.copy_text()));
    }

    fn color(p: Palette, l: Level) -> u32 {
        match l {
            Level::Net => p.muted,
            Level::Debug => p.faint,
            Level::Log => p.text,
            Level::Info => p.info,
            Level::Warn => p.warn,
            Level::Error => p.err,
        }
    }
}

impl Render for ConsoleView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let chips = Level::ALL.iter().map(|&l| {
            let on = self.console.is_shown(l);
            div()
                .id(("console-level", l as usize))
                .px(s(7.))
                .py(s(2.))
                .rounded(s(radius::S))
                .cursor_pointer()
                .text_size(s(font::XS))
                .border_1()
                .border_color(p.c(if on { Self::color(p, l) } else { p.border }))
                .text_color(p.c(if on { Self::color(p, l) } else { p.faint }))
                .child(l.name())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.console.toggle(l);
                    this.refresh(cx);
                }))
        });

        let header = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(10.))
            .py(s(6.))
            .border_b_1()
            .border_color(p.c(p.border))
            .flex_wrap()
            .children(chips)
            .child(
                div()
                    .flex_1()
                    .min_w(s(160.))
                    .h(s(28.))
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
                icon_btn("console-copy", "Copy", "Copy visible lines", p)
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
            .child(
                icon_btn("console-clear", "Clear", "Clear the console", p)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            );

        let body = if self.shown.is_empty() {
            let (t, sub) = if self.console.is_empty() {
                (
                    "Console is empty",
                    "Script logs and request lines show up here.",
                )
            } else {
                (
                    "No matching lines",
                    "Change the level filters or the search.",
                )
            };
            empty_state(t, sub, p).into_any_element()
        } else {
            uniform_list(
                "console-lines",
                self.shown.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _w, _cx| {
                    range
                        .filter_map(|ix| {
                            let e = this.console.entry(*this.shown.get(ix)?)?;
                            Some(
                                div()
                                    .flex()
                                    .gap(s(8.))
                                    .px(s(12.))
                                    .h(s(20.))
                                    .items_center()
                                    .font_family(font::MONO)
                                    .text_size(s(font::S))
                                    .text_color(p.c(Self::color(p, e.level)))
                                    .child(
                                        div()
                                            .w(s(40.))
                                            .flex_none()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.c(p.faint))
                                            .child(e.level.name()),
                                    )
                                    .child(div().flex_1().min_w_0().child(e.text.clone())),
                            )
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
