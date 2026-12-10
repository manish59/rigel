//! Network log window (like a browser's Network tab): every exchange the app
//! put on the wire, as sent, from Send, the runner, scripts' `pm.sendRequest`
//! and (sampled) load tests.
//!
//! A virtualized list with search and filters (errors, status class, host);
//! the selected exchange shows Request (as sent), Response and Timing, with
//! bodies in the response viewer (Pretty/Raw; images rendered). Secrets are
//! masked until revealed; exports and reports are always masked. Opened with
//! a request key it shows that request's attempt history, with Restore and
//! Compare.

pub mod attempts;
pub mod body;
pub mod model;
pub mod service;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, EventEmitter, FontWeight, IntoElement,
    Subscription, UniformListScrollHandle, Window, div, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_engine::netlog::mask::{DOTS, Masker, STARS};
use rigel_engine::netlog::store::Entry;
use rigel_engine::netlog::{Exchange, Source};

use self::body::BodyPane;
use self::model::{Filter, StatusClass};
use self::service::netlog;
use crate::exec::runtime;
use crate::model::human_size;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state, icon_btn, segmented, switch};

/// What the window asks the app to do.
#[derive(Clone)]
pub enum NetLogEvent {
    /// Load this request into the tab of `key` (or a new tab) as an unsaved change.
    Restore {
        /// The attempt's request key.
        key: Option<String>,
        /// The request to load.
        request: Box<rigel_model::Request>,
    },
    /// Compare two attempts (older first).
    Compare(Arc<Exchange>, Arc<Exchange>),
    /// Open "Report a problem" with this (masked) exchange attached.
    Report(String),
    /// Show a toast.
    Toast(String),
}

/// Detail tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    Request,
    Response,
    Timing,
}

/// The Network log window.
pub struct NetLogView {
    search: Entity<InputState>,
    _search_sub: Subscription,
    filter: Filter,
    /// Label of the request whose attempts are shown.
    key_label: Option<String>,
    rows: Arc<Vec<Arc<Entry>>>,
    hosts: Vec<String>,
    built: Option<(u64, Filter)>,
    selected: Option<u64>,
    detail: Detail,
    /// The selected exchange shows real values.
    reveal: bool,
    /// Header rows revealed one by one: (request side, index).
    revealed: BTreeSet<(bool, usize)>,
    req_body: Option<Entity<BodyPane>>,
    resp_body: Option<Entity<BodyPane>>,
    /// Disk record of the selected entry when its bodies were cut in memory
    /// (`None` inside: being read, or not on disk).
    disk_record: Option<(u64, Option<Arc<Exchange>>)>,
    /// Picking the other attempt for Compare.
    comparing: Option<u64>,
    scroll: UniformListScrollHandle,
    tz: i32,
    _poll: Option<gpui::Task<()>>,
}

impl EventEmitter<NetLogEvent> for NetLogView {}

