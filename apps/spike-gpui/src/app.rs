//! The Rigel prototype window: sidebar, tabs, request bar, response viewer.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarHandle as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rigel_engine::HttpClient;
use rigel_model::{Collection, Item, Request as RigelRequest};
use rigel_script::VariableScopes;

use crate::data::{self, Resp};
use crate::json::{Doc, Tok, tokens};

// ---- palette ---------------------------------------------------------------
pub const BG: u32 = 0x0d0f14;
const SIDEBAR: u32 = 0x11141a;
const PANEL: u32 = 0x151922;
const RAISED: u32 = 0x1b2029;
const BORDER: u32 = 0x232936;
const TEXT: u32 = 0xe4e7ee;
const MUTED: u32 = 0x8a92a3;
const FAINT: u32 = 0x565e70;
const ACCENT: u32 = 0x4f8cff;
const ACCENT_HI: u32 = 0x6b9fff;
const MONO: &str = "Menlo";
const LINE_H: f32 = 19.0;

fn col(x: u32) -> Hsla {
    rgb(x).into()
}

fn method_color(m: &str) -> u32 {
    match m {
        "GET" => 0x3ecf8e,
        "POST" => 0xf5b94a,
        "PUT" => 0x5aa2ff,
        "PATCH" => 0xb98cf5,
        "DELETE" => 0xf0686a,
        _ => 0x9aa3b5,
    }
}

fn tok_color(t: Tok) -> u32 {
    match t {
        Tok::Key => 0x7fb0ff,
        Tok::Str => 0xa5d67f,
        Tok::Num => 0xf2a56b,
        Tok::Lit => 0xc79bf2,
        Tok::Punct => 0x6a7387,
    }
}

fn human_size(b: u64) -> String {
    match b {
        0..=1023 => format!("{b} B"),
        1024..=1_048_575 => format!("{:.1} KB", b as f64 / 1024.0),
        _ => format!("{:.1} MB", b as f64 / 1_048_576.0),
    }
}

