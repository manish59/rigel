//! Capture inbox: a local mail, webhook and SMS catcher for end-to-end tests.
//!
//! Starts `rigel-capture` (SMTP plus HTTP, loopback only) on the configured
//! ports, lists what the app under test sends out, and shows one message at a
//! time as inert text: HTML is converted to plain text, never rendered, and
//! links are listed (click to copy), never opened. The servers run on the
//! shared tokio runtime; this view only reads the store.

pub mod model;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_capture::{Capture, CaptureOptions, CaptureStore, Channel, Filter, Item};
use tokio::sync::broadcast::error::RecvError;

use crate::exec::runtime;
use crate::panels::history::model::clock;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label};

/// The inbox view entity. It outlives the window so the servers keep running.
pub struct InboxView {
    capture: Option<Capture>,
    store: Option<Arc<CaptureStore>>,
    items: Vec<Arc<Item>>,
    selected: Option<u64>,
    channel: Option<Channel>,
    query: String,
    status: Option<String>,
    starting: bool,
    tz_offset_min: i32,
    search: Entity<InputState>,
    smtp_port: Entity<InputState>,
    http_port: Entity<InputState>,
    _sub: Subscription,
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

impl InboxView {
    /// Create a stopped inbox. `tz_offset_min` is the local UTC offset.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search messages"));
        let sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let smtp_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SMTP")
                .default_value(rigel_capture::DEFAULT_SMTP.port().to_string())
        });
        let http_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("HTTP")
                .default_value(rigel_capture::DEFAULT_HTTP.port().to_string())
        });
        Self {
            capture: None,
            store: None,
            items: Vec::new(),
            selected: None,
            channel: None,
            query: String::new(),
            status: None,
            starting: false,
            tz_offset_min,
            search,
            smtp_port,
            http_port,
            _sub: sub,
        }
    }

    /// True while the servers are up.
    pub fn running(&self) -> bool {
        self.capture.is_some()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.items = self
            .store
            .as_ref()
            .map(|s| s.list(&Filter::default()))
            .unwrap_or_default();
        if self
            .selected
            .is_some_and(|id| !self.items.iter().any(|i| i.id == id))
        {
            self.selected = None;
        }
        cx.notify();
    }

    /// Start the servers on the configured loopback ports.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.capture.is_some() || self.starting {
            return;
        }
        let ports = model::parse_port(self.smtp_port.read(cx).value().as_ref()).and_then(|a| {
            Ok((
                a,
                model::parse_port(self.http_port.read(cx).value().as_ref())?,
            ))
        });
        let (smtp, http) = match ports {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        let opts = CaptureOptions {
            smtp: Some(loopback(smtp)),
            http: Some(loopback(http)),
            allow_remote: false,
            ..CaptureOptions::default()
        };
        self.starting = true;
        self.status = Some("Starting…".into());
        let job = runtime().spawn(Capture::start(opts));
        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r.map_err(|e| format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            this.update(cx, |this, cx| {
                this.starting = false;
                match res {
                    Ok(cap) => {
                        let store = cap.store.clone();
                        let mut rx = store.subscribe();
                        this.status = Some(format!(
                            "Listening: SMTP {}  HTTP {}",
                            cap.smtp_addr.map(|a| a.to_string()).unwrap_or_default(),
                            cap.http_addr.map(|a| a.to_string()).unwrap_or_default()
                        ));
                        this.store = Some(store);
                        this.capture = Some(cap);
                        this.refresh(cx);
                        // Ends when the store (and its sender) is dropped.
                        cx.spawn(async move |this, cx| {
                            while matches!(rx.recv().await, Ok(_) | Err(RecvError::Lagged(_))) {
                                if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    Err(e) => this.status = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Stop the servers; received messages stay listed.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.capture.take().is_some() {
            self.status = Some("Stopped".into());
            cx.notify();
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.store {
            s.clear(&Filter::default());
        }
        self.selected = None;
        self.refresh(cx);
    }

    fn chips(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = div().flex().items_center().gap(s(4.));
        for (ix, (name, ch)) in [
            ("All", None),
            ("Mail", Some(Channel::Mail)),
            ("Webhooks", Some(Channel::Webhook)),
            ("SMS", Some(Channel::Sms)),
        ]
        .into_iter()
        .enumerate()
        {
            let on = self.channel == ch;
            row = row.child(
                div()
                    .id(("inbox-chip", ix))
                    .px(s(8.))
                    .h(s(22.))
                    .flex()
                    .items_center()
                    .rounded(s(11.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(if on { p.c(p.accent) } else { p.c(p.muted) })
                    .when(on, |d| d.bg(p.c(p.accent).opacity(0.15)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.channel = ch;
                        cx.notify();
                    }))
                    .child(name),
            );
        }
        row
    }

    fn port_box(&self, which: &str, input: &Entity<InputState>, p: Palette) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(s(4.))
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(which.to_owned()),
            )
            .child(
                div()
                    .w(s(84.))
                    .h(s(28.))
                    .flex_none()
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .px(s(4.))
                    .child(Input::new(input).appearance(false).bordered(false)),
            )
    }

    fn detail(&self, item: &Item, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div()
            .id("inbox-detail")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(s(8.))
            .p(s(14.))
            .overflow_y_scroll();
        for (k, v) in model::detail_fields(item) {
            col = col.child(
                div()
                    .flex()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .w(s(72.))
                            .flex_none()
                            .text_color(p.c(p.faint))
                            .child(k),
                    )
                    .child(div().flex_1().min_w_0().text_color(p.c(p.text)).child(v)),
            );
        }
        let links = model::links(item);
        if !links.is_empty() {
            col = col.child(label("Links (click to copy, never opened)", p));
            for (ix, l) in links.iter().enumerate() {
                let l2 = l.clone();
                col = col.child(
                    div()
                        .id(("inbox-link", ix))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(p.accent))
                        .hover(move |st| st.text_color(p.c(p.accent_hi)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(l2.clone()));
                            this.status = Some("Link copied".into());
                            cx.notify();
                        }))
                        .child(l.clone()),
                );
            }
        }
        let body = model::body_text(item);
        col = col.child(label("Body", p)).child(
            div()
                .text_size(s(font::S))
                .font_family("Menlo")
                .text_color(p.c(p.text))
                .child(if body.is_empty() {
                    "(empty)".to_owned()
                } else {
                    body
                }),
        );
        let headers = model::headers(item);
        if !headers.is_empty() {
            col = col.child(label("Headers", p));
            for (k, v) in headers {
                col = col.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!("{k}: {v}")),
                );
            }
        }
        col.into_any_element()
    }
}

impl Render for InboxView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let running = self.running();
        let toggle = if running {
            icon_btn("inbox-stop", "Stop", "Stop the capture servers", p)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            icon_btn("inbox-start", "Start", "Start the capture servers", p)
                .text_color(p.c(p.accent))
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let top = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .px(s(12.))
            .h(s(44.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(toggle)
            .child(self.port_box("SMTP", &self.smtp_port, p))
            .child(self.port_box("HTTP", &self.http_port, p))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(s(font::S))
                    .text_color(if running { p.c(p.ok) } else { p.c(p.muted) })
                    .child(self.status.clone().unwrap_or_else(|| "Not running".into())),
            )
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("loopback only"),
            );
        let filters = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .px(s(12.))
            .h(s(44.))
            .flex_none()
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
            .child(self.chips(p, cx))
            .child(
                icon_btn("inbox-clear", "Clear", "Delete every captured message", p)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            );

        let rows = model::select(&self.items, self.channel, &self.query);
        let list: gpui::AnyElement = if rows.is_empty() {
            let (t, sub) = if self.items.is_empty() {
                (
                    "Nothing captured yet",
                    "Point the app under test at the SMTP and HTTP addresses above. \
                     Mail, webhooks and SMS appear here as they arrive.",
                )
            } else {
                ("No matches", "Try other words or the All filter.")
            };
            empty_state(t, sub, p).into_any_element()
        } else {
            let mut col = div()
                .id("inbox-list")
                .flex()
                .flex_col()
                .w(s(360.))
                .flex_none()
                .overflow_y_scroll()
                .border_r_1()
                .border_color(p.c(p.border));
            for (ix, item) in rows.iter().enumerate() {
                let id = item.id;
                let on = self.selected == Some(id);
                let (title, sub) = model::summary(item);
                col = col.child(
                    div()
                        .id(("inbox-row", ix))
                        .flex()
                        .flex_col()
                        .gap(s(2.))
                        .px(s(12.))
                        .py(s(6.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.c(p.raised)))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(id);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .text_size(s(font::XS))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.c(p.violet))
                                        .child(model::tag(item.channel())),
                                )
                                .child(
                                    div()
                                        .text_color(p.c(p.faint))
                                        .child(clock(item.received_ms, self.tz_offset_min)),
                                ),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_size(s(font::M))
                                .text_color(p.c(p.text))
                                .child(title),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(sub),
                        ),
                );
            }
            let detail = match self
                .selected
                .and_then(|id| self.items.iter().find(|i| i.id == id))
            {
                Some(item) => self.detail(item, p, cx),
                None => {
                    empty_state("Pick a message", "Select one on the left.", p).into_any_element()
                }
            };
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(col)
                .child(detail)
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(top)
            .child(filters)
            .child(div().flex().flex_1().min_h_0().child(list))
    }
}