impl NetLogView {
    /// A window over the whole log.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter by URL, method, status or error")
        });
        let sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.filter.query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        // New exchanges arrive from other threads: look for them while open.
        let poll = cx.spawn(async move |this, cx| {
            let mut seen = 0u64;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let g = netlog().generation();
                if g == seen {
                    continue;
                }
                seen = g;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            search,
            _search_sub: sub,
            filter: Filter::default(),
            key_label: None,
            rows: Arc::default(),
            hosts: Vec::new(),
            built: None,
            selected: None,
            detail: Detail::Response,
            reveal: false,
            revealed: BTreeSet::new(),
            req_body: None,
            resp_body: None,
            disk_record: None,
            comparing: None,
            scroll: UniformListScrollHandle::new(),
            tz: crate::panels::host::tz_offset_min(),
            _poll: Some(poll),
        }
    }

    /// Show only the attempts of request `key` (labelled `label`), selecting `select`.
    pub fn focus_key(
        &mut self,
        key: Option<String>,
        label: Option<String>,
        select: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.filter.key = key;
        self.key_label = label;
        self.built = None;
        self.refresh();
        let pick = select.or_else(|| self.rows.first().map(|e| e.ex.id));
        if let Some(id) = pick {
            self.select(id, cx);
        }
        cx.notify();
    }

    fn refresh(&mut self) {
        let g = netlog().generation();
        if self
            .built
            .as_ref()
            .is_some_and(|(bg, f)| *bg == g && *f == self.filter)
        {
            return;
        }
        let f = self.filter.clone();
        let (rows, hosts) = netlog().with(|s| {
            let rows: Vec<Arc<Entry>> = s
                .entries()
                .iter()
                .rev()
                .filter(|e| f.matches(&e.ex))
                .cloned()
                .collect();
            let hosts = model::top_hosts(s.entries().iter().map(|e| &e.ex), 6);
            (rows, hosts)
        });
        self.rows = Arc::new(rows);
        self.hosts = hosts;
        self.built = Some((g, f));
    }

    fn entry(&self, id: u64) -> Option<Arc<Entry>> {
        netlog().with(|s| s.get(id))
    }

    fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(other) = self.comparing.take() {
            if let (Some(a), Some(b)) = (self.entry(other), self.entry(id))
                && other != id
            {
                let (a, b) = if a.ex.id < b.ex.id { (a, b) } else { (b, a) };
                cx.emit(NetLogEvent::Compare(
                    Arc::new(a.ex.clone()),
                    Arc::new(b.ex.clone()),
                ));
            }
            cx.notify();
            return;
        }
        self.selected = Some(id);
        self.reveal = false;
        self.revealed.clear();
        self.rebuild_bodies(cx);
        cx.notify();
    }

    fn masker(ex: &Exchange, mask: &'static str) -> Masker {
        Masker::new(&ex.secrets, mask)
    }

    fn rebuild_bodies(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.selected.and_then(|id| self.entry(id)) else {
            self.req_body = None;
            self.resp_body = None;
            return;
        };
        // Bodies cut in memory (over the budget) come back from the disk record,
        // read off the UI thread.
        let lim = netlog().with(|s| *s.limits());
        let id = e.ex.id;
        let mut disk: Option<Arc<Exchange>> = None;
        if e.cut_in_memory(&lim) {
            match &self.disk_record {
                Some((rid, rec)) if *rid == id => disk = rec.clone(),
                _ => {
                    self.disk_record = Some((id, None));
                    let job = runtime().spawn_blocking(move || netlog().read_record(id));
                    cx.spawn(async move |this, cx| {
                        let rec = job.await.ok().flatten().map(Arc::new);
                        let Some(rec) = rec else { return };
                        this.update(cx, |this, cx| {
                            if this.selected == Some(id) {
                                this.disk_record = Some((id, Some(rec)));
                                this.rebuild_bodies(cx);
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }
        }
        let m = Self::masker(&e.ex, DOTS);
        let shown = |b: &rigel_engine::netlog::BodyData| {
            if self.reveal { b.clone() } else { m.body(b) }
        };
        // The disk record is masked already.
        let req_src = disk
            .as_ref()
            .map_or(&e.ex.request_body, |d| &d.request_body);
        let rb = if disk.is_some() {
            req_src.clone()
        } else {
            shown(req_src)
        };
        let rct = e.ex.request_header("content-type").map(str::to_owned);
        self.req_body =
            Some(cx.new(|cx| BodyPane::new(rb.bytes, rct.as_deref(), rb.size, rb.note, cx)));
        let disk_resp = disk.as_ref().and_then(|d| d.response.as_ref());
        self.resp_body = e.ex.response.as_ref().map(|r| {
            let b = match disk_resp {
                Some(d) => d.body.clone(),
                None => shown(&r.body),
            };
            let ct = r.header("content-type").map(str::to_owned);
            cx.new(|cx| BodyPane::new(b.bytes, ct.as_deref(), b.size, b.note, cx))
        });
    }

    fn toast(&self, msg: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(NetLogEvent::Toast(msg.into()));
    }

    fn copy_curl(&mut self, e: Arc<Entry>, cx: &mut Context<Self>) {
        let masker = (!self.reveal).then(|| Self::masker(&e.ex, STARS));
        let req = model::wire_request(&e.ex, masker.as_ref());
        let job = runtime().spawn(async move {
            crate::panels::codegen::logic::snippet(
                &req,
                &rigel_model::Auth::None,
                &rigel_script::VariableScopes::default(),
                &std::env::temp_dir(),
                crate::panels::codegen::logic::default_target(),
                &crate::panels::codegen::logic::options(rigel_codegen::Indent::Spaces(2)),
            )
            .await
        });
        let revealed = self.reveal;
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(t) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    this.toast(
                        if revealed {
                            "Copied as cURL (secrets revealed)"
                        } else {
                            "Copied as cURL (secrets masked)"
                        },
                        cx,
                    );
                }
                Err(e) => this.toast(format!("Copy as cURL failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn export_har(&mut self, only: Option<Arc<Entry>>, cx: &mut Context<Self>) {
        let entries: Vec<Exchange> = match only {
            Some(e) => vec![e.ex.clone()],
            None => self.rows.iter().rev().map(|e| e.ex.clone()).collect(),
        };
        if entries.is_empty() {
            self.toast("Nothing to export", cx);
            return;
        }
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some("rigel.har"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let n = entries.len();
            let res = runtime()
                .spawn_blocking(move || {
                    rigel_engine::netlog::har::write_har(&path, &entries, &[]).map(|_| path)
                })
                .await;
            this.update(cx, |this, cx| match res {
                Ok(Ok(p)) => this.toast(
                    format!("Exported {n} exchange(s), masked, to {}", p.display()),
                    cx,
                ),
                Ok(Err(e)) => this.toast(format!("Export failed: {e}"), cx),
                Err(e) => this.toast(format!("Export failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn save_full_body(&mut self, e: Arc<Entry>, cx: &mut Context<Self>) {
        let Some(bytes) = e.ex.response.as_ref().map(|r| r.body.bytes.clone()) else {
            return;
        };
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let res = runtime()
                .spawn_blocking(move || std::fs::write(&path, &bytes).map(|_| path))
                .await;
            this.update(cx, |this, cx| match res {
                Ok(Ok(p)) => this.toast(format!("Saved to {}", p.display()), cx),
                Ok(Err(e)) => this.toast(format!("Save failed: {e}"), cx),
                Err(e) => this.toast(format!("Save failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn render_toolbar(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let status = self.filter.status;
        let me = cx.entity();
        let chips = segmented(
            "netlog-status",
            &StatusClass::ALL.map(|(_, l)| l),
            StatusClass::ALL
                .iter()
                .position(|(c, _)| *c == status)
                .unwrap_or(0),
            p,
            move |i, _, cx| {
                me.update(cx, |v, cx| {
                    v.filter.status = StatusClass::ALL[i].0;
                    cx.notify();
                })
            },
        );
        let host = self.filter.host.clone();
        let hosts = self.hosts.iter().cloned().map(|h| {
            let on = host.as_deref() == Some(h.as_str());
            let h2 = h.clone();
            div()
                .id(gpui::SharedString::from(format!("host-{h}")))
                .px(s(8.))
                .h(s(22.))
                .flex()
                .items_center()
                .rounded(s(11.))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .bg(if on {
                    p.c(p.accent).opacity(0.12)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .text_size(s(font::XS))
                .text_color(p.c(if on { p.text } else { p.muted }))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter.host = if on { None } else { Some(h2.clone()) };
                    cx.notify();
                }))
                .child(h)
        });
        let enabled = netlog().is_enabled();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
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
                    .child(chips)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(switch("netlog-enabled", enabled, p).on_click(cx.listener(
                                move |_, _, _, cx| {
                                    netlog().set_enabled(!enabled);
                                    cx.notify();
                                },
                            )))
                            .child("Record"),
                    )
                    .child(
                        icon_btn(
                            "netlog-export-all",
                            "@download",
                            "Export the list as HAR (masked)",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.export_har(None, cx))),
                    )
                    .child(
                        icon_btn(
                            "netlog-clear",
                            "@trash-2",
                            "Clear the log (memory and disk)",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            netlog().clear();
                            this.selected = None;
                            this.rebuild_bodies(cx);
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(6.))
                    .when_some(self.key_label.clone(), |d, label| {
                        d.child(
                            div()
                                .id("netlog-key")
                                .flex()
                                .items_center()
                                .gap(s(6.))
                                .px(s(8.))
                                .h(s(22.))
                                .rounded(s(11.))
                                .bg(p.c(p.accent).opacity(0.14))
                                .text_size(s(font::XS))
                                .text_color(p.c(p.text))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.focus_key(None, None, this.selected, cx)
                                }))
                                .child(format!("Attempts of {label}"))
                                .child(crate::ui::icon("x", 11.0, p.c(p.muted))),
                        )
                    })
                    .when(!self.hosts.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child("Host"),
                        )
                        .children(hosts)
                    })
                    .when(!enabled, |d| {
                        d.child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.warn))
                                .child("Recording is off: new requests are not logged."),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_list(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.rows.is_empty() {
            let (t, sub) = if netlog().with(|s| s.is_empty()) {
                (
                    "No requests yet",
                    "Everything Rigel sends (Send, runs, scripts, load tests) shows up here.",
                )
            } else {
                ("No matches", "Try a different filter.")
            };
            return empty_state(t, sub, p).into_any_element();
        }
        let rows = self.rows.clone();
        let selected = self.selected;
        let comparing = self.comparing;
        let tz = self.tz;
        let attempts = self.filter.key.is_some();
        uniform_list(
            "netlog-rows",
            rows.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .filter_map(|ix| {
                        let e = rows.get(ix)?.clone();
                        let ex = &e.ex;
                        let id = ex.id;
                        let on = selected == Some(id);
                        let (status, color) = match (ex.status(), &ex.error) {
                            (Some(s), _) => (s.to_string(), p.status(s)),
                            (None, _) => ("ERR".to_owned(), p.err),
                        };
                        let url = if ex.masked {
                            ex.url.clone()
                        } else {
                            Masker::new(&ex.secrets, DOTS).url(&ex.url)
                        };
                        Some(
                            div()
                                .id(("netlog-row", id as usize))
                                .w_full()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(s(10.))
                                .h(s(28.))
                                .px(s(12.))
                                .text_size(s(font::S))
                                .font_family(font::MONO)
                                .cursor_pointer()
                                .border_b_1()
                                .border_color(p.c(p.hairline))
                                .when(on, |d| d.bg(p.c(p.accent).opacity(0.14)))
                                .when(!on, |d| d.hover(move |h| h.bg(p.c(p.raised))))
                                .child(
                                    div()
                                        .w(s(96.))
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_color(p.c(p.faint))
                                        .child(model::clock(ex.started_ms, tz)),
                                )
                                .child(
                                    div()
                                        .w(s(58.))
                                        .flex_none()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.c(p.method(&ex.method)))
                                        .child(ex.method.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(p.c(p.text))
                                        .child(url),
                                )
                                .when(attempts && e.changed, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px(s(5.))
                                            .rounded(s(6.))
                                            .bg(p.c(p.warn).opacity(0.15))
                                            .text_size(s(font::XS))
                                            .text_color(p.c(p.warn))
                                            .child("changed"),
                                    )
                                })
                                .when(ex.source != Source::Send, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .text_size(s(font::XS))
                                            .text_color(p.c(p.faint))
                                            .child(ex.source.label()),
                                    )
                                })
                                .child(
                                    div()
                                        .w(s(40.))
                                        .flex_none()
                                        .text_color(p.c(color))
                                        .child(status),
                                )
                                .child(div().w(s(64.)).flex_none().text_color(p.c(p.muted)).child(
                                    crate::panels::response::timeline::fmt_ms(ex.timings.total),
                                ))
                                .child(
                                    div()
                                        .w(s(64.))
                                        .flex_none()
                                        .text_color(p.c(p.muted))
                                        .child(human_size(ex.response_size())),
                                )
                                .when(comparing.is_some(), |d| d.cursor_crosshair())
                                .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx))),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .into_any_element()
    }

    fn render_headers(
        &self,
        side_req: bool,
        headers: &[rigel_script::Header],
        m: &Masker,
        reveal_all: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = headers.iter().enumerate().map(|(i, h)| {
            let secret = m.header_is_secret(&h.key, &h.value);
            let open = reveal_all || self.revealed.contains(&(side_req, i));
            let value = if secret && !open {
                m.header(&h.key, &h.value)
            } else {
                h.value.clone()
            };
            let copy = value.clone();
            div()
                .id((if side_req { "nl-qh" } else { "nl-sh" }, i))
                .flex()
                .items_center()
                .gap(s(8.))
                .min_h(s(24.))
                .px(s(10.))
                .border_b_1()
                .border_color(p.c(p.hairline))
                .text_size(s(font::S))
                .font_family(font::MONO)
                .child(
                    div()
                        .w(s(190.))
                        .flex_none()
                        .overflow_hidden()
                        .text_color(p.c(p.muted))
                        .child(h.key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(p.c(p.text))
                        .child(value),
                )
                .when(secret && !reveal_all, |d| {
                    d.child(
                        icon_btn(
                            (if side_req { "nl-qr" } else { "nl-sr" }, i),
                            if open { "@eye-off" } else { "@eye" },
                            if open { "Hide value" } else { "Reveal value" },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.revealed.remove(&(side_req, i)) {
                                this.revealed.insert((side_req, i));
                            }
                            cx.notify();
                        })),
                    )
                })
                .child(
                    icon_btn(
                        (if side_req { "nl-qc" } else { "nl-sc" }, i),
                        "@copy",
                        "Copy value (as shown)",
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        this.toast("Copied", cx);
                    })),
                )
        });
        div()
            .id(if side_req { "nl-req-h" } else { "nl-resp-h" })
            .flex_none()
            .max_h(s(220.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(p.c(p.border))
            .children(rows)
            .into_any_element()
    }

    fn render_detail(&mut self, e: Arc<Entry>, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let ex = &e.ex;
        let m = Self::masker(ex, DOTS);
        let reveal_all = self.reveal && !ex.masked;
        let url = if reveal_all {
            ex.url.clone()
        } else {
            m.url(&ex.url)
        };
        let (status, color) = match ex.status() {
            Some(s) => (
                format!(
                    "{s} {}",
                    ex.response
                        .as_ref()
                        .map(|r| r.status_text.as_str())
                        .unwrap_or("")
                ),
                p.status(s),
            ),
            None => ("Failed".to_owned(), p.err),
        };
        let lim = netlog().with(|s| *s.limits());
        let full = e.has_full_body(&lim);
        let attempts = self.filter.key.is_some() || ex.key.is_some();
        let tab = |id: &'static str, label: &str, d: Detail, this: &Self| {
            crate::ui::tab(id, label, this.detail == d, None, p).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.detail = d;
                    cx.notify();
                },
            ))
        };
        let tabs = div()
            .flex()
            .flex_none()
            .px(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(tab("nl-tab-req", "Request", Detail::Request, self))
            .child(tab("nl-tab-resp", "Response", Detail::Response, self))
            .child(tab("nl-tab-time", "Timing", Detail::Timing, self));
        let e1 = e.clone();
        let e2 = e.clone();
        let e3 = e.clone();
        let e4 = e.clone();
        let e5 = e.clone();
        let e6 = e.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(6.))
            .when(!ex.masked, |d| {
                d.child(
                    button(
                        "nl-reveal",
                        if self.reveal {
                            "Hide secrets"
                        } else {
                            "Reveal secrets"
                        },
                        Some(if self.reveal { "eye-off" } else { "eye" }),
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal = !this.reveal;
                        this.revealed.clear();
                        this.rebuild_bodies(cx);
                        cx.notify();
                    })),
                )
            })
            .child(
                button(
                    "nl-curl",
                    "Copy as cURL",
                    Some("terminal"),
                    BtnKind::Secondary,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.copy_curl(e1.clone(), cx))),
            )
            .child(
                button(
                    "nl-har",
                    "Export HAR",
                    Some("download"),
                    BtnKind::Secondary,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(
                    "Export this exchange as HAR 1.2 (secrets masked)",
                ))
                .on_click(cx.listener(move |this, _, _, cx| this.export_har(Some(e2.clone()), cx))),
            )
            .when(attempts, |d| {
                d.child(
                    button(
                        "nl-restore",
                        "Restore this request",
                        Some("undo-2"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "Load this attempt's request into the editor as an unsaved change",
                    ))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(NetLogEvent::Restore {
                            key: e3.ex.key.clone(),
                            request: Box::new(model::request_of(&e3.ex)),
                        })
                    })),
                )
                .child(
                    button(
                        "nl-compare",
                        if self.comparing.is_some() {
                            "Pick an attempt…"
                        } else {
                            "Compare with…"
                        },
                        Some("columns-2"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "Pick another attempt in the list to compare responses",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.comparing = if this.comparing.is_some() {
                            None
                        } else {
                            Some(e4.ex.id)
                        };
                        if this.comparing.is_some() {
                            this.toast("Pick the attempt to compare with", cx);
                        }
                        cx.notify();
                    })),
                )
            })
            .child(
                button(
                    "nl-report",
                    "Report a problem",
                    Some("bug"),
                    BtnKind::Ghost,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(
                    "Open Report a problem with this exchange attached (masked)",
                ))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let text = model::report_text(&e5.ex, &Self::masker(&e5.ex, STARS));
                    cx.emit(NetLogEvent::Report(text));
                })),
            )
            .when(full, |d| {
                d.child(
                    button(
                        "nl-save-full",
                        "Save full body…",
                        Some("save"),
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "The log keeps 1 MB; the full body is still in memory",
                    ))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.save_full_body(e6.clone(), cx)),
                    ),
                )
            });
        let head = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(crate::ui::pill(
                        ex.method.clone(),
                        p.c(p.method(&ex.method)),
                    ))
                    .child(crate::ui::pill(status, p.c(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(url),
                    ),
            )
            .when(ex.masked, |d| {
                d.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("From an earlier session: stored with secrets masked."),
                )
            })
            .child(actions);
        let body: AnyElement = match self.detail {
            Detail::Request => {
                let hm = Self::masker(ex, DOTS);
                let headers =
                    self.render_headers(true, &ex.request_headers, &hm, reveal_all, p, cx);
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_h_0()
                    .child(headers)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .children(self.req_body.clone().map(|b| b.into_any_element())),
                    )
                    .into_any_element()
            }
            Detail::Response => match &ex.response {
                Some(r) => {
                    let headers = self.render_headers(false, &r.headers, &m, reveal_all, p, cx);
                    div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .min_h_0()
                        .child(headers)
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .children(self.resp_body.clone().map(|b| b.into_any_element())),
                        )
                        .into_any_element()
                }
                None => empty_state(
                    "No response",
                    &ex.error
                        .as_deref()
                        .map(|e| if reveal_all { e.to_owned() } else { m.text(e) })
                        .unwrap_or_default(),
                    p,
                )
                .into_any_element(),
            },
            Detail::Timing => {
                let mut t = model::timeline_of(ex);
                if !reveal_all {
                    t.request_url = m.url(&t.request_url);
                    t.final_url = m.url(&t.final_url);
                }
                let redirects = ex.redirects.iter().map(|r| {
                    div()
                        .text_size(s(font::S))
                        .font_family(font::MONO)
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "→ {}",
                            if reveal_all { r.clone() } else { m.url(r) }
                        ))
                });
                div()
                    .id("nl-timing")
                    .size_full()
                    .overflow_y_scroll()
                    .p(s(12.))
                    .child(crate::panels::response::timeline::view(&t, p))
                    .when(!ex.redirects.is_empty(), |d| {
                        d.child(
                            div()
                                .mt(s(10.))
                                .text_size(s(font::S))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Redirects ({})", ex.redirects.len())),
                        )
                        .children(redirects)
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(head)
            .child(tabs)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

impl Render for NetLogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        self.refresh();
        if self.selected.is_some_and(|id| self.entry(id).is_none()) {
            self.selected = None;
            self.req_body = None;
            self.resp_body = None;
        }
        let toolbar = self.render_toolbar(p, cx);
        let list = self.render_list(p, cx);
        let detail = match self.selected.and_then(|id| self.entry(id)) {
            Some(e) => self.render_detail(e, p, cx),
            None => empty_state(
                "Select a request",
                "Its request as sent, response and timing show here.",
                p,
            )
            .into_any_element(),
        };
        let count = netlog().with(|s| (s.len(), s.bytes()));
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(gpui::relative(0.48))
                            .min_h_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(p.c(p.border))
                            .child(list),
                    )
                    .child(div().flex_1().min_w_0().min_h_0().child(detail)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(s(24.))
                    .px(s(12.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!(
                        "{} shown · {} logged ({}) · keeps the last 1,000 / 200 MB in {}",
                        self.rows.len(),
                        count.0,
                        human_size(count.1),
                        home_relative(netlog().dir())
                    )),
            )
    }
}

/// `path` with the home directory shown as `~`.
fn home_relative(path: &std::path::Path) -> String {
    match directories::UserDirs::new().map(|d| d.home_dir().to_owned()) {
        Some(home) => match path.strip_prefix(&home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        },
        None => path.display().to_string(),
    }
}