/// Milliseconds from process start to the first presented frame.
pub static STARTUP_MS: OnceLock<f64> = OnceLock::new();
/// Process start instant.
pub static T0: OnceLock<Instant> = OnceLock::new();
/// Number of times the root view has rendered (diagnostics).
pub static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub enum RespState {
    Idle,
    Loading,
    Error(String),
    Done(Arc<Resp>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Body,
    Headers,
}

pub struct Tab {
    id: u64,
    src: Option<String>,
    pub req: RigelRequest,
    method: String,
    url: String,
    pub state: RespState,
    pub scroll: UniformListScrollHandle,
    pane: Pane,
}

enum RowKind {
    Folder { open: bool, count: usize },
    Req { method: String },
}

struct Row {
    depth: usize,
    label: String,
    key: String,
    kind: RowKind,
}

pub struct AppView {
    collection_name: String,
    reqs: HashMap<String, RigelRequest>,
    expanded: HashSet<String>,
    rows: Vec<Row>,
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u64,
    url_input: Entity<InputState>,
    method_open: bool,
    sidebar_scroll: UniformListScrollHandle,
    tab_scroll: ScrollHandle,
    pub client: HttpClient,
    pub base_vars: VariableScopes,
    pub port: u16,
    startup_hooked: bool,
    collection: Collection,
}

impl AppView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, port: u16, bench: bool) -> Self {
        let collection = data::load_collection(port);
        let mut base_vars = VariableScopes::default();
        base_vars
            .globals
            .insert("base_url".into(), format!("http://127.0.0.1:{port}"));
        for v in collection.meta.variables.iter().filter(|v| v.enabled) {
            base_vars.collection.insert(v.key.clone(), v.value.clone());
        }

        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Enter request URL, e.g. {{base_url}}/users")
        });
        cx.subscribe_in(
            &url_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| match ev {
                InputEvent::Change => {
                    let v = input.read(cx).value().to_string();
                    if let Some(t) = this.tabs.get_mut(this.active) {
                        t.url = v;
                    }
                }
                InputEvent::PressEnter { .. } => this.send(cx),
                _ => {}
            },
        )
        .detach();

        let mut this = Self {
            collection_name: collection.meta.name.clone(),
            reqs: HashMap::new(),
            expanded: HashSet::new(),
            rows: vec![],
            tabs: vec![],
            active: 0,
            next_id: 1,
            url_input,
            method_open: false,
            sidebar_scroll: UniformListScrollHandle::new(),
            tab_scroll: ScrollHandle::new(),
            client: HttpClient::default(),
            base_vars,
            port,
            startup_hooked: false,
            collection,
        };
        this.index_requests();
        for f in &this.collection.root.items {
            if let Item::Folder(f) = f {
                this.expanded.insert(f.path.clone());
            }
        }
        this.rebuild_rows();
        if !bench {
            // First launch: open and run the first request so the window is alive.
            if let Some(first) = this.first_request_path() {
                this.open_request(&first, window, cx);
                this.send(cx);
            }
        }
        this
    }

    fn index_requests(&mut self) {
        fn walk(items: &[Item], out: &mut HashMap<String, RigelRequest>) {
            for it in items {
                match it {
                    Item::Folder(f) => walk(&f.items, out),
                    Item::Request(r) => {
                        out.insert(r.path.clone(), r.request.clone());
                    }
                }
            }
        }
        walk(&self.collection.root.items, &mut self.reqs);
    }

    fn first_request_path(&self) -> Option<String> {
        self.collection
            .flatten()
            .first()
            .map(|(_, r)| r.path.clone())
    }

    /// Paths of every request in tree order.
    pub fn request_paths(&self) -> Vec<String> {
        self.collection
            .flatten()
            .iter()
            .map(|(_, r)| r.path.clone())
            .collect()
    }

    fn rebuild_rows(&mut self) {
        fn walk(items: &[Item], depth: usize, open: &HashSet<String>, out: &mut Vec<Row>) {
            for it in items {
                match it {
                    Item::Folder(f) => {
                        let is_open = open.contains(&f.path);
                        out.push(Row {
                            depth,
                            label: f.name.clone(),
                            key: f.path.clone(),
                            kind: RowKind::Folder {
                                open: is_open,
                                count: f.items.len(),
                            },
                        });
                        if is_open {
                            walk(&f.items, depth + 1, open, out);
                        }
                    }
                    Item::Request(r) => out.push(Row {
                        depth,
                        label: r.request.name.clone(),
                        key: r.path.clone(),
                        kind: RowKind::Req {
                            method: r.request.method.to_uppercase(),
                        },
                    }),
                }
            }
        }
        let mut rows = Vec::new();
        walk(&self.collection.root.items, 0, &self.expanded, &mut rows);
        self.rows = rows;
    }

    fn push_tab(&mut self, src: Option<String>, req: RigelRequest) {
        let t = Tab {
            id: self.next_id,
            src,
            method: req.method.to_uppercase(),
            url: req.url.clone(),
            req,
            state: RespState::Idle,
            scroll: UniformListScrollHandle::new(),
            pane: Pane::Body,
        };
        self.next_id += 1;
        self.tabs.push(t);
    }

    /// Open (or focus) the tab for a collection request.
    pub fn open_request(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self
            .tabs
            .iter()
            .position(|t| t.src.as_deref() == Some(path))
        {
            self.activate(ix, window, cx);
            return;
        }
        let Some(req) = self.reqs.get(path).cloned() else {
            return;
        };
        self.push_tab(Some(path.to_owned()), req);
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// The `i`th collection request (wrapping), for benchmark tabs.
    pub fn bench_request(&self, i: usize) -> RigelRequest {
        let paths = self.request_paths();
        paths
            .get(i % paths.len().max(1))
            .and_then(|p| self.reqs.get(p))
            .cloned()
            .unwrap_or_else(|| RigelRequest::new("Request", "GET", "http://127.0.0.1/"))
    }

    /// Always append a fresh tab (used by the benchmark).
    pub fn open_new_tab(&mut self, req: RigelRequest) {
        self.push_tab(None, req);
    }

    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = ix;
        self.method_open = false;
        let url = self.tabs[ix].url.clone();
        self.url_input
            .update(cx, |s, cx| s.set_value(url, window, cx));
        self.tab_scroll.scroll_to_item(ix);
        cx.notify();
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        if self.tabs.is_empty() {
            self.active = 0;
            self.url_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            cx.notify();
        } else {
            let next = if self.active > ix || self.active >= self.tabs.len() {
                self.active.saturating_sub(1).min(self.tabs.len() - 1)
            } else {
                self.active
            };
            self.activate(next, window, cx);
        }
    }

    /// Send the active tab's request through rigel-engine on the tokio runtime.
    pub fn send(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if matches!(tab.state, RespState::Loading) {
            return;
        }
        let mut req = tab.req.clone();
        req.method = tab.method.clone();
        req.url = tab.url.clone();
        tab.state = RespState::Loading;
        let id = tab.id;
        let client = self.client.clone();
        let vars = self.base_vars.clone();
        let job = crate::runtime().spawn(data::execute(client, req, vars, true));
        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(e.to_string()),
            };
            this.update(cx, |this, cx| {
                if let Some(t) = this.tabs.iter_mut().find(|t| t.id == id) {
                    t.state = match res {
                        Ok(r) => RespState::Done(Arc::new(r)),
                        Err(e) => RespState::Error(e),
                    };
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- rendering ---------------------------------------------------------

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_src = self
            .tabs
            .get(self.active)
            .and_then(|t| t.src.clone())
            .unwrap_or_default();
        let list = uniform_list(
            "sidebar-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .map(|ix| this.sidebar_row(ix, &active_src, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.sidebar_scroll)
        .size_full();

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(272.))
            .h_full()
            .bg(col(SIDEBAR))
            .border_r_1()
            .border_color(col(BORDER))
            // title-bar region with room for the traffic lights
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(44.))
                    .flex_none()
                    .pl(px(84.))
                    .pr(px(14.))
                    .gap(px(7.))
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .size(px(18.))
                            .rounded(px(5.))
                            .bg(col(ACCENT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .text_color(col(0xffffff))
                            .child("✦"),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Rigel"),
                    ),
            )
            .child(
                div()
                    .px(px(16.))
                    .pt(px(8.))
                    .pb(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(col(FAINT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("COLLECTION"),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.collection_name.clone()),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(px(8.))
                    .pb(px(8.))
                    .child(list)
                    .vertical_scrollbar(&self.sidebar_scroll),
            )
    }

    fn sidebar_row(&self, ix: usize, active_src: &str, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let pad = px(8. + row.depth as f32 * 14.);
        let key = row.key.clone();
        let base = div()
            .id(("row", ix))
            .flex()
            .items_center()
            .h(px(28.))
            .pl(pad)
            .pr(px(8.))
            .gap(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(13.));
        match &row.kind {
            RowKind::Folder { open, count } => base
                .hover(|s| s.bg(col(RAISED)))
                .text_color(col(TEXT))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded.remove(&key) {
                        this.expanded.insert(key.clone());
                    }
                    this.rebuild_rows();
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(10.))
                        .text_size(px(9.))
                        .text_color(col(FAINT))
                        .child(if *open { "▼" } else { "▶" }),
                )
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::MEDIUM)
                        .child(row.label.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(col(FAINT))
                        .child(count.to_string()),
                )
                .into_any_element(),
            RowKind::Req { method } => {
                let selected = active_src == row.key;
                base.when(selected, |s| s.bg(col(RAISED)))
                    .hover(|s| s.bg(col(RAISED)))
                    .text_color(if selected { col(TEXT) } else { col(0xbcc2d0) })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_request(&key, window, cx);
                    }))
                    .child(
                        div()
                            .w(px(36.))
                            .flex_none()
                            .text_size(px(10.))
                            .font_family(MONO)
                            .font_weight(FontWeight::BOLD)
                            .text_color(col(method_color(method)))
                            .child(short_method(method)),
                    )
                    .child(div().flex_1().truncate().child(row.label.clone()))
                    .into_any_element()
            }
        }
    }

    fn tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(ix, t)| {
            let active = ix == self.active;
            let name = if t.req.name.is_empty() {
                t.url.clone()
            } else {
                t.req.name.clone()
            };
            div()
                .id(("tab", ix))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .h(px(32.))
                .pl(px(12.))
                .pr(px(6.))
                .max_w(px(210.))
                .rounded_t(px(8.))
                .cursor_pointer()
                .text_size(px(12.5))
                .when(active, |s| s.bg(col(BG)).text_color(col(TEXT)))
                .when(!active, |s| {
                    s.text_color(col(MUTED)).hover(|s| s.bg(col(PANEL)))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_family(MONO)
                        .font_weight(FontWeight::BOLD)
                        .text_color(col(method_color(&t.method)))
                        .child(short_method(&t.method)),
                )
                .child(div().truncate().child(name))
                .child(
                    div()
                        .id(("close", ix))
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .text_size(px(11.))
                        .text_color(col(FAINT))
                        .hover(|s| s.bg(col(RAISED)).text_color(col(TEXT)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(ix, window, cx);
                        }))
                        .child("✕"),
                )
        });
        div()
            .flex()
            .items_end()
            .flex_none()
            .h(px(44.))
            .pl(px(8.))
            .bg(col(SIDEBAR))
            .border_b_1()
            .border_color(col(BORDER))
            .window_control_area(WindowControlArea::Drag)
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(2.))
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(tabs),
            )
    }

    fn request_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tab) = self.tabs.get(self.active) else {
            return div().into_any_element();
        };
        let method = tab.method.clone();
        let loading = matches!(tab.state, RespState::Loading);
        let menu = self.method_open.then(|| {
            let items = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]
                .into_iter()
                .map(|m| {
                    div()
                        .id(m)
                        .flex()
                        .items_center()
                        .h(px(30.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .font_family(MONO)
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(col(method_color(m)))
                        .hover(|s| s.bg(col(RAISED)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(t) = this.tabs.get_mut(this.active) {
                                t.method = m.to_owned();
                            }
                            this.method_open = false;
                            cx.notify();
                        }))
                        .child(m)
                });
            deferred(
                div()
                    .absolute()
                    .top(px(40.))
                    .left(px(0.))
                    .w(px(140.))
                    .p(px(4.))
                    .rounded(px(10.))
                    .bg(col(RAISED))
                    .border_1()
                    .border_color(col(BORDER))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.method_open = false;
                        cx.notify();
                    }))
                    .children(items),
            )
            .with_priority(10)
        });

        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(10.))
            .px(px(16.))
            .py(px(12.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .h(px(38.))
                    .rounded(px(9.))
                    .bg(col(PANEL))
                    .border_1()
                    .border_color(col(BORDER))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                div()
                                    .id("method")
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .h(px(36.))
                                    .w(px(104.))
                                    .px(px(14.))
                                    .rounded_l(px(8.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(col(RAISED)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.method_open = !this.method_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(col(method_color(&method)))
                                            .child(method.clone()),
                                    )
                                    .child(
                                        div().text_size(px(8.)).text_color(col(FAINT)).child("▼"),
                                    ),
                            )
                            .children(menu),
                    )
                    .child(div().w(px(1.)).h(px(20.)).bg(col(BORDER)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .font_family(MONO)
                            .text_size(px(13.))
                            .child(
                                Input::new(&self.url_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false),
                            ),
                    ),
            )
            .child(
                div()
                    .id("send")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .h(px(38.))
                    .w(px(104.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .bg(col(if loading { 0x2f4a80 } else { ACCENT }))
                    .text_color(col(0xffffff))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!loading, |s| s.hover(|s| s.bg(col(ACCENT_HI))))
                    .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
                    .child(if loading { "Sending…" } else { "Send" })
                    .when(!loading, |s| {
                        s.child(
                            div()
                                .text_size(px(11.))
                                .text_color(col(0xcfe0ff))
                                .child("↵"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn response_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(self.active) else {
            return welcome().into_any_element();
        };
        let shell = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mx(px(16.))
            .mb(px(14.))
            .rounded(px(10.))
            .bg(col(PANEL))
            .border_1()
            .border_color(col(BORDER))
            .overflow_hidden();
        match &tab.state {
            RespState::Idle => shell
                .child(empty_state(
                    "Ready when you are",
                    "Press Send or hit Enter in the URL bar to run this request.",
                ))
                .into_any_element(),
            RespState::Loading => shell
                .child(empty_state("Waiting for response…", "Request in flight."))
                .into_any_element(),
            RespState::Error(e) => shell
                .child(empty_state("Request failed", e))
                .into_any_element(),
            RespState::Done(resp) => {
                let pane = tab.pane;
                let status_col = match resp.status {
                    200..=299 => 0x3ecf8e,
                    300..=399 => 0x5aa2ff,
                    400..=499 => 0xf5b94a,
                    _ => 0xf0686a,
                };
                let pill = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(22.))
                    .px(px(9.))
                    .rounded(px(11.))
                    .bg(col(status_col).opacity(0.14))
                    .text_color(col(status_col))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().size(px(6.)).rounded_full().bg(col(status_col)))
                    .child(format!("{} {}", resp.status, resp.status_text));
                let stat = |label: &str, v: String| {
                    div()
                        .flex()
                        .gap(px(5.))
                        .text_size(px(12.))
                        .child(div().text_color(col(FAINT)).child(label.to_owned()))
                        .child(div().text_color(col(0xc3c9d6)).child(v))
                };
                let tabbtn = |id: &'static str, label: String, which: Pane| {
                    let on = pane == which;
                    div()
                        .id(id)
                        .h(px(26.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .when(on, |s| s.bg(col(RAISED)).text_color(col(TEXT)))
                        .when(!on, |s| {
                            s.text_color(col(MUTED)).hover(|s| s.text_color(col(TEXT)))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(t) = this.tabs.get_mut(this.active) {
                                t.pane = which;
                            }
                            cx.notify();
                        }))
                        .child(label)
                };
                let r2 = resp.clone();
                let header = div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(px(14.))
                    .h(px(42.))
                    .px(px(12.))
                    .border_b_1()
                    .border_color(col(BORDER))
                    .child(pill)
                    .child(stat("Time", format!("{} ms", resp.time_ms)))
                    .child(stat("Size", human_size(resp.size)))
                    .child(stat("Lines", resp.doc.line_count().to_string()))
                    .child(div().flex_1())
                    .child(tabbtn("t-body", "Body".into(), Pane::Body))
                    .child(tabbtn(
                        "t-headers",
                        format!("Headers {}", resp.headers.len()),
                        Pane::Headers,
                    ))
                    .child(
                        div()
                            .id("copy")
                            .h(px(26.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(col(MUTED))
                            .hover(|s| s.bg(col(RAISED)).text_color(col(TEXT)))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    r2.doc.text.clone(),
                                ));
                            })
                            .child("Copy"),
                    );
                let body = match pane {
                    Pane::Body => viewer(resp.doc.clone(), &tab.scroll).into_any_element(),
                    Pane::Headers => headers_view(&resp.headers).into_any_element(),
                };
                shell.child(header).child(body).into_any_element()
            }
        }
    }

    fn status_bar(&self) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(24.))
            .px(px(12.))
            .gap(px(14.))
            .bg(col(SIDEBAR))
            .border_t_1()
            .border_color(col(BORDER))
            .text_size(px(11.))
            .text_color(col(FAINT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(6.)).rounded_full().bg(col(0x3ecf8e)))
                    .child(format!("Demo API on 127.0.0.1:{}", self.port)),
            )
            .child(format!("{} tabs", self.tabs.len()))
            .child(div().flex_1())
            .child("Rigel prototype · gpui")
    }
}

