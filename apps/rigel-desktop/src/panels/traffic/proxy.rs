//! Proxy and interceptor window: a loopback forward proxy that records what the
//! app under test sends out. Set the app's `HTTP_PROXY` to the address shown,
//! then list, inspect and save any exchange as a request. Per-host rules pass,
//! block, delay or answer a host.
//!
//! Plain HTTP is recorded in full. HTTPS arrives as an encrypted `CONNECT`
//! tunnel: host, port and byte counts only (there is no interception
//! certificate, by design).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, ClipboardItem, Context, Entity, EventEmitter, IntoElement, Subscription, Window, div,
};
use gpui_component::input::{InputEvent, InputState};
use rigel_capture::proxy::{Entry, Kind};
use rigel_capture::{HostAction, HostRule, Proxy};
use rigel_model::{Body, KeyValue, Request};
use tokio::sync::broadcast::error::RecvError;

use super::{bytes, field, field_flex, kv, mono, section, td, th, thead};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, empty_state_i, icon, method_label, tab, vscroll};

/// Rows shown in the traffic table.
const SHOWN: usize = 300;

/// Events the host listens for.
pub enum ProxyEvent {
    /// Open this request in a new tab.
    SaveRequest(Box<Request>),
}

impl EventEmitter<ProxyEvent> for ProxyView {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Traffic,
    Rules,
}

/// The proxy view; it outlives the window so the proxy keeps running.
pub struct ProxyView {
    proxy: Option<Proxy>,
    starting: bool,
    entries: Vec<Entry>,
    selected: Option<u64>,
    tab: Tab,
    rules: Vec<HostRule>,
    rule_kind: usize,
    port: Entity<InputState>,
    search: Entity<InputState>,
    rule_host: Entity<InputState>,
    rule_arg: Entity<InputState>,
    rule_body: Entity<InputState>,
    status: Option<String>,
    /// Bound port to show in the PORT field at the next render (the field
    /// needs a window to change).
    pending_port: Option<u16>,
    tz_offset_min: i32,
    _subs: Vec<Subscription>,
}

/// The port the PORT field should switch to once the proxy is bound: the real
/// one when the field asked for an automatic port (0) or says something else.
pub fn port_to_show(field: &str, bound: u16) -> Option<u16> {
    (field.trim().parse::<u16>().ok() != Some(bound)).then_some(bound)
}

/// Turn a recorded exchange into a request (hop-by-hop headers dropped).
pub fn entry_to_request(e: &Entry) -> Request {
    let (base, query) = e.url.split_once('?').unwrap_or((e.url.as_str(), ""));
    let path = base
        .split_once("://")
        .map_or(base, |(_, r)| r.find('/').map_or("/", |i| &r[i..]));
    let mut req = Request::new(format!("{} {}", e.method, path), &e.method, base);
    req.params = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            KeyValue::new(k, v)
        })
        .collect();
    let mut content_type = None;
    for (k, v) in &e.req_headers {
        let l = k.to_ascii_lowercase();
        if matches!(
            l.as_str(),
            "host" | "content-length" | "connection" | "keep-alive" | "transfer-encoding"
        ) || l.starts_with("proxy-")
        {
            continue;
        }
        if l == "content-type" {
            content_type = Some(v.clone());
        }
        req.headers.push(KeyValue::new(k, v));
    }
    if !e.req_body.is_empty() {
        let is_json = content_type
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().contains("json"));
        req.body = if is_json {
            Body::Json {
                text: e.req_body.clone(),
            }
        } else {
            Body::Raw {
                text: e.req_body.clone(),
                content_type,
            }
        };
    }
    req
}

