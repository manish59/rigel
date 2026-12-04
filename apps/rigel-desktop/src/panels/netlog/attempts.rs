//! Per-request attempt history: every send of a request is kept in the
//! network log under the request's key; the response area shows an
//! "Attempts" control listing them, and picking one opens the Network log
//! on that attempt (request as sent, response, Restore, Compare, cURL,
//! Report). Also the app-side handling of the Network log window's events.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, Window, div};
use rigel_engine::netlog::Exchange;
use rigel_engine::netlog::mask::{Masker, STARS};

use super::service::netlog;
use super::{NetLogEvent, NetLogView, model};
use crate::app::AppView;
use crate::model::human_size;
use crate::panels::compare::{ComparePanel, Snapshot};
use crate::panels::host::Tool;
use crate::panels::response::timeline::fmt_ms;
use crate::theme::{font, pal, radius, s};

/// Most attempts listed in the dropdown (the per-request cap).
const LIST_MAX: usize = 100;

impl AppView {
    /// Open the Network log window; with `key`, on that request's attempts.
    pub fn open_netlog(
        &mut self,
        key: Option<String>,
        label: Option<String>,
        select: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tool(cx);
        self.tools.attempts_open = false;
        let view = match self.tools.netlog.clone() {
            Some(v) => v,
            None => {
                let v = cx.new(|cx| NetLogView::new(window, cx));
                self.tools.netlog_sub = Some(cx.subscribe_in(
                    &v,
                    window,
                    |this: &mut Self, _, ev: &NetLogEvent, window, cx| {
                        this.on_netlog_event(ev, window, cx)
                    },
                ));
                self.tools.netlog = Some(v.clone());
                v
            }
        };
        view.update(cx, |v, cx| v.focus_key(key, label, select, cx));
        self.tools.open = Some(Tool::NetLog);
        cx.notify();
    }