fn short_method(m: &str) -> String {
    match m {
        "DELETE" => "DEL".into(),
        "OPTIONS" => "OPT".into(),
        "PATCH" => "PATCH".into(),
        o => o.to_owned(),
    }
}

fn welcome() -> impl IntoElement {
    div().flex_1().child(empty_state(
        "No request open",
        "Pick a request from the collection to open it in a tab.",
    ))
}

fn empty_state(title: &str, sub: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(col(0xc3c9d6))
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(420.))
                .text_size(px(12.5))
                .text_color(col(FAINT))
                .child(sub.to_owned()),
        )
}

fn headers_view(headers: &[(String, String)]) -> impl IntoElement {
    div()
        .id("headers")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py(px(6.))
        .children(headers.iter().map(|(k, v)| {
            div()
                .flex()
                .gap(px(16.))
                .px(px(16.))
                .py(px(5.))
                .text_size(px(12.5))
                .child(
                    div()
                        .w(px(200.))
                        .flex_none()
                        .font_family(MONO)
                        .text_color(col(tok_color(Tok::Key)))
                        .child(k.clone()),
                )
                .child(
                    div()
                        .font_family(MONO)
                        .text_color(col(0xc3c9d6))
                        .child(v.clone()),
                )
        }))
}

/// The virtualized response viewer: only visible lines are laid out.
fn viewer(doc: Arc<Doc>, scroll: &UniformListScrollHandle) -> impl IntoElement {
    let n = doc.line_count();
    let digits = n.to_string().len();
    let gutter = px(digits as f32 * 7.6 + 34.);
    let list = uniform_list("body-lines", n, move |range, _w, _cx| {
        range
            .map(|ix| line_el(&doc, ix, gutter))
            .collect::<Vec<_>>()
    })
    .track_scroll(scroll)
    .size_full();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .pt(px(6.))
        .child(list)
        .children(thumb(scroll))
}