impl ProxyView {
    /// Create a stopped proxy view. `tz_offset_min` is the local UTC offset.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Port")
                .default_value("8888")
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by host or URL"));
        let rule_host = cx.new(|cx| {
            InputState::new(window, cx).placeholder("api.example.com  or  *.example.com")
        });
        let rule_arg = cx.new(|cx| InputState::new(window, cx).placeholder("status"));
        let rule_body = cx.new(|cx| InputState::new(window, cx).placeholder("response body"));
        let subs = [&port, &search, &rule_host, &rule_arg, &rule_body]
            .into_iter()
            .map(|i| {
                cx.subscribe(i, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            proxy: None,
            starting: false,
            entries: Vec::new(),
            selected: None,
            tab: Tab::Traffic,
            rules: Vec::new(),
            rule_kind: 1,
            port,
            search,
            rule_host,
            rule_arg,
            rule_body,
            status: None,
            pending_port: None,
            tz_offset_min,
            _subs: subs,
        }
    }

    /// Screenshot runs: start on a free port with a block rule for `localhost`.
    pub(super) fn demo_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_port(0, window, cx);
        self.rules.push(HostRule {
            host: "localhost".into(),
            action: HostAction::Block(403),
        });
        self.start(cx);
    }

    /// Fill the port field.
    pub fn set_port(&mut self, port: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.port
            .update(cx, |i, cx| i.set_value(port.to_string(), window, cx));
    }

    /// Fill the rule form: kind index (0 pass, 1 block, 2 delay, 3 respond), host and argument.
    pub fn set_rule_form(
        &mut self,
        kind: usize,
        host: &str,
        arg: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_rule_kind(kind, window, cx);
        self.rule_host
            .update(cx, |i, cx| i.set_value(host.to_owned(), window, cx));
        self.rule_arg
            .update(cx, |i, cx| i.set_value(arg.to_owned(), window, cx));
    }

    /// True while the proxy is listening.
    pub fn running(&self) -> bool {
        self.proxy.is_some()
    }

    /// Text of the PORT field.
    pub fn port_text(&self, cx: &App) -> String {
        self.port.read(cx).value().to_string()
    }

    /// The proxy address while running.
    pub fn addr(&self) -> Option<SocketAddr> {
        self.proxy.as_ref().map(|p| p.addr)
    }

    /// Recorded exchanges, oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Host rules in effect.
    pub fn rules(&self) -> &[HostRule] {
        &self.rules
    }