    fn on_netlog_event(&mut self, ev: &NetLogEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            NetLogEvent::Toast(m) => self.toast(m.clone(), cx),
            NetLogEvent::Report(text) => {
                self.close_tool(cx);
                self.report.pending_exchange = Some(text.clone());
                self.open_report(rigel_diag::issue::Kind::Bug, false, window, cx);
            }
            NetLogEvent::Restore { key, request } => {
                self.close_tool(cx);
                self.restore_request(key.as_deref(), (**request).clone(), window, cx);
            }
            NetLogEvent::Compare(a, b) => {
                self.close_tool(cx);
                let (a, b) = (a.clone(), b.clone());
                let weak = cx.entity().downgrade();
                let job = crate::exec::runtime()
                    .spawn_blocking(move || (snapshot(&a, "Earlier"), snapshot(&b, "Later")));
                cx.spawn(async move |this, cx| {
                    if let Ok((a, b)) = job.await {
                        this.update(cx, |this, cx| {
                            this.compare_panel =
                                Some(cx.new(|cx| ComparePanel::with_pair(weak, a, b, cx)));
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }
    }

    /// Load `request` into the tab of `key` (or a new tab) as an unsaved change.
    fn restore_request(
        &mut self,
        key: Option<&str>,
        request: rigel_model::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = key.and_then(|k| {
            (0..self.tabs.len()).find(|&i| self.request_key(i).as_deref() == Some(k))
        });
        let ix = match ix {
            Some(ix) => {
                let t = &mut self.tabs[ix];
                t.method = request.method.clone();
                t.pending = Some(request);
                t.live = None;
                t.dirty = true;
                ix
            }
            None => {
                let ix = self.tabs.len();
                self.open_new_tab(request);
                if let Some(t) = self.tabs.get_mut(ix) {
                    t.dirty = true;
                }
                ix
            }
        };
        self.activate(ix, window, cx);
        self.toast("Restored the attempt's request (unsaved)", cx);
    }

    /// The response pane with the active request's "Attempts" strip on top
    /// (only once the request has been sent at least once).
    pub(crate) fn with_attempts(
        &mut self,
        inner: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(key) = self.request_key(self.active) else {
            return inner;
        };
        let attempts = netlog().with(|s| s.attempts(&key));
        if attempts.is_empty() {
            return inner;
        }
        let p = pal(cx);
        let n = attempts.len();
        let open = self.tools.attempts_open;
        let label = self.tabs.get(self.active).map(|t| t.title.clone());
        let tz = crate::panels::host::tz_offset_min();
        let latest = &attempts[0].ex;
        let strip = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(28.))
            .px(s(12.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .child(crate::ui::icon("history", 13.0, p.c(p.muted)))
            .child(
                div()
                    .id("attempts-toggle")
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .px(s(6.))
                    .h(s(22.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .hover(move |d| d.bg(p.c(p.raised)))
                    .tooltip(crate::ui::tip("Earlier sends of this request"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tools.attempts_open = !this.tools.attempts_open;
                        cx.notify();
                    }))
                    .child(crate::ui::icon(
                        if open { "chevron-up" } else { "chevron-down" },
                        12.0,
                        p.c(p.muted),
                    ))
                    .child(
                        div()
                            .text_color(p.c(p.text))
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Attempt {n} of {n}")),
                    ),
            )
            .child(
                div()
                    .text_color(p.c(p.faint))
                    .child(format!("last at {}", model::clock(latest.started_ms, tz))),
            )
            .child(div().flex_1())
            .child({
                let key = key.clone();
                let label = label.clone();
                div()
                    .id("attempts-open-log")
                    .cursor_pointer()
                    .text_color(p.c(p.accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_netlog(Some(key.clone()), label.clone(), None, window, cx)
                    }))
                    .child("Open in Network log")
            });
        let list = open.then(|| {
            let rows = attempts.iter().take(LIST_MAX).enumerate().map(|(i, e)| {
                let ex = &e.ex;
                let id = ex.id;
                let (status, color) = match ex.status() {
                    Some(s) => (s.to_string(), p.status(s)),
                    None => ("ERR".to_owned(), p.err),
                };
                let key = key.clone();
                let label = label.clone();
                div()
                    .id(("attempt", i))
                    .flex()
                    .items_center()
                    .gap(s(12.))
                    .h(s(26.))
                    .px(s(12.))
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .cursor_pointer()
                    .hover(move |d| d.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_netlog(Some(key.clone()), label.clone(), Some(id), window, cx)
                    }))
                    .child(
                        div()
                            .w(s(28.))
                            .text_color(p.c(p.faint))
                            .child(format!("#{}", n - i)),
                    )
                    .child(
                        div()
                            .w(s(92.))
                            .text_color(p.c(p.muted))
                            .child(model::clock(ex.started_ms, tz)),
                    )
                    .child(div().w(s(40.)).text_color(p.c(color)).child(status))
                    .child(
                        div()
                            .w(s(70.))
                            .text_color(p.c(p.muted))
                            .child(fmt_ms(ex.timings.total)),
                    )
                    .child(
                        div()
                            .w(s(70.))
                            .text_color(p.c(p.muted))
                            .child(human_size(ex.response_size())),
                    )
                    .when(e.changed, |d| {
                        d.child(
                            div()
                                .px(s(5.))
                                .rounded(s(6.))
                                .bg(p.c(p.warn).opacity(0.15))
                                .text_size(s(font::XS))
                                .text_color(p.c(p.warn))
                                .child("request changed"),
                        )
                    })
            });
            div()
                .id("attempts-list")
                .flex_none()
                .max_h(s(240.))
                .overflow_y_scroll()
                .border_b_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .children(rows)
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(strip)
            .children(list)
            .child(div().flex_1().min_h_0().child(inner))
            .into_any_element()
    }
}

/// A compare snapshot of a logged attempt (always masked).
fn snapshot(ex: &Exchange, side: &str) -> Snapshot {
    let masker = Masker::new(&ex.secrets, STARS);
    let masked = masker.exchange(ex);
    let tz = crate::panels::host::tz_offset_min();
    Snapshot {
        label: format!(
            "{side} attempt · {} · {}",
            model::clock(ex.started_ms, tz),
            ex.status().map_or("failed".to_owned(), |s| s.to_string())
        ),
        request: model::wire_request(&masked, None),
        resp: model::resp_of(&masked).map(|r| r as Arc<_>),
    }
}