/// A passive scroll thumb. gpui-component's `Scrollbar` kept requesting
/// animation frames forever on a 2M-line list (f32 offset jitter), so the
/// viewer draws its own indicator.
fn thumb(scroll: &UniformListScrollHandle) -> Option<Div> {
    let view = scroll.viewport_bounds().size.height.as_f32();
    let content = scroll.content_size().height.as_f32();
    if view <= 0.0 || content <= view {
        return None;
    }
    let h = (view / content * view).clamp(28.0, view);
    let y = (-scroll.offset().y.as_f32() / (content - view)).clamp(0.0, 1.0) * (view - h);
    Some(
        div()
            .absolute()
            .right(px(3.))
            .top(px(y))
            .w(px(6.))
            .h(px(h))
            .rounded_full()
            .bg(col(0xffffff).opacity(0.16)),
    )
}

fn line_el(doc: &Doc, ix: usize, gutter: Pixels) -> Div {
    const CLIP: usize = 400;
    let line = doc.line(ix);
    let end = line.floor_char_boundary(CLIP.min(line.len()));
    let clipped = &line[..end];
    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = if doc.is_json {
        tokens(clipped, CLIP)
            .into_iter()
            .map(|(r, t)| {
                (
                    r,
                    HighlightStyle {
                        color: Some(col(tok_color(t))),
                        ..Default::default()
                    },
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let text = StyledText::new(SharedString::from(clipped.to_owned())).with_highlights(highlights);
    div()
        .flex()
        .h(px(LINE_H))
        .w_full()
        .font_family(MONO)
        .text_size(px(12.5))
        .child(
            div()
                .w(gutter)
                .flex_none()
                .pr(px(16.))
                .text_right()
                .text_color(col(0x454d5e))
                .child((ix + 1).to_string()),
        )
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(col(0xc3c9d6))
                .child(text),
        )
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !self.startup_hooked {
            self.startup_hooked = true;
            window.on_next_frame(|_, _| {
                if let Some(t0) = T0.get() {
                    let _ = STARTUP_MS.set(t0.elapsed().as_secs_f64() * 1000.0);
                }
            });
        }
        let has_tabs = !self.tabs.is_empty();
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(col(BG))
            .text_color(col(TEXT))
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.tab_strip(cx))
                            .when(has_tabs, |s| s.child(self.request_bar(cx)))
                            .child(self.response_panel(cx)),
                    ),
            )
            .child(self.status_bar())
    }
}