    /// Last status line.
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Select an exchange (by id) for the detail pane.
    pub fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        cx.notify();
    }

    /// Start listening on the port in the field.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.proxy.is_some() || self.starting {
            return;
        }
        let port = match super::parse_port(self.port.read(cx).value().as_ref()) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let job = runtime().spawn(Proxy::start(addr, self.rules.clone(), false));
        self.starting = true;
        self.status = Some("Starting…".into());
        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r.map_err(|e| format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            this.update(cx, |this, cx| {
                this.starting = false;
                match res {
                    Ok(proxy) => {
                        let mut rx = proxy.state.subscribe();
                        this.status = Some(format!("Listening on {}", proxy.addr));
                        this.pending_port =
                            port_to_show(this.port.read(cx).value().as_ref(), proxy.addr.port());
                        this.proxy = Some(proxy);
                        this.refresh(cx);
                        // Ends when the proxy (and its sender) is dropped.
                        cx.spawn(async move |this, cx| {
                            while matches!(rx.recv().await, Ok(_) | Err(RecvError::Lagged(_))) {
                                if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    Err(e) => this.status = Some(format!("Cannot start: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Stop listening; the recorded traffic stays listed.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.proxy.take().is_some() {
            self.status = Some("Stopped".into());
            cx.notify();
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.proxy {
            self.entries = p.state.entries();
        }
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.proxy {
            p.state.clear();
        }
        self.entries.clear();
        self.selected = None;
        cx.notify();
    }

    /// Emit the selected exchange as a request for the host to open.
    pub fn save_selected(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self
            .selected
            .and_then(|id| self.entries.iter().find(|e| e.id == id))
        else {
            return;
        };
        if e.kind == Kind::Tunnel {
            self.status = Some("An HTTPS tunnel has no readable request to save".into());
            cx.notify();
            return;
        }
        let req = entry_to_request(e);
        self.status = Some(format!("Opened {} as a new request", req.name));
        cx.emit(ProxyEvent::SaveRequest(Box::new(req)));
        cx.notify();
    }

    /// Add the rule described by the form.
    pub fn add_rule(&mut self, cx: &mut Context<Self>) {
        let host = self.rule_host.read(cx).value().trim().to_owned();
        if host.is_empty() {
            self.status = Some("Enter a host (api.example.com, *.example.com or *)".into());
            cx.notify();
            return;
        }
        let arg = self.rule_arg.read(cx).value().trim().to_owned();
        let body = self.rule_body.read(cx).value().to_string();
        let num = |what: &str, default: Option<u64>| -> Result<u64, String> {
            if arg.is_empty() {
                default.ok_or_else(|| format!("{what}: enter a number"))
            } else {
                arg.parse::<u64>()
                    .map_err(|_| format!("{what}: enter a number"))
            }
        };
        let action = match self.rule_kind {
            0 => Ok(HostAction::Pass),
            1 => num("Status", Some(403)).map(|n| HostAction::Block(n as u16)),
            2 => num("Delay (ms)", None).map(|n| HostAction::Delay(Duration::from_millis(n))),
            _ => num("Status", Some(200)).map(|n| HostAction::Respond(n as u16, body)),
        };
        match action {
            Ok(action) => {
                let rule = HostRule { host, action };
                self.status = Some(format!("Rule added: {}", rule.describe()));
                self.rules.push(rule);
                self.push_rules();
            }
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }

    fn remove_rule(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rules.len() {
            self.rules.remove(ix);
            self.push_rules();
            cx.notify();
        }
    }

    fn push_rules(&self) {
        if let Some(p) = &self.proxy {
            p.state.set_rules(self.rules.clone());
        }
    }

    fn set_rule_kind(&mut self, kind: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_kind = kind;
        let ph = match kind {
            1 => "status (403)",
            2 => "ms",
            3 => "status (200)",
            _ => "",
        };
        self.rule_arg
            .update(cx, |i, cx| i.set_placeholder(ph, window, cx));
        cx.notify();
    }

    fn visible(&self, cx: &Context<Self>) -> Vec<&Entry> {
        let q = self.search.read(cx).value().trim().to_lowercase();
        self.entries
            .iter()
            .rev()
            .filter(|e| {
                q.is_empty()
                    || e.url.to_lowercase().contains(&q)
                    || e.host.to_lowercase().contains(&q)
            })
            .take(SHOWN)
            .collect()
    }

    // ---- rendering -------------------------------------------------------------

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let toggle = if self.proxy.is_some() {
            button(
                "proxy-stop",
                "Stop",
                Some("circle-stop"),
                BtnKind::Secondary,
                BtnSize::Md,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            button(
                "proxy-start",
                "Start",
                Some("play"),
                BtnKind::Primary,
                BtnSize::Md,
                self.starting,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let url = self.addr().map(|a| format!("http://{a}"));
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(48.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(toggle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("PORT"),
                    )
                    .child(
                        field(&self.port, 72., p).debug_selector(|| "proxy-port".into()),
                    ),
            )
            .child(match url {
                Some(u) => {
                    let u2 = u.clone();
                    div()
                        .id("proxy-url")
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .h(s(24.))
                        .px(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.ok).opacity(0.12))
                        .text_color(p.c(p.ok))
                        .text_size(s(font::S))
                        .font_family(font::MONO)
                        .cursor_pointer()
                        .tooltip(crate::ui::tip("Copy as HTTP_PROXY"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(u2.clone()));
                            this.status = Some("Proxy URL copied".into());
                            cx.notify();
                        }))
                        .child(icon("copy", 12., p.c(p.ok)))
                        .child(u)
                        .into_any_element()
                }
                None => div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("loopback only")
                    .into_any_element(),
            })
            .child(div().flex_1())
            .child(
                button(
                    "proxy-clear",
                    "Clear",
                    Some("trash-2"),
                    BtnKind::Ghost,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut row = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(4.))
            .px(s(10.))
            .h(s(34.))
            .border_b_1()
            .border_color(p.c(p.hairline));
        for (ix, (t, name, n)) in [
            (Tab::Traffic, "Traffic", self.entries.len()),
            (Tab::Rules, "Host rules", self.rules.len()),
        ]
        .into_iter()
        .enumerate()
        {
            row = row.child(
                tab(("proxy-tab", ix), name, self.tab == t, Some(n), p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.tab = t;
                        cx.notify();
                    },
                )),
            );
        }
        row.child(div().flex_1()).child(
            div()
                .text_size(s(font::S))
                .text_color(
                    if self.status.as_deref().is_some_and(crate::ui::is_error_msg) {
                        p.c(p.err)
                    } else {
                        p.c(p.muted)
                    },
                )
                .child(self.status.clone().unwrap_or_default()),
        )
    }

    fn traffic_tab(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        if self.entries.is_empty() {
            let (t, sub) = match &self.proxy {
                Some(pr) => (
                    "Waiting for traffic",
                    format!(
                        "Point the app under test at the proxy: HTTP_PROXY=http://{} (and HTTPS_PROXY for HTTPS tunnels).",
                        pr.addr
                    ),
                ),
                None => (
                    "Proxy stopped",
                    "Start the proxy, then set HTTP_PROXY of the app under test to its address to see what the app sends out.".to_owned(),
                ),
            };
            return empty_state_i("waypoints", t, &sub, None, p).into_any_element();
        }
        let tz = self.tz_offset_min;
        let visible = self.visible(cx);
        let mut rows = div().flex().flex_col().w_full();
        for e in &visible {
            let on = self.selected == Some(e.id);
            let id = e.id;
            let tunnel = e.kind == Kind::Tunnel;
            let path = if tunnel {
                format!("tunnel to port {}", e.url.rsplit(':').next().unwrap_or(""))
            } else {
                e.url
                    .split_once("://")
                    .map_or(e.url.as_str(), |(_, r)| {
                        r.find('/').map_or("/", |i| &r[i..])
                    })
                    .to_owned()
            };
            rows = rows.child(
                crate::ui::id_div(("proxy-row", id as usize))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(s(crate::theme::row_h()))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
                    .child(td(super::clock_s(e.at_ms, tz), Some(66.), p.c(p.faint)))
                    .child(div().w(s(70.)).flex_none().px(s(6.)).child(if tunnel {
                        badge("TUNNEL", p.c(p.info)).into_any_element()
                    } else {
                        method_label(&e.method, p, 58.).into_any_element()
                    }))
                    .child(td(e.host.clone(), Some(190.), p.c(p.text)))
                    .child(td(path, None, p.c(p.muted)))
                    .child(td(
                        e.rule.clone().map(|_| "rule").unwrap_or_default(),
                        Some(44.),
                        p.c(p.warn),
                    ))
                    .child(td(
                        if e.status == 0 {
                            "-".to_owned()
                        } else {
                            e.status.to_string()
                        },
                        Some(52.),
                        p.c(if e.status == 0 {
                            p.faint
                        } else {
                            p.status(e.status)
                        }),
                    ))
                    .child(td(bytes(e.bytes_down), Some(70.), p.c(p.faint)))
                    .child(td(
                        if e.pending {
                            "…".to_owned()
                        } else {
                            format!("{} ms", e.duration_ms)
                        },
                        Some(70.),
                        p.c(p.faint),
                    )),
            );
        }
        let search = div()
            .flex()
            .items_center()
            .flex_none()
            .px(s(14.))
            .h(s(40.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(field_flex(&self.search, p));
        let table = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(search)
            .child(
                thead(p)
                    .child(th("Time", Some(66.), p))
                    .child(th("Method", Some(70.), p))
                    .child(th("Host", Some(190.), p))
                    .child(th("Path", None, p))
                    .child(th("", Some(44.), p))
                    .child(th("Status", Some(52.), p))
                    .child(th("Size", Some(70.), p))
                    .child(th("Time", Some(70.), p)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("proxy-rows", window, cx, rows)),
            );
        let detail = self
            .selected
            .and_then(|id| self.entries.iter().find(|e| e.id == id))
            .map(|e| self.detail(e, p, cx));
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(table)
            .children(detail)
            .into_any_element()
    }

    fn detail(&self, e: &Entry, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tunnel = e.kind == Kind::Tunnel;
        let mut col = div()
            .id("proxy-detail")
            .flex()
            .flex_col()
            .flex_none()
            .w(s(380.))
            .gap(s(6.))
            .p(s(14.))
            .overflow_y_scroll()
            .border_l_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(mono(format!("{} {}", e.method, e.url), p).flex_1())
                    .child(
                        button(
                            "proxy-save",
                            "Save as request",
                            Some("save"),
                            BtnKind::Primary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .when(tunnel, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.save_selected(cx))),
                    ),
            )
            .child(kv(
                "Status",
                if e.status == 0 {
                    "-".to_owned()
                } else {
                    e.status.to_string()
                },
                p,
            ))
            .child(kv("Duration", format!("{} ms", e.duration_ms), p))
            .child(kv("Sent", bytes(e.bytes_up), p))
            .child(kv("Received", bytes(e.bytes_down), p));
        if let Some(r) = &e.rule {
            col = col.child(kv("Rule", r.clone(), p));
        }
        if let Some(err) = &e.error {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(err.clone()),
            );
        }
        if tunnel {
            return col
                .child(div().mt(s(6.)).text_size(s(font::S)).text_color(p.c(p.muted)).child(
                    "HTTPS is end-to-end encrypted, so only the host, port and byte counts are visible. \
                     Point the app at an http:// URL (or a local plain-HTTP port) to see full requests.",
                ))
                .into_any_element();
        }
        let headers = |hs: &[(String, String)]| {
            let mut d = div().flex().flex_col().gap(s(2.));
            for (k, v) in hs {
                d = d.child(
                    div()
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .child(format!("{k}: {v}")),
                );
            }
            d
        };
        col = col
            .child(section("Request headers", p))
            .child(headers(&e.req_headers))
            .child(section("Request body", p))
            .child(mono(
                if e.req_body.is_empty() {
                    "(empty)".to_owned()
                } else {
                    e.req_body.clone()
                },
                p,
            ))
            .child(section("Response headers", p))
            .child(headers(&e.resp_headers))
            .child(section("Response body", p))
            .child(mono(
                if e.resp_body.is_empty() {
                    "(empty)".to_owned()
                } else {
                    e.resp_body.clone()
                },
                p,
            ));
        col.into_any_element()
    }

    fn rules_tab(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        let this = cx.entity();
        let kinds = ["Pass", "Block", "Delay", "Respond"];
        let hint = match self.rule_kind {
            0 => "Forward normally; use it to exempt a host from a broader rule.",
            1 => "Refuse the request with a status (default 403) without contacting the host.",
            2 => "Wait this long, then forward the request.",
            _ => "Answer with a status and body yourself; the host is never contacted.",
        };
        let form = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(8.))
            .p(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(section("Add a rule", p))
            .child(crate::ui::segmented(
                "proxy-rule-kind",
                &kinds,
                self.rule_kind,
                p,
                {
                    let this = this.clone();
                    move |ix, w, app| {
                        this.update(app, |t, cx| t.set_rule_kind(ix, w, cx));
                    }
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_flex(&self.rule_host, p).debug_selector(|| "proxy-rule-host".into()))
                    .children((self.rule_kind != 0).then(|| {
                        field(&self.rule_arg, 110., p).debug_selector(|| "proxy-rule-arg".into())
                    }))
                    .children((self.rule_kind == 3).then(|| field(&self.rule_body, 200., p)))
                    .child(
                        button(
                            "proxy-rule-add",
                            "Add rule",
                            Some("plus"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.add_rule(cx))),
                    ),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!(
                        "{hint} The first matching rule wins; rules apply to new requests at once."
                    )),
            );
        let list: gpui::AnyElement = if self.rules.is_empty() {
            empty_state_i(
                "shield-check",
                "No host rules",
                "Everything is forwarded. Add a rule to block a host, slow it down, or answer for it.",
                None,
                p,
            )
            .into_any_element()
        } else {
            let mut rows = div().flex().flex_col().w_full();
            for (ix, r) in self.rules.iter().enumerate() {
                rows = rows.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(8.))
                        .h(s(crate::theme::row_h() + 4.))
                        .px(s(14.))
                        .border_b_1()
                        .border_color(p.c(p.hairline))
                        .child(badge((ix + 1).to_string(), p.c(p.faint)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(r.describe()),
                        )
                        .child(
                            button(
                                ("proxy-rule-del", ix),
                                "",
                                Some("trash-2"),
                                BtnKind::Ghost,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .tooltip(crate::ui::tip("Remove this rule"))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_rule(ix, cx))),
                        ),
                );
            }
            div()
                .flex_1()
                .min_h_0()
                .child(vscroll("proxy-rules", window, cx, rows))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(form)
            .child(list)
            .into_any_element()
    }
}

impl Render for ProxyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(port) = self.pending_port.take() {
            self.set_port(port, window, cx);
        }
        let p = pal(cx);
        let body = match self.tab {
            Tab::Traffic => self.traffic_tab(window, cx),
            Tab::Rules => self.rules_tab(window, cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(self.toolbar(cx))
            .child(self.tabs(cx))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            id: 1,
            at_ms: 0,
            kind: Kind::Http,
            method: "POST".into(),
            url: "http://api.example.com/orders?x=1&y=a%20b".into(),
            host: "api.example.com".into(),
            status: 201,
            req_headers: vec![
                ("Host".into(), "api.example.com".into()),
                ("Content-Type".into(), "application/json".into()),
                ("Proxy-Connection".into(), "keep-alive".into()),
                ("X-Trace".into(), "t1".into()),
                ("Content-Length".into(), "8".into()),
            ],
            req_body: "{\"a\":1}".into(),
            resp_headers: vec![],
            resp_body: String::new(),
            bytes_up: 0,
            bytes_down: 0,
            duration_ms: 0,
            rule: None,
            error: None,
            pending: false,
        }
    }

    #[test]
    fn port_field_shows_the_bound_port() {
        assert_eq!(port_to_show("0", 54321), Some(54321));
        assert_eq!(port_to_show("", 54321), Some(54321));
        assert_eq!(port_to_show(" 8888 ", 8888), None);
        assert_eq!(port_to_show("8888", 9999), Some(9999));
    }

    #[test]
    fn exchange_becomes_a_request() {
        let r = entry_to_request(&entry());
        assert_eq!(r.method, "POST");
        assert_eq!(r.url, "http://api.example.com/orders");
        assert_eq!(r.name, "POST /orders");
        assert_eq!(
            r.params,
            vec![KeyValue::new("x", "1"), KeyValue::new("y", "a%20b")]
        );
        let names: Vec<&str> = r.headers.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(names, ["Content-Type", "X-Trace"]);
        assert_eq!(
            r.body,
            Body::Json {
                text: "{\"a\":1}".into()
            }
        );
    }
}
