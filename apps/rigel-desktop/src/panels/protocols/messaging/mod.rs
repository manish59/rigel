//! Messaging window: Redis, MQTT, AMQP, NATS, SQS, SNS, Pub/Sub and Service
//! Bus. Per-source connection fields, a publish form, a live subscribe log
//! (cloud queues instead get "Receive N", which releases what it reads at
//! once: ADR 0024) and, for Redis, a command console that is read-only unless
//! writes are allowed.

mod bound;
pub mod demo;
pub mod keys;
pub mod model;
pub mod session;
mod tab;
mod watch;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_messaging::PayloadFormat;
use rigel_script::VariableScopes;
use tokio::sync::mpsc::unbounded_channel;

use self::model::{Form, Source};
use super::conn_panel::{ConnEvent, ConnPanel};
use super::connections::{OpenError, Scope};
use super::form::{
    self, boxed, button, cell, field, payload_box, seg, seg_sized, state_pill, toggle,
};
use super::logpane::LogPane;
use super::model::{ConnState, Dir, Ev, Line, leftover_vars, unresolved_error};
use super::pump::pump;
use super::tab::Tone;
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::widgets::editor::CodeEditor;
use rigel_app_core::editor::Language;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Publish,
    Subscribe,
    Console,
}

fn tabs_for(src: Source) -> Vec<(&'static str, Tab)> {
    let mut tabs = vec![("Publish", Tab::Publish)];
    if src.can_subscribe() {
        let name = if src.receives_on_demand() {
            "Receive"
        } else {
            "Subscribe"
        };
        tabs.push((name, Tab::Subscribe));
    }
    if src == Source::Redis {
        tabs.push(("Console", Tab::Console));
    }
    tabs
}

const FORMATS: [(&str, PayloadFormat); 3] = [
    ("Text", PayloadFormat::Text),
    ("JSON", PayloadFormat::Json),
    ("Base64", PayloadFormat::Base64),
];

