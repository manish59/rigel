//! Realtime screen: WebSocket, Socket.IO, SSE and GraphQL subscriptions.
//!
//! Connect with headers and auth (variables resolve from the active
//! environment), compose and send messages, keep saved messages and
//! connections, watch the live log and assert that a message arrives.

mod bound;
pub mod model;
pub mod session;
mod tab;

use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, IntoElement, Window, div};
use gpui_component::input::InputState;
use rigel_app_core::editor::Language;
use rigel_realtime::model::{MessageFormat, SavedMessage};
use rigel_script::VariableScopes;

use self::model::{AuthKind, Expect, ExpectStatus, FORMATS, Form, Kind};
use self::session::Session;
use super::form::{self, boxed, button, field, heading, payload_box, seg, state_pill, toggle};
use super::logpane::LogPane;
use super::model::{ConnState, Dir, Ev, Line, now_ms, parse_num};
use super::pump::pump;
use crate::theme::{font, pal, s};
use crate::ui::label;
use crate::widgets::editor::CodeEditor;

/// The realtime view entity. It outlives the window so connections stay open.
pub struct RealtimeView {
    kind: Kind,
    fmt: usize,
    auth: AuthKind,
    /// The item's Authorization (the HTTP auth panel); wins over `auth`.
    full_auth: Option<rigel_model::Auth>,
    insecure: bool,
    reconnect: bool,
    url: Entity<InputState>,
    headers: Entity<InputState>,
    token: Entity<InputState>,
    password: Entity<InputState>,
    namespace: Entity<InputState>,
    subprotocols: Entity<InputState>,
    init_payload: Entity<InputState>,
    extra: Entity<InputState>,
    body: Entity<CodeEditor>,
    /// Height of the compose editor (0: default) and the window height.
    payload_h: f32,
    vh: f32,
    save_msg_name: Entity<InputState>,
    conn_name: Entity<InputState>,
    ex_path: Entity<InputState>,
    ex_equals: Entity<InputState>,
    ex_secs: Entity<InputState>,
    log: Entity<LogPane>,
    state: ConnState,
    session: Option<Session>,
    generation: u64,
    saved: Vec<SavedMessage>,
    files: Vec<PathBuf>,
    expect: Expect,
    scopes: VariableScopes,
    root: Option<PathBuf>,
    status: Option<String>,
    /// Workspace trust (true outside a workspace).
    trusted: bool,
    /// `insecure` came from a saved file and the user has not chosen it since.
    insecure_from_file: bool,
}

/// Shown when an untrusted saved item asks to skip certificate checks.
pub(crate) const SKIP_VERIFY_UNTRUSTED: &str = "This saved item turns off TLS certificate checks and the workspace is not trusted. Turn that option off, or pick it again yourself to connect anyway.";

