//! Capture inbox: a local mail, webhook and SMS catcher for end-to-end tests.
//!
//! Starts `rigel-capture` (SMTP plus HTTP, loopback only) on the configured
//! ports, lists what the app under test sends out, and shows one message at a
//! time as inert text: HTML is converted to plain text, never rendered, and
//! links are listed (click to copy), never opened. The servers run on the
//! shared tokio runtime; this view only reads the store.
//!
//! Mail has Plain, HTML and Raw views; the HTML view is sanitized text, and
//! "Open preview" writes a sanitized page (scripts removed, remote content
//! blocked unless allowed, a strict Content-Security-Policy) for the browser.
//! Attachments can be saved; run chips show one run's inbox.
//!
//! The "Test services" panel starts these same servers (plus the fake identity
//! provider) through [`InboxView::start_with`], so there is one inbox per app.

mod mail;
pub mod model;
pub mod settings;

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, FontWeight, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_capture::{Capture, CaptureStore, Channel, Filter, Item};
use tokio::sync::broadcast::error::RecvError;

use crate::exec::runtime;
use crate::panels::history::model::clock;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state, icon_btn, label};
use settings::CaptureSettings;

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
    /// The capture-settings panel is open.
    show_settings: bool,
    /// Only this run's items (per-run inbox).
    run: Option<String>,
    /// The mail view.
    tab: model::MailTab,
    /// The preview page may load remote images and CSS.
    allow_remote: bool,
    persist: bool,
    cfg: SettingsInputs,
    cfg_path: std::path::PathBuf,
    _sub: Subscription,
    _cfg_subs: Vec<Subscription>,
}