/// The Messaging view entity.
pub struct MessagingView {
    source: Source,
    tab: Tab,
    addr: Entity<InputState>,
    user: Entity<InputState>,
    secret: Entity<InputState>,
    extra: Entity<InputState>,
    target: Entity<InputState>,
    sub: Entity<InputState>,
    payload: Entity<CodeEditor>,
    /// Height of the payload editor (0: default) and the window height.
    payload_h: f32,
    vh: f32,
    headers: Entity<InputState>,
    console: Entity<InputState>,
    tls: bool,
    /// A loaded item the screen cannot run (unknown source scheme): why. Publish and
    /// Wait stay off until the source is chosen again.
    blocked: Option<String>,
    insecure: bool,
    /// `insecure` came from a saved file and the user has not chosen it since.
    insecure_from_file: bool,
    /// Workspace trust (true outside a workspace).
    trusted: bool,
    qos: usize,
    format: usize,
    allow_writes: bool,
    state: ConnState,
    status: Option<String>,
    subscribing: bool,
    abort: Option<session::Subscription>,
    /// A cloud queue "Receive N" is running.
    receiving: bool,
    /// How many messages "Receive" reads (cloud queues).
    count: Entity<InputState>,
    scopes: VariableScopes,
    log: Entity<LogPane>,
    sent: Entity<LogPane>,
    out: Entity<LogPane>,
    _enter: Subscription,
    /// Shown in an editor tab: the target lives in the request bar.
    hosted: bool,
    /// Active sub-tab id when hosted (the primary action follows it).
    pub(in crate::panels::protocols) sub_tab: &'static str,
    /// Response view the hosting tab should switch to (taken once).
    pub(in crate::panels::protocols) resp_goto: Option<&'static str>,
    /// Result of the last one-shot publish, shown while not subscribed.
    outcome: Option<(String, Tone)>,
    /// Named connections of the collection (picker, sign-in, New connection form).
    pub conn: Entity<ConnPanel>,
    _conn_sub: Subscription,
    /// Collection, environment, production and trust.
    scope: Scope,
    /// A publish waits for the typed production confirmation.
    confirming: bool,
    /// The confirmation was typed: the next publish goes out (once).
    confirmed: bool,
    /// The confirmation is for a console command that writes, not a publish.
    confirm_console: bool,
    confirm: Entity<InputState>,
    /// "Watch from now": listen while sending and show what arrives.
    watch: bool,
    /// Redis keys and patterns to read, and to compare before and after a send.
    watch_keys: Entity<InputState>,
    /// Key changes around the last send (Redis).
    changes: Entity<LogPane>,
    /// The keys last read on the Keys tab.
    key_rows: Vec<keys::KeyInfo>,
    /// A read of the keys is running.
    reading_keys: bool,
    /// Result line of the last key read.
    key_note: Option<String>,
    /// The merged "What happened" list, rebuilt only when a log changes.
    happened: crate::panels::response::happened::Cache,
    /// Set when the listener of a watched send is connected.
    watch_ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl MessagingView {
    /// Create an idle Messaging view.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pane = |id, hint: (&str, &str), window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| LogPane::new(id, tz_offset_min, hint, window, cx))
        };
        let log = pane(
            "msg-log",
            (
                "Not subscribed",
                "Fill in the connection, enter what to listen on and press Start. Messages are read without being acknowledged or deleted.",
            ),
            window,
            cx,
        );
        let sent = pane(
            "msg-sent",
            ("Nothing published yet", "Results of Publish appear here."),
            window,
            cx,
        );
        let out = pane(
            "msg-out",
            (
                "Console is read-only",
                "Commands that change data need Allow writes. Try: INFO server, KEYS *, GET key.",
            ),
            window,
            cx,
        );
        let changes = pane(
            "msg-changes",
            (
                "No key changes yet",
                "Name keys or patterns in Watch keys, then publish. What changed shows here.",
            ),
            window,
            cx,
        );
        log.update(cx, |l, _| l.set_one_way());
        sent.update(cx, |l, _| l.set_one_way());
        changes.update(cx, |l, _| l.set_one_way());
        let console = form::input(window, cx, "GET key", "");
        let enter = cx.subscribe(&console, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.run_console(cx);
            }
        });
        let conn = cx.new(|cx| {
            ConnPanel::new(
                rigel_model::connection::Family::Messaging,
                vec!["redis"],
                window,
                cx,
            )
        });
        let conn_sub = cx.subscribe(&conn, |this: &mut Self, _, ev: &ConnEvent, cx| {
            if *ev == ConnEvent::Changed {
                this.status = None;
                cx.notify();
            }
        });
        let mut v = MessagingView {
            conn,
            _conn_sub: conn_sub,
            scope: Scope {
                trusted: false,
                ..Default::default()
            },
            blocked: None,
            confirming: false,
            confirmed: false,
            confirm_console: false,
            confirm: form::input(window, cx, "", ""),
            source: Source::Redis,
            tab: Tab::Publish,
            addr: form::input(window, cx, "", ""),
            user: form::input(window, cx, "", ""),
            secret: form::secret(window, cx, ""),
            extra: form::input(window, cx, "", ""),
            target: form::input(window, cx, "", ""),
            sub: form::input(window, cx, "", ""),
            payload: cx.new(|cx| CodeEditor::new("", Language::Text, cx)),
            payload_h: 0.0,
            vh: 800.0,
            headers: form::area(window, cx, "name: value (headers, attributes)", "", 2),
            console,
            tls: false,
            insecure: false,
            insecure_from_file: false,
            trusted: false,
            qos: 0,
            format: 0,
            allow_writes: false,
            state: ConnState::Idle,
            status: None,
            subscribing: false,
            abort: None,
            receiving: false,
            count: form::input(window, cx, &model::DEFAULT_RECEIVE.to_string(), ""),
            scopes: VariableScopes::default(),
            log,
            sent,
            out,
            _enter: enter,
            hosted: false,
            sub_tab: "message",
            resp_goto: None,
            outcome: None,
            watch: false,
            watch_keys: form::input(window, cx, "cart:1, session:*", ""),
            changes,
            key_rows: Vec::new(),
            reading_keys: false,
            key_note: None,
            watch_ready: Default::default(),
            happened: Default::default(),
        };
        v.relabel(window, cx);
        v
    }

    /// The hosting tab switched to sub-tab `id`.
    pub(in crate::panels::protocols) fn set_sub_tab(&mut self, id: &'static str) {
        self.sub_tab = id;
        match id {
            "message" => self.tab = Tab::Publish,
            "subscribe" => self.tab = Tab::Subscribe,
            "console" => self.tab = Tab::Console,
            _ => {}
        }
    }

    /// A problem to show under the request bar.
    pub(in crate::panels::protocols) fn notice(&self) -> Option<String> {
        self.status.clone()
    }

    /// Result of the last publish (`None` before the first one).
    pub(in crate::panels::protocols) fn outcome(&self) -> Option<&(String, Tone)> {
        self.outcome.as_ref()
    }

    /// Stop with an error instead of sending when a `{{variable}}` of the
    /// resolved form is not set. `true` when it is safe to go on.
    fn check_vars(&mut self, f: &model::Form, cx: &mut Context<Self>) -> bool {
        let left = leftover_vars(&[
            &f.addr, &f.user, &f.secret, &f.extra, &f.target, &f.sub, &f.headers,
        ]);
        match unresolved_error(&left) {
            Some(e) => {
                self.status = Some(e);
                cx.notify();
                false
            }
            None => true,
        }
    }

    /// Variables of the active environment, applied to every field.
    pub fn set_context(&mut self, scopes: VariableScopes, trusted: bool) {
        self.scopes = scopes;
        self.trusted = trusted;
    }

    /// The collection, environment (production or not) and trust; the connection picker
    /// lists the collection's connections for the active environment.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scopes = scope.scopes.clone();
        self.trusted = scope.trusted;
        self.scope = scope.clone();
        self.conn.update(cx, |c, cx| c.set_scope(scope, cx));
    }

    /// Re-read the collection's connection files.
    pub fn refresh_connections(&mut self, cx: &mut Context<Self>) {
        self.conn.update(cx, |c, cx| c.reload(cx));
    }

    /// The form to connect with: the chosen named connection (resolved: variables, keychain)
    /// or the item's own fields. `None` (with the reason shown) when it cannot be used.
    fn conn_form(&mut self, cx: &mut Context<Self>) -> Option<Form> {
        if let Some(why) = self.blocked.clone() {
            self.status = Some(why);
            cx.notify();
            return None;
        }
        let mut f = self.form(cx);
        // `mut`: a named connection's settings are laid over the form.
        let kind = super::bind::scheme(self.source);
        let Some(resolved) = self.conn.read(cx).resolve(kind) else {
            return Some(f);
        };
        let err = match resolved {
            Ok(r) => match f.apply_connection(&r.table) {
                Ok(()) => {
                    if let Some(w) = r.warnings.first() {
                        self.status = Some(w.clone());
                    }
                    return Some(f);
                }
                Err(e) => e,
            },
            Err(OpenError::SignIn(_)) => {
                let title = self
                    .conn
                    .read(cx)
                    .sign_in_title()
                    .unwrap_or_else(|| "Sign in".into());
                format!("{title}: open the Connection tab and enter your credentials")
            }
            Err(OpenError::Other(e)) => e,
        };
        self.status = Some(err);
        cx.notify();
        None
    }

    /// `true` when publishing may go ahead: not production, or the typed confirmation
    /// matched. Otherwise the confirmation box is shown.
    fn production_ok(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.scope.production || self.confirmed {
            self.confirmed = false;
            return true;
        }
        self.confirming = true;
        self.status = Some(format!(
            "Production environment: type {} below to {}",
            self.scope.env.clone().unwrap_or_default(),
            if self.confirm_console {
                "run this write"
            } else {
                "publish"
            }
        ));
        cx.notify();
        false
    }

    /// The typed confirmation was accepted: publish once.
    fn confirm_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.scope.env.clone().unwrap_or_default();
        if !super::connections::confirm_matches(&form::text(&self.confirm, cx), &env) {
            return;
        }
        form::set_text(&self.confirm, "", window, cx);
        self.confirming = false;
        self.confirmed = true;
        self.status = None;
        if std::mem::take(&mut self.confirm_console) {
            self.run_console(cx);
        } else {
            self.publish(cx);
        }
    }

    fn confirm_box(&mut self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.confirming {
            return None;
        }
        let p = pal(cx);
        let env = self.scope.env.clone().unwrap_or_default();
        let ok = super::connections::confirm_matches(&form::text(&self.confirm, cx), &env);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(8.))
                .p(s(12.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.err))
                        .child(if self.confirm_console {
                            "Write to a production environment"
                        } else {
                            "Publish to a production environment"
                        }),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "This changes real data in {env}. Type {env} to confirm."
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(div().w(s(240.)).child(boxed(&self.confirm, p)))
                        .child(
                            button("msg-confirm-publish", "Publish", ok, p)
                                .when(!ok, |d| d.opacity(0.45))
                                .on_click(cx.listener(|t, _, w, cx| t.confirm_publish(w, cx))),
                        )
                        .child(button("msg-confirm-cancel", "Cancel", false, p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.confirming = false;
                                t.status = None;
                                cx.notify();
                            }),
                        )),
                ),
        )
    }

    /// False (with the reason shown) when an untrusted saved item asks to skip
    /// certificate checks and the user has not chosen that themselves.
    fn tls_allowed(&mut self, cx: &mut Context<Self>) -> bool {
        if self.insecure && self.insecure_from_file && !self.trusted {
            self.status = Some(crate::panels::protocols::realtime::SKIP_VERIFY_UNTRUSTED.into());
            cx.notify();
            return false;
        }
        true
    }

    /// Connection state.
    pub fn state(&self) -> &ConnState {
        &self.state
    }

    /// The status line and whether the production confirmation is showing (tests).
    #[cfg(test)]
    pub fn status_and_confirming(&self) -> (Option<String>, bool) {
        (self.status.clone(), self.confirming)
    }

    /// Type the production confirmation and accept it (tests).
    #[cfg(test)]
    pub fn type_confirmation(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.confirm, text, window, cx);
        self.confirm_publish(window, cx);
    }

    /// The subscribe log.
    pub fn log_pane(&self) -> &Entity<LogPane> {
        &self.log
    }

    /// The console output pane.
    pub fn console_pane(&self) -> &Entity<LogPane> {
        &self.out
    }

    /// Turn the console's Allow writes on or off (tests).
    #[cfg(test)]
    pub fn set_allow_writes(&mut self, on: bool) {
        self.allow_writes = on;
    }

    /// Set the console line.
    pub fn set_console(&mut self, c: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.console, c, window, cx);
    }

    /// Choose the source and relabel the fields.
    pub fn set_source(&mut self, src: Source, window: &mut Window, cx: &mut Context<Self>) {
        self.blocked = None;
        if self.source != src {
            self.stop(cx);
        }
        self.source = src;
        let kind = super::bind::scheme(src);
        self.conn.update(cx, |c, cx| c.set_kinds(vec![kind], cx));
        if !src.can_subscribe() && self.tab == Tab::Subscribe {
            self.tab = Tab::Publish;
        }
        if src != Source::Redis && self.tab == Tab::Console {
            self.tab = Tab::Publish;
        }
        self.relabel(window, cx);
        cx.notify();
    }

    fn relabel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let l = self.source.labels();
        for (e, hint) in [
            (&self.addr, l.addr),
            (&self.user, l.user),
            (&self.secret, l.secret),
            (&self.extra, l.extra),
            (&self.target, l.target),
            (&self.sub, l.sub),
        ] {
            let hint = hint.to_owned();
            e.update(cx, |st, cx| st.set_placeholder(hint, window, cx));
        }
    }

    /// Set the address box.
    pub fn set_addr(&mut self, a: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.addr, a, window, cx);
    }

    /// Set the publish target and subscribe target.
    pub fn set_targets(
        &mut self,
        publish: &str,
        subscribe: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        form::set_text(&self.target, publish, window, cx);
        form::set_text(&self.sub, subscribe, window, cx);
    }

    /// Set the payload text.
    pub fn set_payload(&mut self, p: &str, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        self.payload.update(cx, |e, cx| {
            e.set_language(form::language_for(p), cx);
            e.set_text(p, cx);
        });
    }

    pub(in crate::panels::protocols) fn form(&self, cx: &gpui::App) -> Form {
        let mut f = Form::new(self.source);
        f.addr = form::text(&self.addr, cx);
        f.user = form::text(&self.user, cx);
        f.secret = form::text(&self.secret, cx);
        f.extra = form::text(&self.extra, cx);
        f.tls = self.tls;
        f.insecure = self.insecure;
        f.trusted = self.trusted;
        f.target = form::text(&self.target, cx);
        f.sub = form::text(&self.sub, cx);
        if f.sub.trim().is_empty() {
            // Listen where the item publishes unless told otherwise.
            f.sub = f.target.clone();
        }
        f.payload = self.payload.read(cx).text();
        f.headers = form::text(&self.headers, cx);
        f.format = FORMATS[self.format].1;
        f.qos = u8::try_from(self.qos).unwrap_or(0);
        let scopes = self.scopes.clone();
        f.resolve(&|t| rigel_engine::interpolate(t, &scopes));
        f
    }

    fn arm_secrets(&mut self, f: &Form, cx: &mut Context<Self>) {
        let secrets = f.secrets();
        for pane in [&self.log, &self.sent, &self.out, &self.changes] {
            let s = secrets.clone();
            pane.update(cx, |l, _| l.set_secrets(s));
        }
    }

    /// Start a live subscription. Cloud queues are never watched: this runs
    /// one "Receive N" instead.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.source.receives_on_demand() {
            self.receive(cx);
            return;
        }
        if self.subscribing || !self.tls_allowed(cx) {
            return;
        }
        let Some(f) = self.conn_form(cx) else {
            return;
        };
        self.arm_secrets(&f, cx);
        if !f.source.can_subscribe() {
            self.status = Some("SNS is publish only".into());
            cx.notify();
            return;
        }
        if !self.check_vars(&f, cx) {
            return;
        }
        self.status = None;
        let (tx, rx) = unbounded_channel();
        let note = format!("listening on {}", f.sub.trim());
        self.watch_ready = Default::default();
        self.abort = Some(session::start_subscribe(f, tx));
        self.subscribing = true;
        self.state = ConnState::Connecting;
        self.resp_goto = Some("Received");
        self.log.update(cx, |l, cx| l.push(Line::info(note), cx));
        pump(cx, rx, |t: &mut Self, evs, cx| t.apply(evs, cx));
        cx.notify();
    }

    /// "Receive N" on a cloud queue (SQS, Pub/Sub, Service Bus): read up to N
    /// messages into Received, then release them all at once. Never deletes.
    pub fn receive(&mut self, cx: &mut Context<Self>) {
        if self.receiving || !self.tls_allowed(cx) {
            return;
        }
        let Some(f) = self.conn_form(cx) else {
            return;
        };
        self.arm_secrets(&f, cx);
        if !f.source.receives_on_demand() {
            return;
        }
        if !self.check_vars(&f, cx) {
            return;
        }
        let n = match model::receive_count(&form::text(&self.count, cx)) {
            Ok(n) => n,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.status = None;
        self.receiving = true;
        self.resp_goto = Some("Received");
        let (src, from) = (f.source, f.sub.trim().to_owned());
        let note = format!("receiving up to {n} message(s) from {from}");
        self.log.update(cx, |l, cx| l.push(Line::info(note), cx));
        let job = session::receive_job(f, n);
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                t.receiving = false;
                let lines = match r {
                    Ok(b) => {
                        t.outcome = Some(if b.release_error.is_some() {
                            ("Release failed".into(), Tone::Err)
                        } else {
                            (format!("Received {}", b.messages.len()), Tone::Ok)
                        });
                        session::browse_lines(src, &from, &b)
                    }
                    Err(e) => {
                        t.outcome = Some(("Receive failed".into(), Tone::Err));
                        vec![Line::error(e)]
                    }
                };
                t.log.update(cx, |l, cx| l.push_all(lines, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Stop the subscription.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.abort.take() {
            a.stop();
        }
        if self.subscribing {
            self.subscribing = false;
            self.state = ConnState::Closed("stopped".into());
            cx.notify();
        }
    }

    fn apply(&mut self, evs: Vec<Ev>, cx: &mut Context<Self>) -> bool {
        let mut lines = Vec::new();
        for ev in evs {
            match ev {
                Ev::Line(l) => lines.push(l),
                Ev::State(ConnState::Failed(e)) => {
                    self.subscribing = false;
                    self.state = ConnState::Failed(e.clone());
                    lines.push(Line::error(e));
                }
                Ev::State(st) => {
                    if st == ConnState::Connected {
                        self.watch_ready
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    self.state = st;
                }
            }
        }
        if !lines.is_empty() {
            self.log.update(cx, |l, cx| l.push_all(lines, cx));
        }
        cx.notify();
        self.subscribing
    }

    /// Publish from the form.
    pub fn publish(&mut self, cx: &mut Context<Self>) {
        if !self.tls_allowed(cx) {
            return;
        }
        let Some(f) = self.conn_form(cx) else {
            return;
        };
        self.arm_secrets(&f, cx);
        if !self.check_vars(&f, cx) {
            return;
        }
        if !self.production_ok(cx) {
            return;
        }
        let ready = match self.begin_watch(cx) {
            watch::Watching::Refused => return,
            watch::Watching::Started(flag) => Some(flag),
            watch::Watching::Off | watch::Watching::Running => None,
        };
        self.status = None;
        self.outcome = Some(("Publishing…".into(), Tone::Warn));
        self.resp_goto = Some(if self.subscribing { "Received" } else { "Sent" });
        let sent = Line::new(Dir::Sent, f.target.clone(), f.payload.clone());
        self.sent.update(cx, |l, cx| l.push(sent, cx));
        let patterns = self.watched_patterns(cx);
        let job = self.send_job(f, patterns, ready);
        cx.spawn(async move |this, cx| {
            let (r, diff) = job.await.unwrap_or_else(|e| (Err(e.to_string()), None));
            this.update(cx, |t, cx| {
                let line = match r {
                    Ok(m) => {
                        t.outcome = Some(("Published".into(), Tone::Ok));
                        Line::info(m)
                    }
                    Err(e) => {
                        t.outcome = Some(("Publish failed".into(), Tone::Err));
                        Line::error(e)
                    }
                };
                t.sent.update(cx, |l, cx| l.push(line, cx));
                if let Some(d) = diff {
                    t.show_changes(d, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Run the console line (Redis). Blocked unless it only reads or writes are allowed.
    pub fn run_console(&mut self, cx: &mut Context<Self>) {
        if !self.tls_allowed(cx) {
            return;
        }
        let line = form::text(&self.console, cx);
        let Some(f) = self.conn_form(cx) else {
            return;
        };
        self.arm_secrets(&f, cx);
        let args = match model::split_args(&line) {
            Ok(a) => a,
            Err(e) => {
                self.out.update(cx, |l, cx| l.push(Line::error(e), cx));
                return;
            }
        };
        let echo = Line::new(Dir::Sent, "redis", line.trim().to_owned());
        self.out.update(cx, |l, cx| l.push(echo, cx));
        if let Err(e) = model::guard(&args, self.allow_writes) {
            self.out.update(cx, |l, cx| l.push(Line::error(e), cx));
            return;
        }
        // A write in production asks for the typed environment name first, like a publish.
        if model::guard(&args, false).is_err() {
            self.confirm_console = !self.confirmed;
            if !self.production_ok(cx) {
                return;
            }
            self.confirm_console = false;
        }
        let job = runtime().spawn(session::redis_command(f, args));
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                let line = match r {
                    Ok(v) => Line::new(Dir::Received, "reply", model::reply_text(&v)),
                    Err(e) => Line::error(e),
                };
                t.out.update(cx, |l, cx| l.push(line, cx));
            })
            .ok();
        })
        .detach();
    }

    /// Screenshot demo: start a local NATS server, subscribe and publish.
    /// A loaded cloud queue item runs one "Receive N" instead (its endpoint
    /// points at an emulator).
    pub fn demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.receives_on_demand() {
            self.tab = Tab::Subscribe;
            self.receive(cx);
            return;
        }
        let Ok(addr) = runtime().block_on(demo::nats_server(700)) else {
            return;
        };
        self.set_source(Source::Nats, window, cx);
        self.set_addr(&addr.to_string(), window, cx);
        self.set_targets("demo.orders", "demo.>", window, cx);
        self.set_payload(r#"{"order":1042,"status":"paid"}"#, window, cx);
        self.format = 1;
        self.tab = Tab::Subscribe;
        self.start(cx);
        cx.spawn(async move |this, cx| {
            for _ in 0..2 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                if this.update(cx, |t, cx| t.publish(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn source_chips(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut row = div()
            .flex()
            .flex_none()
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .overflow_hidden();
        for (ix, src) in Source::ALL.into_iter().enumerate() {
            let on = src == self.source;
            row = row.child(
                crate::ui::id_div(("msg-source", ix))
                    .px(s(9.))
                    .h(s(24.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(if on { p.c(p.on_accent) } else { p.c(p.muted) })
                    .when(on, |d| d.bg(p.c(p.accent)))
                    .hover(move |st| if on { st } else { st.bg(p.c(p.raised)) })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.set_source(src, window, cx)),
                    )
                    .child(src.name()),
            );
        }
        row
    }

    fn conn_fields(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let named = self.conn.read(cx).selected().is_some();
        let picker = div().child(self.conn.clone());
        if named {
            return div().flex().flex_col().gap(s(8.)).child(picker);
        }
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(picker)
            .child(self.inline_fields(cx))
    }

    fn inline_fields(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let l = self.source.labels();
        let col = |caption: &str, e: &Entity<InputState>| field(caption, boxed(e, p), p);
        let mut row = div()
            .flex()
            .flex_col()
            .gap(s(12.))
            .max_w(s(640.))
            .child(col("Address", &self.addr));
        if !l.user.is_empty() {
            row = row.child(col("User", &self.user));
        }
        if !l.secret.is_empty() {
            row = row.child(col("Secret", &self.secret));
        }
        if !l.extra.is_empty() {
            row = row.child(col("Option", &self.extra));
        }
        if matches!(
            self.source,
            Source::Mqtt | Source::Amqp | Source::Nats | Source::Redis
        ) {
            row = row
                .child(toggle(
                    "msg-tls",
                    "TLS",
                    self.tls,
                    p,
                    cx,
                    |t: &mut Self, cx| {
                        t.tls = !t.tls;
                        cx.notify();
                    },
                ))
                .child(toggle(
                    "msg-insecure",
                    "Skip verify",
                    self.insecure,
                    p,
                    cx,
                    |t: &mut Self, cx| {
                        t.insecure = !t.insecure;
                        t.insecure_from_file = false;
                        cx.notify();
                    },
                ));
        }
        row
    }

    fn publish_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let fmt = FORMATS.map(|(n, _)| n);
        let hosted = self.hosted;
        let mut top = div()
            .flex()
            .flex_none()
            .gap(s(12.))
            .when(!hosted, |d| {
                d.child(cell("Publish to", None, boxed(&self.target, p), p))
            })
            .child(cell(
                "Format",
                Some(220.),
                seg_sized(
                    "msg-format",
                    &fmt,
                    self.format,
                    form::CTRL_H - 2.0,
                    p,
                    cx,
                    |t: &mut Self, ix, cx| {
                        t.format = ix;
                        cx.notify();
                    },
                ),
                p,
            ));
        if self.source == Source::Mqtt {
            top = top.child(cell(
                "QoS",
                Some(120.),
                seg_sized(
                    "msg-qos",
                    &["0", "1", "2"],
                    self.qos,
                    form::CTRL_H - 2.0,
                    p,
                    cx,
                    |t: &mut Self, ix, cx| {
                        t.qos = ix;
                        cx.notify();
                    },
                ),
                p,
            ));
        }
        let confirm = self.confirm_box(cx);
        div()
            .flex()
            .flex_col()
            .when(!hosted, |d| d.size_full())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(s(10.))
                    .p(s(if hosted { 4. } else { 12. }))
                    .when(!hosted, |d| d.border_b_1().border_color(p.c(p.border)))
                    .children(confirm)
                    .child(top)
                    .child(field(
                        "Payload",
                        payload_box(
                            "msg-payload",
                            &self.payload,
                            self.payload_h,
                            self.vh,
                            p,
                            cx,
                            |v: &mut Self, h| v.payload_h = h,
                        ),
                        p,
                    ))
                    .child(field("Headers", boxed(&self.headers, p), p))
                    .child(self.watch_controls(cx))
                    .when(!hosted, |d| {
                        d.child(
                            div().flex().child(
                                button("msg-publish", "Publish", true, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.publish(cx))),
                            ),
                        )
                    }),
            )
            .when(!hosted, |d| {
                d.child(div().flex_1().min_h_0().child(self.sent.clone()))
            })
    }

    /// Cloud queues: "Receive N" with the dead-letter warning, instead of a watch.
    fn receive_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let hosted = self.hosted;
        let n = model::receive_count(&form::text(&self.count, cx)).ok();
        let caption = match (self.receiving, n) {
            (true, _) => "Receiving…".to_owned(),
            (false, Some(n)) => format!("Receive {n}"),
            (false, None) => "Receive".to_owned(),
        };
        let hint = if self.receiving {
            "Reading messages; they are released as soon as they are shown.".to_owned()
        } else {
            format!(
                "Press Receive ({}↵) to read up to N messages once. Nothing is watched or deleted.",
                crate::ui::mod_key()
            )
        };
        div()
            .flex()
            .flex_col()
            .when(!hosted, |d| d.size_full())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_end()
                    .gap(s(12.))
                    .p(s(if hosted { 4. } else { 12. }))
                    .when(!hosted, |d| d.border_b_1().border_color(p.c(p.border)))
                    .child(cell(
                        self.source.receive_caption(),
                        None,
                        boxed(&self.sub, p),
                        p,
                    ))
                    .child(cell("Messages (N)", Some(90.), boxed(&self.count, p), p))
                    .when(!hosted, |d| {
                        d.child(
                            button("msg-receive", &caption, !self.receiving, p)
                                .on_click(cx.listener(|this, _, _, cx| this.receive(cx))),
                        )
                    }),
            )
            .child(
                div()
                    .id("msg-receive-warning")
                    .mx(s(if hosted { 4. } else { 12. }))
                    .mt(s(8.))
                    .px(s(8.))
                    .py(s(6.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.warn))
                    .text_size(s(font::S))
                    .text_color(p.c(p.warn))
                    .child(self.source.receive_warning()),
            )
            .child(
                div()
                    .mx(s(if hosted { 4. } else { 12. }))
                    .my(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(hint),
            )
            .when(!hosted, |d| {
                d.child(div().flex_1().min_h_0().child(self.log.clone()))
            })
    }

    fn subscribe_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        if self.source.receives_on_demand() {
            return self.receive_tab(cx);
        }
        let p = pal(cx);
        let hosted = self.hosted;
        let hint = if self.subscribing {
            format!(
                "Listening. Messages appear in Received below; press Stop ({}↵) to end.",
                crate::ui::mod_key()
            )
        } else {
            format!(
                "Press Subscribe ({}↵) to start listening. Messages are read without being acknowledged or deleted.",
                crate::ui::mod_key()
            )
        };
        div()
            .flex()
            .flex_col()
            .when(!hosted, |d| d.size_full())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_end()
                    .gap(s(12.))
                    .p(s(if hosted { 4. } else { 12. }))
                    .when(!hosted, |d| d.border_b_1().border_color(p.c(p.border)))
                    .child(cell("Listen on", None, boxed(&self.sub, p), p))
                    .when(!hosted, |d| {
                        d.child(if self.subscribing {
                            button("msg-stop", "Stop", false, p)
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                        } else {
                            button("msg-start", "Start", true, p)
                                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
                        })
                    }),
            )
            .when(hosted, |d| {
                d.child(
                    div()
                        .mt(s(10.))
                        .mx(s(4.))
                        .pt(s(10.))
                        .border_t_1()
                        .border_color(p.c(p.hairline))
                        .text_size(s(font::S))
                        .text_color(if self.subscribing {
                            p.c(p.ok)
                        } else {
                            p.c(p.muted)
                        })
                        .child(hint),
                )
            })
            .when(!hosted, |d| {
                d.child(div().flex_1().min_h_0().child(self.log.clone()))
            })
    }

    fn console_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(s(8.))
                    .p(s(12.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex_1()
                            .child(field("Command", boxed(&self.console, p), p)),
                    )
                    .child(toggle(
                        "msg-writes",
                        "Allow writes",
                        self.allow_writes,
                        p,
                        cx,
                        |t: &mut Self, cx| {
                            t.allow_writes = !t.allow_writes;
                            cx.notify();
                        },
                    ))
                    .child(
                        button("msg-run", "Run", true, p)
                            .on_click(cx.listener(|this, _, _, cx| this.run_console(cx))),
                    ),
            )
            .child(
                div()
                    .px(s(12.))
                    .py(s(4.))
                    .text_size(s(font::XS))
                    .text_color(if self.allow_writes {
                        p.c(p.warn)
                    } else {
                        p.c(p.faint)
                    })
                    .child(if self.allow_writes {
                        "Writes are allowed: this command line can change or delete data."
                    } else {
                        "Read-only: commands that may change data are refused."
                    }),
            )
            .when(!self.hosted, |d| {
                d.child(div().flex_1().min_h_0().child(self.out.clone()))
            })
    }
}

impl Render for MessagingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.vh = window.viewport_size().height.into();
        let p = pal(cx);
        let tabs = tabs_for(self.source);
        let tab_ix = tabs.iter().position(|(_, t)| *t == self.tab).unwrap_or(0);
        let tab_names: Vec<&str> = tabs.iter().map(|(n, _)| *n).collect();
        let head = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(self.source_chips(cx))
                    .child(div().flex_1())
                    .child(state_pill(&self.state, p)),
            )
            .child(self.conn_fields(cx));
        let body = match self.tab {
            Tab::Publish => self.publish_tab(cx),
            Tab::Subscribe => self.subscribe_tab(cx),
            Tab::Console => self.console_tab(cx),
        };
        let tab_row = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .px(s(12.))
            .h(s(36.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(seg(
                "msg-tab",
                &tab_names,
                tab_ix,
                p,
                cx,
                |t: &mut Self, ix, cx| {
                    if let Some((_, tab)) = tabs_for(t.source).get(ix) {
                        t.tab = *tab;
                    }
                    cx.notify();
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(s(font::S))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(p.c(p.warn))
                    .child(self.status.clone().unwrap_or_default()),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(head)
            .child(tab_row)
            .child(div().flex_1().min_h_0().child(body))
    }
}