impl RealtimeView {
    /// Create an idle realtime view.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = cx.new(|cx| {
            LogPane::new(
                "rt-log",
                tz_offset_min,
                (
                    "No messages yet",
                    "Connect to a server. Sent and received messages appear here live.",
                ),
                window,
                cx,
            )
        });
        RealtimeView {
            kind: Kind::WebSocket,
            fmt: 0,
            auth: AuthKind::None,
            full_auth: None,
            insecure: false,
            reconnect: false,
            url: form::input(window, cx, "ws://localhost:8080/socket", ""),
            headers: form::area(window, cx, "X-Header: value  (one per line)", "", 3),
            token: form::input(window, cx, "Token or user", ""),
            password: form::secret(window, cx, "Password"),
            namespace: form::input(window, cx, "/", ""),
            subprotocols: form::input(window, cx, "chat, v2.json", ""),
            init_payload: form::input(window, cx, "{\"token\":\"…\"}", ""),
            extra: form::input(window, cx, "event name", ""),
            body: cx.new(|cx| CodeEditor::new("", Language::Text, cx)),
            payload_h: 0.0,
            vh: 800.0,
            save_msg_name: form::input(window, cx, "Name", ""),
            conn_name: form::input(window, cx, "Connection name", ""),
            ex_path: form::input(window, cx, "$.data.id", ""),
            ex_equals: form::input(window, cx, "value (optional)", ""),
            ex_secs: form::input(window, cx, "5", "5"),
            log,
            state: ConnState::Idle,
            session: None,
            generation: 0,
            saved: Vec::new(),
            files: Vec::new(),
            expect: Expect::default(),
            scopes: VariableScopes::default(),
            root: None,
            status: None,
            trusted: true,
            insecure_from_file: false,
        }
    }

    /// Variables from the active environment and the collection root, used
    /// for the next connect.
    pub fn set_context(
        &mut self,
        scopes: VariableScopes,
        root: Option<PathBuf>,
        trusted: bool,
        cx: &mut Context<Self>,
    ) {
        self.trusted = trusted;
        self.scopes = scopes;
        self.files = root.as_deref().map(model::list_saved).unwrap_or_default();
        self.root = root;
        cx.notify();
    }

    /// The line under the form (errors, hints).
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Connection state.
    pub fn state(&self) -> &ConnState {
        &self.state
    }

    /// The log pane (tests and screenshots).
    pub fn log_pane(&self) -> &Entity<LogPane> {
        &self.log
    }

    /// The message editor's text.
    #[cfg(test)]
    pub fn e2e_body(&self, cx: &gpui::App) -> String {
        self.body.read(cx).text()
    }

    /// Choose the protocol.
    pub fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.kind = kind;
        let lang = if kind == Kind::GraphQl {
            Language::GraphQl
        } else if self.fmt == 1 {
            Language::Json
        } else {
            Language::Text
        };
        self.body.update(cx, |e, cx| e.set_language(lang, cx));
        cx.notify();
    }

    /// Set the URL box.
    pub fn set_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.url, url, window, cx);
    }

    /// Replace the compose text.
    pub fn set_body(&mut self, text: &str, cx: &mut Context<Self>) {
        self.body.update(cx, |e, cx| e.set_text(text, cx));
    }

    /// Screenshot demo (`RIGEL_PROTOCOL_DEMO=1`): connect to a local echo
    /// server and send a few messages.
    pub fn demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(addr) = crate::exec::runtime().block_on(super::demo::ws_echo(700)) else {
            return;
        };
        self.set_url(&format!("ws://{addr}/stream"), window, cx);
        self.connect(cx);
        cx.spawn(async move |this, cx| {
            for (i, msg) in [
                r#"{"op":"subscribe","channel":"prices"}"#,
                "ping from rigel",
            ]
            .into_iter()
            .enumerate()
            {
                cx.background_executor()
                    .timer(Duration::from_millis(900 + 300 * i as u64))
                    .await;
                this.update(cx, |t, cx| {
                    t.set_body(msg, cx);
                    t.send(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn snapshot(&self, cx: &gpui::App) -> Form {
        Form {
            kind: self.kind,
            url: form::text(&self.url, cx),
            headers: form::text(&self.headers, cx),
            auth: self.auth,
            full_auth: self.full_auth.clone(),
            token: form::text(&self.token, cx),
            password: form::text(&self.password, cx),
            namespace: form::text(&self.namespace, cx),
            subprotocols: form::text(&self.subprotocols, cx),
            init_payload: form::text(&self.init_payload, cx),
            insecure: self.insecure,
            reconnect: self.reconnect,
        }
    }

    /// Connect with the current form.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if self.state.active() {
            return;
        }
        if self.insecure && self.insecure_from_file && !self.trusted {
            self.status = Some(SKIP_VERIFY_UNTRUSTED.into());
            cx.notify();
            return;
        }
        let form = self.snapshot(cx);
        let plan = match form.plan() {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.status = None;
        let secrets = form.secrets();
        self.log.update(cx, |l, _| l.set_secrets(secrets));
        self.generation += 1;
        let (session, rx) = session::start(plan, self.scopes.clone());
        self.session = Some(session);
        self.state = ConnState::Connecting;
        pump(cx, rx, |this: &mut Self, evs, cx| this.apply(evs, cx));
        // `apply` ignores events of older sessions through the generation
        // check on state changes; the pump of a closed session simply ends.
        cx.notify();
    }

    /// Close the connection.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.session {
            s.send(model::Cmd::Close);
        }
        cx.notify();
    }

    fn apply(&mut self, evs: Vec<Ev>, cx: &mut Context<Self>) -> bool {
        let mut lines = Vec::new();
        for ev in evs {
            match ev {
                Ev::Line(l) => {
                    if l.dir == Dir::Received && self.expect.feed(&l.body, now_ms()) {
                        lines.push(Line::info(self.expect.describe()));
                    }
                    lines.push(l);
                }
                Ev::State(st) => {
                    if !st.active() && st != ConnState::Idle {
                        self.session = None;
                    }
                    if let ConnState::Failed(why) = &st {
                        lines.push(Line::error(why.clone()));
                    }
                    self.state = st;
                }
            }
        }
        if !lines.is_empty() {
            self.log.update(cx, |l, cx| l.push_all(lines, cx));
        }
        cx.notify();
        true
    }

    /// Send the compose box.
    pub fn send(&mut self, cx: &mut Context<Self>) {
        let body = self.body.read(cx).text();
        let extra = form::text(&self.extra, cx);
        let cmd = match model::build_cmd(self.kind, FORMATS[self.fmt].1, &body, &extra) {
            Ok(c) => c,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        match &self.session {
            Some(s) if self.state == ConnState::Connected => {
                if !s.send(cmd) {
                    self.status = Some("The connection is closed".into());
                } else {
                    self.status = None;
                }
            }
            _ => self.status = Some("Connect first".into()),
        }
        cx.notify();
    }

    fn save_message(&mut self, cx: &mut Context<Self>) {
        let body = self.body.read(cx).text();
        if body.trim().is_empty() {
            self.status = Some("Nothing to save".into());
            cx.notify();
            return;
        }
        let mut name = form::text(&self.save_msg_name, cx).trim().to_owned();
        if name.is_empty() {
            name = format!("message {}", self.saved.len() + 1);
        }
        let extra = form::text(&self.extra, cx);
        let (format, event, body) = match self.kind {
            Kind::SocketIo => (MessageFormat::Json, Some(extra.trim().to_owned()), body),
            Kind::GraphQl => (MessageFormat::Text, None, body),
            _ => (FORMATS[self.fmt].1, None, body),
        };
        self.saved.push(SavedMessage {
            name,
            format,
            body,
            event,
        });
        self.status = None;
        cx.notify();
    }

    fn load_message(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.saved.get(ix).cloned() else {
            return;
        };
        self.fmt = FORMATS
            .iter()
            .position(|(_, f)| *f == m.format)
            .unwrap_or(0);
        self.body.update(cx, |e, cx| e.set_text(&m.body, cx));
        if let Some(ev) = &m.event {
            form::set_text(&self.extra, ev, window, cx);
        }
        cx.notify();
    }

    fn save_connection(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.status = Some("Open a collection to save connections".into());
            cx.notify();
            return;
        };
        let form = self.snapshot(cx);
        let name = {
            let n = form::text(&self.conn_name, cx);
            if n.trim().is_empty() {
                form.url.trim().to_owned()
            } else {
                n
            }
        };
        let conn = form.to_connection(&name, &self.saved);
        let dir = model::saved_dir(&root);
        let path = dir.join(format!("{}.req.toml", model::file_stem(&name)));
        let req = super::bind::request_from_conn(
            &rigel_model::Request::of_kind(&name, rigel_model::RequestKind::Websocket),
            &conn,
        );
        let res = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| rigel_model::fs::save_request(&path, &req).map_err(|e| e.to_string()));
        self.status = Some(match res {
            Ok(()) => format!("Saved {}", path.display()),
            Err(e) => format!("Could not save: {e}"),
        });
        self.files = model::list_saved(&root);
        cx.notify();
    }

    fn open_connection(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.files.get(ix).cloned() else {
            return;
        };
        let loaded = if path.to_string_lossy().ends_with(".req.toml") {
            rigel_workspace::load_request(&path)
                .map(|r| super::bind::conn_from_request(&r))
                .map_err(|e| e.to_string())
        } else {
            rigel_realtime::model::load(&path).map_err(|e| e.to_string())
        };
        let conn = match loaded {
            Ok(c) => c,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.apply_connection(&conn, window, cx);
    }

    /// Show a saved connection in the form.
    fn apply_connection(
        &mut self,
        conn: &rigel_realtime::model::RealtimeConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = Form::from_connection(conn);
        self.kind = f.kind;
        self.auth = f.auth;
        self.full_auth = f.full_auth;
        self.insecure = f.insecure;
        self.insecure_from_file = f.insecure;
        self.reconnect = f.reconnect;
        form::set_text(&self.url, &f.url, window, cx);
        form::set_text(&self.headers, &f.headers, window, cx);
        form::set_text(&self.token, &f.token, window, cx);
        form::set_text(&self.password, &f.password, window, cx);
        form::set_text(&self.namespace, &f.namespace, window, cx);
        form::set_text(&self.subprotocols, &f.subprotocols, window, cx);
        form::set_text(&self.conn_name, &conn.name, window, cx);
        self.saved = conn.messages.clone();
        self.set_kind(f.kind, cx);
    }

    fn start_expect(&mut self, cx: &mut Context<Self>) {
        let secs = match parse_num::<f64>(&form::text(&self.ex_secs, cx), "Timeout") {
            Ok(v) => v,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        match Expect::start(
            &form::text(&self.ex_path, cx),
            &form::text(&self.ex_equals, cx),
            secs,
            now_ms(),
        ) {
            Ok(e) => {
                let wait = e.deadline_ms.saturating_sub(now_ms()) + 40;
                self.expect = e;
                self.status = None;
                let line = Line::info(self.expect.describe());
                self.log.update(cx, |l, cx| l.push(line, cx));
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait))
                        .await;
                    this.update(cx, |t, cx| {
                        if t.expect.tick(now_ms()) {
                            let l = Line::new(Dir::Error, "expect", t.expect.describe());
                            t.log.update(cx, |p, cx| p.push(l, cx));
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }

    fn headers_field(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(field("Headers", boxed(&self.headers, p), p))
    }

    /// Use `auth` (from the item's Authorization tab) for the next connection.
    pub fn set_full_auth(&mut self, auth: &rigel_model::Auth) {
        self.full_auth = Some(auth.clone());
    }

    fn options_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap(s(8.));
        col = match self.kind {
            Kind::SocketIo => col.child(field("Namespace", boxed(&self.namespace, p), p)),
            Kind::WebSocket => col.child(field("Subprotocols", boxed(&self.subprotocols, p), p)),
            Kind::GraphQl => col.child(field(
                "connection_init payload",
                boxed(&self.init_payload, p),
                p,
            )),
            Kind::Sse => col,
        };
        col.child(
            div()
                .flex()
                .gap(s(14.))
                .child(toggle(
                    "rt-insecure",
                    "Skip TLS verification",
                    self.insecure,
                    p,
                    cx,
                    |this: &mut Self, cx| {
                        this.insecure = !this.insecure;
                        this.insecure_from_file = false;
                        cx.notify();
                    },
                ))
                .child(toggle(
                    "rt-reconnect",
                    "Reconnect",
                    self.reconnect,
                    p,
                    cx,
                    |this: &mut Self, cx| {
                        this.reconnect = !this.reconnect;
                        cx.notify();
                    },
                )),
        )
    }

    fn settings_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(heading("Connection", p))
            .child(self.headers_field(cx))
            .child(self.options_panel(cx))
    }

    fn compose_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let kind = self.kind;
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(heading("Message", p));
        if !kind.can_send() {
            return col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("SSE streams are receive-only."),
            );
        }
        match kind {
            Kind::WebSocket => {
                col = col.child(seg(
                    "rt-fmt",
                    &["Text", "JSON", "Hex", "Base64"],
                    self.fmt,
                    p,
                    cx,
                    |this: &mut Self, ix, cx| {
                        this.fmt = ix;
                        let lang = if ix == 1 {
                            Language::Json
                        } else {
                            Language::Text
                        };
                        this.body.update(cx, |e, cx| e.set_language(lang, cx));
                        cx.notify();
                    },
                ));
            }
            Kind::SocketIo => {
                col = col.child(field("Event", boxed(&self.extra, p), p));
            }
            Kind::GraphQl => {
                col = col.child(field("Variables (JSON)", boxed(&self.extra, p), p));
            }
            Kind::Sse => {}
        }
        let title = match kind {
            Kind::GraphQl => "Subscription",
            Kind::SocketIo => "Arguments (JSON)",
            _ => "Body",
        };
        col.child(label(title, p))
            .child(payload_box(
                "rt-body",
                &self.body,
                self.payload_h,
                self.vh,
                p,
                cx,
                |v: &mut Self, h| v.payload_h = h,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(
                        button(
                            "rt-send",
                            if kind == Kind::GraphQl {
                                "Subscribe"
                            } else {
                                "Send"
                            },
                            true,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                    )
                    .child(
                        div()
                            .w(s(110.))
                            .debug_selector(|| "rt-save-msg-name".into())
                            .child(boxed(&self.save_msg_name, p)),
                    )
                    .child(
                        button("rt-save-msg", "Save message", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.save_message(cx))),
                    ),
            )
    }

    fn saved_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap(s(4.));
        col = col.child(heading("Saved messages", p));
        if self.saved.is_empty() {
            return col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("None yet. Write a message and press Save message."),
            );
        }
        for (ix, m) in self.saved.iter().enumerate() {
            let sub = m.event.clone().unwrap_or_else(|| format!("{:?}", m.format));
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .h(s(24.))
                    .child(
                        crate::ui::id_div(("rt-msg", ix))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .hover(move |st| st.text_color(p.c(p.accent)))
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.load_message(ix, w, cx)),
                            )
                            .child(format!("{}  ", m.name))
                            .child(
                                div()
                                    .text_color(p.c(p.faint))
                                    .text_size(s(font::XS))
                                    .child(sub),
                            ),
                    )
                    .child(
                        div()
                            .id(("rt-msg-del", ix))
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .hover(move |st| st.text_color(p.c(p.err)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if ix < this.saved.len() {
                                    this.saved.remove(ix);
                                }
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            );
        }
        col
    }

    fn files_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(4.))
            .child(heading("Saved connections", p));
        for (ix, f) in self.files.iter().enumerate() {
            let name = f
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .trim_end_matches(".ws.toml")
                .to_owned();
            col = col.child(
                div()
                    .id(("rt-file", ix))
                    .h(s(22.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .hover(move |st| st.text_color(p.c(p.accent)))
                    .on_click(cx.listener(move |this, _, w, cx| this.open_connection(ix, w, cx)))
                    .child(name),
            );
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap(s(6.))
                .child(div().flex_1().child(boxed(&self.conn_name, p)))
                .child(
                    button("rt-save-conn", "Save connection", false, p)
                        .on_click(cx.listener(|this, _, _, cx| this.save_connection(cx))),
                ),
        )
    }

    fn expect_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let (txt, color) = match &self.expect.status {
            ExpectStatus::Idle => (String::new(), p.c(p.faint)),
            ExpectStatus::Waiting => (self.expect.describe(), p.c(p.warn)),
            ExpectStatus::Passed => (self.expect.describe(), p.c(p.ok)),
            ExpectStatus::Failed(_) => (self.expect.describe(), p.c(p.err)),
        };
        div()
            .flex()
            .flex_col()
            .gap(s(4.))
            .child(heading("Expect a message", p))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(s(6.))
                    .child(
                        div()
                            .flex_1()
                            .child(field("JSONPath", boxed(&self.ex_path, p), p)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(field("Equals", boxed(&self.ex_equals, p), p)),
                    )
                    .child(
                        div()
                            .w(s(46.))
                            .child(field("Secs", boxed(&self.ex_secs, p), p)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button("rt-expect", "Expect", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.start_expect(cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(txt),
                    ),
            )
    }
}

impl Render for RealtimeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.vh = window.viewport_size().height.into();
        let p = pal(cx);
        let kind_ix = Kind::ALL.iter().position(|k| *k == self.kind).unwrap_or(0);
        let connected = self.state.active();
        let top = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .h(s(44.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(seg(
                "rt-kind",
                &Kind::ALL.map(Kind::name),
                kind_ix,
                p,
                cx,
                |this: &mut Self, ix, cx| this.set_kind(Kind::ALL[ix], cx),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "rt-url".into())
                    .child(boxed(&self.url, p)),
            )
            .child(if connected {
                button("rt-disconnect", "Disconnect", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx)))
            } else {
                button("rt-connect", "Connect", true, p)
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
            })
            .child(state_pill(&self.state, p));

        let status = self
            .status
            .clone()
            .map(|t| div().text_size(s(font::S)).text_color(p.c(p.err)).child(t));
        let left = div()
            .id("rt-left")
            .flex()
            .flex_col()
            .gap(s(14.))
            .w(s(400.))
            .flex_none()
            .p(s(12.))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(p.c(p.border))
            .child(self.settings_panel(cx))
            .child(self.compose_panel(cx))
            .children(status)
            .child(self.saved_panel(cx))
            .child(self.expect_panel(cx))
            .child(self.files_panel(cx));

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(top)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(left)
                    .child(div().flex_1().min_w_0().child(self.log.clone())),
            )
    }
}