/// Inputs of the settings panel (the ports live in the top bar).
struct SettingsInputs {
    max_items: Entity<InputState>,
    max_size_kb: Entity<InputState>,
    fail_rcpt: Entity<InputState>,
    fail_rcpt_code: Entity<InputState>,
    tempfail_first: Entity<InputState>,
    smtp_delay_ms: Entity<InputState>,
    hook_routes: Entity<InputState>,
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
        let cfg_path = CaptureSettings::path();
        let saved = CaptureSettings::load(&cfg_path);
        let mk = |ph: &'static str, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            let v = v.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
        };
        let smtp_port = mk("SMTP", &saved.smtp_port, window, cx);
        let http_port = mk("HTTP", &saved.http_port, window, cx);
        let cfg = SettingsInputs {
            max_items: mk("1000", &saved.max_items, window, cx),
            max_size_kb: mk("10240", &saved.max_size_kb, window, cx),
            fail_rcpt: mk(
                "^bounce@  (regex, empty = off)",
                &saved.fail_rcpt,
                window,
                cx,
            ),
            fail_rcpt_code: mk("550", &saved.fail_rcpt_code, window, cx),
            tempfail_first: mk("0", &saved.tempfail_first, window, cx),
            smtp_delay_ms: mk("0", &saved.smtp_delay_ms, window, cx),
            hook_routes: mk(
                "POST /hooks/pay=500:200; /hooks/*=202",
                &saved.hook_routes,
                window,
                cx,
            ),
        };
        let cfg_subs = [
            &cfg.max_items,
            &cfg.max_size_kb,
            &cfg.fail_rcpt,
            &cfg.fail_rcpt_code,
            &cfg.tempfail_first,
            &cfg.smtp_delay_ms,
            &cfg.hook_routes,
        ]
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
            show_settings: false,
            run: None,
            tab: model::MailTab::default(),
            allow_remote: false,
            persist: saved.persist,
            cfg,
            cfg_path,
            _sub: sub,
            _cfg_subs: cfg_subs,
        }
    }

    /// True while the servers are up.
    pub fn running(&self) -> bool {
        self.capture.is_some()
    }

    /// The script-facing handle (`pm.mail` / `pm.webhook` / `pm.sms`) while the
    /// servers are up.
    pub fn service(&self) -> Option<Arc<dyn rigel_script::CaptureService>> {
        // Called on the UI thread (Send, protocol tabs): the handler keeps a handle to
        // the shared runtime, so enter it first (without, `Handle::current()` panics).
        let _rt = crate::exec::runtime().enter();
        self.capture
            .as_ref()
            .map(|c| c.handler(None) as Arc<dyn rigel_script::CaptureService>)
    }

    /// Bound addresses: (SMTP, HTTP, identity provider), while running.
    pub fn addrs(
        &self,
    ) -> (
        Option<std::net::SocketAddr>,
        Option<std::net::SocketAddr>,
        Option<std::net::SocketAddr>,
    ) {
        self.capture.as_ref().map_or((None, None, None), |c| {
            (c.smtp_addr, c.http_addr, c.oidc_addr)
        })
    }

    /// True while a start is in flight.
    pub fn starting(&self) -> bool {
        self.starting
    }

    /// Start exactly the servers in `opts` (from the Test services panel), keeping
    /// what was captured so far. Limits and faults come from the inbox settings.
    /// Stops a running set first.
    pub fn start_with(&mut self, mut opts: rigel_capture::CaptureOptions, cx: &mut Context<Self>) {
        if self.starting {
            return;
        }
        let restart = self.capture.take().is_some();
        if let Ok(form) = self.collect(cx).to_options(&CaptureSettings::data_dir()) {
            opts.store = form.store;
            opts.smtp_config = form.smtp_config;
            opts.http_config = form.http_config;
        }
        let store = self.store.clone();
        self.launch(
            async move {
                // A stopped server releases its port when its task ends; retry briefly.
                let mut tries = 0;
                loop {
                    match Capture::start_in(opts.clone(), store.clone()).await {
                        Err(e) if restart && tries < 20 && format!("{e:#}").contains("in use") => {
                            tries += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                        r => return r,
                    }
                }
            },
            cx,
        );
    }

    /// The settings form as a value.
    pub fn collect(&self, cx: &Context<Self>) -> CaptureSettings {
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        CaptureSettings {
            smtp_port: v(&self.smtp_port),
            http_port: v(&self.http_port),
            persist: self.persist,
            max_items: v(&self.cfg.max_items),
            max_size_kb: v(&self.cfg.max_size_kb),
            fail_rcpt: v(&self.cfg.fail_rcpt),
            fail_rcpt_code: v(&self.cfg.fail_rcpt_code),
            tempfail_first: v(&self.cfg.tempfail_first),
            smtp_delay_ms: v(&self.cfg.smtp_delay_ms),
            hook_routes: v(&self.cfg.hook_routes),
        }
    }

    /// Fill the form from `f` (ports included).
    #[allow(dead_code)]
    pub fn set_form(&mut self, f: &CaptureSettings, window: &mut Window, cx: &mut Context<Self>) {
        let mut put = |i: &Entity<InputState>, v: &str| {
            i.update(cx, |i, cx| i.set_value(v.to_owned(), window, cx));
        };
        put(&self.smtp_port, &f.smtp_port);
        put(&self.http_port, &f.http_port);
        put(&self.cfg.max_items, &f.max_items);
        put(&self.cfg.max_size_kb, &f.max_size_kb);
        put(&self.cfg.fail_rcpt, &f.fail_rcpt);
        put(&self.cfg.fail_rcpt_code, &f.fail_rcpt_code);
        put(&self.cfg.tempfail_first, &f.tempfail_first);
        put(&self.cfg.smtp_delay_ms, &f.smtp_delay_ms);
        put(&self.cfg.hook_routes, &f.hook_routes);
        self.persist = f.persist;
        cx.notify();
    }

    /// How many rows the list shows (channel chip and search applied).
    #[cfg(test)]
    pub fn e2e_rows(&self) -> usize {
        model::select_run(&self.items, self.channel, self.run.as_deref(), &self.query).len()
    }

    /// The last status line.
    #[allow(dead_code)]
    pub fn status_text(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Point the settings file somewhere else (tests).
    #[allow(dead_code)]
    pub fn set_settings_path(&mut self, path: std::path::PathBuf) {
        self.cfg_path = path;
    }

    /// Show or hide the settings panel.
    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = !self.show_settings;
        cx.notify();
    }

    /// Save the settings form without starting the servers.
    pub fn save_settings(&mut self, cx: &mut Context<Self>) {
        let form = self.collect(cx);
        self.status = Some(match form.to_options(&CaptureSettings::data_dir()) {
            Ok(_) => match form.save(&self.cfg_path) {
                Ok(()) if self.running() => "Saved; restart the servers to apply".to_owned(),
                Ok(()) => "Settings saved".to_owned(),
                Err(e) => format!("Cannot save the settings: {e}"),
            },
            Err(e) => e,
        });
        cx.notify();
    }

    fn copy_app_settings(&mut self, cx: &mut Context<Self>) {
        let text = self.collect(cx).app_snippet();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = Some("App settings copied".into());
        cx.notify();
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
        let form = self.collect(cx);
        let opts = match form.to_options(&CaptureSettings::data_dir()) {
            Ok(o) => o,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        if let Err(e) = form.save(&self.cfg_path) {
            self.status = Some(format!("Cannot save the settings: {e}"));
        }
        self.launch(Capture::start(opts), cx);
    }

    /// Run `start` on the shared runtime and adopt the servers it returns.
    fn launch(
        &mut self,
        start: impl std::future::Future<Output = anyhow::Result<Capture>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.starting = true;
        self.status = Some("Starting…".into());
        let job = runtime().spawn(start);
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
                        let mut parts = vec![];
                        if let Some(a) = cap.smtp_addr {
                            parts.push(format!("SMTP {a}"));
                        }
                        if let Some(a) = cap.http_addr {
                            parts.push(format!("HTTP {a}"));
                        }
                        if let Some(a) = cap.oidc_addr {
                            parts.push(format!("OIDC {a}"));
                        }
                        this.status = Some(format!("Listening: {}", parts.join("  ")));
                        let same_store =
                            this.store.as_ref().is_some_and(|s| Arc::ptr_eq(s, &store));
                        this.store = Some(store);
                        this.capture = Some(cap);
                        this.refresh(cx);
                        // Ends when the store (and its sender) is dropped. A reused
                        // store already has its listener.
                        if !same_store {
                            cx.spawn(async move |this, cx| {
                                while matches!(rx.recv().await, Ok(_) | Err(RecvError::Lagged(_))) {
                                    if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                                        break;
                                    }
                                }
                            })
                            .detach();
                        }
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

    fn settings_panel(&self, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = |label: &str, hint: &str, input: &Entity<InputState>, w: f32| {
            let sel = format!("inbox-cfg-{label}");
            div()
                .flex()
                .items_center()
                .gap(s(10.))
                .h(s(30.))
                .child(
                    div()
                        .w(s(210.))
                        .flex_none()
                        .text_size(s(font::S))
                        .text_color(p.c(p.text))
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .debug_selector(move || sel)
                        .child(crate::panels::traffic::field(input, w, p)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(hint.to_owned()),
                )
        };
        let persist = self.persist;
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(2.))
            .px(s(14.))
            .py(s(10.))
            .bg(p.c(p.chrome))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(s(30.))
                    .gap(s(10.))
                    .child(
                        div()
                            .w(s(210.))
                            .flex_none()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child("Keep messages across restarts"),
                    )
                    .child(crate::ui::segmented(
                        "inbox-persist",
                        &["Off", "On"],
                        persist as usize,
                        p,
                        {
                            let this = cx.entity();
                            move |ix, _, app| {
                                this.update(app, |t, cx| {
                                    t.persist = ix == 1;
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("Stored as JSON lines in the app config folder"),
                    ),
            )
            .child(row(
                "Keep at most (messages)",
                "Oldest are dropped first",
                &self.cfg.max_items,
                90.,
            ))
            .child(row(
                "Largest message (KB)",
                "Bigger mail or bodies are refused",
                &self.cfg.max_size_kb,
                90.,
            ))
            .child(
                div()
                    .mt(s(6.))
                    .child(crate::panels::traffic::section("Fault simulation", p)),
            )
            .child(row(
                "Reject recipients matching",
                "SMTP RCPT TO regex",
                &self.cfg.fail_rcpt,
                220.,
            ))
            .child(row(
                "Reject with code",
                "4xx = retry later, 5xx = permanent",
                &self.cfg.fail_rcpt_code,
                90.,
            ))
            .child(row(
                "Answer 451 to the first",
                "messages, then accept (retry testing)",
                &self.cfg.tempfail_first,
                90.,
            ))
            .child(row(
                "Delay every SMTP answer (ms)",
                "slow server",
                &self.cfg.smtp_delay_ms,
                90.,
            ))
            .child(row(
                "Webhook answers",
                "[METHOD ]PATH=STATUS[:DELAY_MS]; ...",
                &self.cfg.hook_routes,
                320.,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .mt(s(8.))
                    .child(
                        button(
                            "inbox-cfg-save",
                            "Save settings",
                            Some("save"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                    )
                    .child(
                        button(
                            "inbox-cfg-copy",
                            "Copy app settings",
                            Some("copy"),
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .tooltip(crate::ui::tip(
                            "SMTP_HOST, SMTP_PORT and WEBHOOK_BASE_URL for the app under test",
                        ))
                        .on_click(cx.listener(|this, _, _, cx| this.copy_app_settings(cx))),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("Changes apply the next time the servers start."),
                    ),
            )
            .into_any_element()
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
                crate::ui::id_div(("inbox-chip", ix))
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
            .child({
                let sel = format!("inbox-port-{which}");
                div()
                    .debug_selector(move || sel)
                    .w(s(84.))
                    .h(s(28.))
                    .flex_none()
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .px(s(4.))
                    .child(Input::new(input).appearance(false).bordered(false))
            })
    }

    fn detail(&self, item: &Item, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let rigel_capture::Payload::Mail(m) = &item.payload {
            return self.mail_detail(item, m, p, cx);
        }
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
                    crate::ui::id_div(("inbox-link", ix))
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
                .font_family(font::MONO)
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
            )
            .child(
                icon_btn(
                    "inbox-settings",
                    "@settings",
                    "Capture settings and fault simulation",
                    p,
                )
                .when(self.show_settings, |b| b.bg(p.c(p.raised)))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_settings(cx))),
            );
        let settings = self.show_settings.then(|| self.settings_panel(p, cx));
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
                    .debug_selector(|| "inbox-search".into())
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .cleanable(true),
                    ),
            )
            .child(self.chips(p, cx))
            .children(self.run_chips(p, cx))
            .child(
                icon_btn("inbox-clear", "Clear", "Delete every captured message", p)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            );

        let rows = model::select_run(&self.items, self.channel, self.run.as_deref(), &self.query);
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
                    crate::ui::id_div(("inbox-row", ix))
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
            .children(settings)
            .child(filters)
            .child(div().flex().flex_1().min_h_0().child(list))
    }
}
