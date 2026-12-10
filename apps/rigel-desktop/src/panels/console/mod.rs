//! Console panel: script `console.*` lines plus request/response lines, and the Errors
//! tab: the app-wide error log ([`crate::widgets::errors`]) with full cause chains.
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

use crate::panels::response::viewer::Viewer;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, segmented};
use crate::widgets::errors::{self, ErrorLog};
use model::{Console, Level};

/// Which tab the console shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// Script and request lines.
    Lines,
    /// The error log.
    Errors,
}

/// The console view entity.
pub struct ConsoleView {
    console: Console,
    shown: Vec<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    follow: bool,
    tab: Tab,
    /// Selected error-log entry and its selectable text.
    detail: Option<(u64, Entity<Viewer>)>,
    _subs: [Subscription; 2],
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
        cx.default_global::<ErrorLog>();
        let log_sub = cx.observe_global::<ErrorLog>(|this: &mut Self, cx| this.on_log(cx));
        Self {
            console: Console::new(),
            shown: Vec::new(),
            search,
            scroll: UniformListScrollHandle::new(),
            follow: true,
            tab: Tab::Lines,
            detail: None,
            _subs: [sub, log_sub],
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

    /// The error log changed: follow a "Details" request, drop a cleared selection.
    fn on_log(&mut self, cx: &mut Context<Self>) {
        // Take the focus only when set: a write notifies observers again.
        let focus = cx.global::<ErrorLog>().focus;
        if let Some(id) = focus {
            cx.global_mut::<ErrorLog>().focus = None;
            self.tab = Tab::Errors;
            self.select(id, cx);
        } else if let Some((id, _)) = &self.detail
            && cx.global::<ErrorLog>().get(*id).is_none()
        {
            self.detail = None;
        }
        cx.notify();
    }

    /// Show error-log entry `id` in the detail pane.
    pub fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        let tz = crate::panels::host::tz_offset_min();
        let Some(text) = cx.global::<ErrorLog>().get(id).map(|e| e.full_text(tz)) else {
            return;
        };
        let doc = crate::json::Doc::raw(text.into_bytes());
        let viewer = cx.new(|cx| Viewer::new(doc, cx));
        self.detail = Some((id, viewer));
        cx.notify();
    }

    /// The tab shown.
    #[allow(dead_code)] // read by tests and QA hooks
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Switch tabs.
    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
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

    /// Log a transport error (also recorded in the error log, with the request it
    /// belongs to when one was logged just before).
    pub fn log_error(&mut self, msg: &str, cx: &mut Context<Self>) {
        let context = self.console.last_request().unwrap_or_default();
        self.console.push_error(msg);
        errors::record(cx, errors::Source::Send, msg, &context);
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

    fn tabs(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let n = cx.global::<ErrorLog>().len();
        let errors_label = if n > 0 {
            format!("Errors ({n})")
        } else {
            "Errors".to_owned()
        };
        let this = cx.entity().downgrade();
        segmented(
            "console-tabs",
            &["Console", &errors_label],
            usize::from(self.tab == Tab::Errors),
            p,
            move |i, _, cx| {
                this.update(cx, |t, cx| {
                    t.set_tab(if i == 1 { Tab::Errors } else { Tab::Lines }, cx)
                })
                .ok();
            },
        )
    }

    fn lines_view(&mut self, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tabs = self.tabs(p, cx);
        let chips = Level::ALL.iter().map(|&l| {
            let on = self.console.is_shown(l);
            crate::qa::idiv(("console-level", l as usize))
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
            .child(tabs)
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
                            let text = format!("{}: {}", e.level.name(), e.text);
                            Some(
                                div()
                                    .id(("console-line", ix))
                                    .group("console-line")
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
                                    .child(div().flex_1().min_w_0().child(e.text.clone()))
                                    .child(
                                        div()
                                            .flex_none()
                                            .invisible()
                                            .group_hover("console-line", |st| st.visible())
                                            .child(errors::copy_btn(
                                                ("console-line-copy", ix),
                                                text,
                                                p,
                                            )),
                                    ),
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
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn errors_view(&mut self, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tz = crate::panels::host::tz_offset_min();
        let now = errors_now_ms();
        let header = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(10.))
            .py(s(6.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(self.tabs(p, cx))
            .child(div().flex_1())
            .child(
                icon_btn("errors-copy-all", "@copy Copy all", "Copy every error", p).on_click(
                    cx.listener(move |_, _, _, cx| {
                        let all = cx.global::<ErrorLog>().all_text(tz);
                        cx.write_to_clipboard(ClipboardItem::new_string(all));
                    }),
                ),
            )
            .child(
                icon_btn("errors-clear", "Clear", "Clear the error log", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.detail = None;
                        cx.global_mut::<ErrorLog>().clear();
                        cx.notify();
                    },
                )),
            );
        let log = cx.global::<ErrorLog>();
        if log.is_empty() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .child(header)
                .child(empty_state(
                    "No errors",
                    "Every failure (send, script, run, load, database, connection, import, \
                     update) is listed here with its full cause chain.",
                    p,
                ))
                .into_any_element();
        }
        let selected = self.detail.as_ref().map(|(id, _)| *id);
        let mut list = div()
            .id("errors-list")
            .flex()
            .flex_col()
            .w(s(320.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(p.c(p.border));
        for e in log.entries().rev() {
            let id = e.id;
            let on = selected == Some(id);
            let full = e.full_text(tz);
            list = list.child(
                crate::qa::idiv(("errors-entry", id as usize))
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .px(s(10.))
                    .py(s(6.))
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(crate::panels::runs::model::fmt_when(e.at_ms, now, tz))
                            .child(e.source.name())
                            .child(div().flex_1())
                            .child(errors::copy_btn(
                                ("errors-entry-copy", id as usize),
                                full,
                                p,
                            )),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .line_clamp(2)
                            .child(e.summary().to_owned()),
                    )
                    .children((!e.context.is_empty()).then(|| {
                        div()
                            .truncate()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.muted))
                            .child(e.context.clone())
                    })),
            );
        }
        let detail = match &self.detail {
            Some((_, v)) => v.clone().into_any_element(),
            None => empty_state("Pick an error", "Its full text shows here.", p).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .child(div().flex_1().min_w_0().h_full().child(detail)),
            )
            .into_any_element()
    }
}

fn errors_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Render for ConsoleView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body = match self.tab {
            Tab::Lines => self.lines_view(p, cx),
            Tab::Errors => self.errors_view(p, cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn send_errors_land_in_the_log_and_details_open_them(cx: &mut gpui::TestAppContext) {
        let (view, cx) = crate::e2e_tests::open_view(cx, ConsoleView::new);
        view.update(cx, |v, cx| {
            v.log_request("GET", "https://api.test/users", cx);
            v.log_error("connect failed\nCaused by: connection refused", cx);
        });
        cx.run_until_parked();
        let (id, text) = cx.update(|_, cx| {
            let log = cx.global::<ErrorLog>();
            let e = log.entries().last().cloned().unwrap();
            (e.id, e.full_text(0))
        });
        assert!(
            text.contains("send error · GET https://api.test/users"),
            "{text}"
        );
        assert!(
            text.contains("connect failed\ncaused by: connection refused"),
            "{text}"
        );
        // A "Details" link sets the focus; the console switches to the entry.
        cx.update(|_, cx| {
            let log = cx.global_mut::<ErrorLog>();
            log.focus = Some(id);
            log.rev += 1;
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            assert_eq!(v.tab(), Tab::Errors);
            assert_eq!(v.detail.as_ref().map(|d| d.0), Some(id));
        });
    }
}
