//! "Test services": one switch each for Mail, SMS, Webhooks, OAuth/OIDC and Mock
//! servers, the local stand-ins for the outside services a full-stack app talks
//! to. Each row shows its status, port and what to set in the app under test,
//! with Copy; "Copy .env block" copies them all.
//!
//! Settings live in the project (`services/services.toml`, test users in
//! `services/oidc.toml`); `rigel services up` starts the same set in CI. Mail,
//! SMS, webhooks and the identity provider run in the Inbox's capture servers
//! (one inbox per app, so `pm.mail` and `pm.oauth` work in sends and runs); the
//! mock server is the Mock window's. Everything binds to 127.0.0.1.

pub mod model;

use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, FontWeight, Subscription, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_capture::oidc::{OidcConfig, Preset};
use rigel_capture::services::{Addrs, OIDC_FILE, SERVICES_FILE, Service, ServicesConfig};

use super::inbox::InboxView;
use super::traffic::mock::MockView;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state, icon_btn};

/// The Test services view; it lives for the session (the servers are the Inbox's).
pub struct ServicesView {
    inbox: Entity<InboxView>,
    mock: Entity<MockView>,
    /// Project root (holds `services/`).
    root: Option<PathBuf>,
    /// The open collection, offered as the mock source.
    collection: Option<PathBuf>,
    /// Project id: names the signing key in the per-user config.
    scope: String,
    cfg: ServicesConfig,
    oidc: Option<OidcConfig>,
    oidc_note: Option<String>,
    status: Option<String>,
    /// Port boxes: mail, HTTP (SMS + webhooks), OIDC, mock.
    ports: [Entity<InputState>; 4],
    _subs: Vec<Subscription>,
}

const DESCRIPTIONS: [(Service, &str); 5] = [
    (
        Service::Mail,
        "SMTP catcher: mail is kept here, never relayed. No TLS, any login.",
    ),
    (
        Service::Sms,
        "Fake Twilio, AWS SNS and FCM endpoints (shares the HTTP port with webhooks).",
    ),
    (
        Service::Webhooks,
        "Records every request to /hooks/**; answer rules in the Inbox settings.",
    ),
    (
        Service::Oidc,
        "Test identity provider: OpenID Connect / OAuth 2 in the shape of a real provider.",
    ),
    (
        Service::Mock,
        "Serves a collection's saved examples as a fake API.",
    ),
];

impl ServicesView {
    /// A view driving `inbox` (mail, SMS, webhooks, OIDC) and `mock`.
    pub fn new(
        inbox: Entity<InboxView>,
        mock: Entity<MockView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = ServicesConfig::default();
        let mk = |v: u16, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).default_value(v.to_string()))
        };
        let ports = [
            mk(cfg.mail.port, window, cx),
            mk(cfg.http.port, window, cx),
            mk(cfg.oidc.port, window, cx),
            mk(cfg.mock.port, window, cx),
        ];
        let mut subs: Vec<Subscription> = ports
            .iter()
            .map(|i| {
                cx.subscribe(i, |this: &mut Self, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        this.save_ports(cx);
                    }
                })
            })
            .collect();
        subs.push(cx.observe(&inbox, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&mock, |_, _, cx| cx.notify()));
        Self {
            inbox,
            mock,
            root: None,
            collection: None,
            scope: String::new(),
            cfg,
            oidc: None,
            oidc_note: None,
            status: None,
            ports,
            _subs: subs,
        }
    }

    /// The open project changed (or the window opened): load its settings.
    pub fn set_project(
        &mut self,
        root: Option<PathBuf>,
        collection: Option<PathBuf>,
        scope: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.collection = collection;
        self.scope = scope;
        if self.root == root {
            cx.notify();
            return;
        }
        self.root = root;
        self.reload(window, cx);
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            cx.notify();
            return;
        };
        match ServicesConfig::load(&root) {
            Ok(c) => self.cfg = c,
            Err(e) => self.status = Some(e),
        }
        self.load_oidc();
        let vals = [
            self.cfg.mail.port,
            self.cfg.http.port,
            self.cfg.oidc.port,
            self.cfg.mock.port,
        ];
        for (i, v) in self.ports.iter().zip(vals) {
            i.update(cx, |i, cx| i.set_value(v.to_string(), window, cx));
        }
        cx.notify();
    }

    fn load_oidc(&mut self) {
        let Some(root) = &self.root else { return };
        let path = root.join(OIDC_FILE);
        match OidcConfig::load(&path) {
            Ok(c) => {
                self.oidc_note = (!path.exists()).then(|| {
                    "Built-in test users (alice, bob); create services/oidc.toml to edit them."
                        .into()
                });
                self.oidc = Some(c);
            }
            Err(e) => {
                self.oidc = None;
                self.oidc_note = Some(e);
            }
        }
    }

    /// The configuration in effect (tests).
    #[allow(dead_code)]
    pub fn config(&self) -> &ServicesConfig {
        &self.cfg
    }

    /// The last status line.
    #[allow(dead_code)]
    pub fn status_text(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// True while any service runs.
    pub fn running(&self, cx: &gpui::App) -> bool {
        let (a, b, c) = self.inbox.read(cx).addrs();
        a.is_some() || b.is_some() || c.is_some() || self.mock.read(cx).running()
    }

    fn live(&self, cx: &gpui::App) -> Addrs {
        let mock = self
            .mock
            .read(cx)
            .base_url()
            .and_then(|u| u.trim_start_matches("http://").parse().ok());
        model::addrs(&self.cfg, self.inbox.read(cx).addrs(), mock)
    }

    /// The `.env` block for what runs (or would run).
    pub fn env_block(&self, cx: &gpui::App) -> String {
        self.cfg.env_block(&self.live(cx), self.oidc.as_ref())
    }

    fn save(&mut self) {
        if let Some(root) = &self.root
            && let Err(e) = self.cfg.save(root)
        {
            self.status = Some(format!("Cannot save {SERVICES_FILE}: {e}"));
        }
    }

    fn save_ports(&mut self, cx: &mut Context<Self>) {
        let v: Vec<String> = self
            .ports
            .iter()
            .map(|i| i.read(cx).value().to_string())
            .collect();
        match model::apply_ports(&mut self.cfg, [&v[0], &v[1], &v[2], &v[3]]) {
            Ok(()) => self.save(),
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }

    /// Flip a service; a running set restarts with the new choice.
    pub fn toggle(&mut self, s: Service, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        match model::toggle(&mut self.cfg, s, &root) {
            Ok(_) => {
                if self.running(cx) {
                    self.start(window, cx);
                }
            }
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }

    fn set_preset(&mut self, p: Preset, cx: &mut Context<Self>) {
        self.cfg.oidc.preset = p.slug().to_owned();
        self.save();
        cx.notify();
    }

    /// Start (or restart) the enabled services.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.status = Some("Open a project first".into());
            cx.notify();
            return;
        };
        self.save_ports(cx);
        self.load_oidc();
        let opts = match self
            .cfg
            .capture_options(&root, Some(model::key_file(&self.scope)))
        {
            Ok(o) => o,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        let any_capture = opts.smtp.is_some() || opts.http.is_some() || opts.oidc.is_some();
        self.inbox.update(cx, |i, cx| {
            if any_capture {
                i.start_with(opts, cx);
            } else {
                i.stop(cx);
            }
        });
        self.mock.update(cx, |m, cx| m.stop(cx));
        if self.cfg.mock.enabled {
            match self.cfg.mock_source(&root) {
                Some(src) => {
                    let port = self.cfg.mock.port;
                    self.mock.update(cx, |m, cx| {
                        m.set_context(Some(src), cx);
                        m.use_collection(cx);
                        m.set_port(port, window, cx);
                    });
                    let mock = self.mock.clone();
                    cx.spawn(async move |_, cx| {
                        // The examples load in the background; start once they are in.
                        for _ in 0..100 {
                            let ready = mock.read_with(cx, |m, _| m.loaded()).unwrap_or(true);
                            if ready {
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(50))
                                .await;
                        }
                        mock.update(cx, |m, cx| m.start(cx)).ok();
                    })
                    .detach();
                }
                None => {
                    self.status =
                        Some("Mock servers: pick a collection (Use open collection)".into());
                }
            }
        }
        if self
            .status
            .as_deref()
            .is_none_or(|s| !s.starts_with("Mock"))
        {
            self.status = Some("Starting…".into());
        }
        cx.notify();
    }

    /// Stop every service (captured items stay in the Inbox).
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.inbox.update(cx, |i, cx| i.stop(cx));
        self.mock.update(cx, |m, cx| m.stop(cx));
        self.status = Some("Stopped".into());
        cx.notify();
    }

    fn copy(&mut self, text: String, what: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = Some(format!("{what} copied"));
        cx.notify();
    }

    fn create_oidc_file(&mut self, cx: &mut Context<Self>) {
        let Some(root) = &self.root else { return };
        let path = root.join(OIDC_FILE);
        if !path.exists() {
            let res = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, rigel_capture::oidc::DEFAULT_OIDC_TOML));
            self.status = Some(match res {
                Ok(()) => format!("Wrote {OIDC_FILE}"),
                Err(e) => format!("Cannot write {OIDC_FILE}: {e}"),
            });
        }
        self.load_oidc();
        cx.notify();
    }

    fn use_open_collection(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(c)) = (&self.root, &self.collection) else {
            self.status = Some("Open a collection first".into());
            cx.notify();
            return;
        };
        self.cfg.mock.collection = Some(model::relative(root, c));
        self.save();
        cx.notify();
    }

    fn row(
        &self,
        svc: Service,
        first: bool,
        live: &Addrs,
        any: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let on = self.cfg.enabled(svc);
        let key = svc.key();
        let desc = DESCRIPTIONS.iter().find(|d| d.0 == svc).map_or("", |d| d.1);
        let status = model::status(&self.cfg, svc, live, any);
        let running = status.starts_with("Running");
        let port_ix = match svc {
            Service::Mail => Some(0),
            Service::Sms => None,
            Service::Webhooks => Some(1),
            Service::Oidc => Some(2),
            Service::Mock => Some(3),
        };
        let head = div()
            .flex()
            .items_center()
            .gap(s(14.))
            .child(
                crate::ui::switch(gpui::SharedString::from(format!("svc-switch-{key}")), on, p)
                    .on_click(cx.listener(move |this, _, window, cx| this.toggle(svc, window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(svc.title()),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(desc),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("svc-status-{key}"))
                    .text_size(s(font::S))
                    .text_color(if running { p.c(p.ok) } else { p.c(p.faint) })
                    .child(status),
            )
            .child(match port_ix {
                Some(i) => div()
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("Port"),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("svc-port-{key}"))
                            .child(crate::panels::traffic::field(&self.ports[i], 70., p)),
                    ),
                None => div()
                    .w(s(100.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("HTTP port"),
            });

        let mut body = div().flex().flex_col().gap(s(4.)).pl(s(48.));
        if svc == Service::Oidc {
            let current = self.cfg.preset();
            let mut chips = div().flex().flex_wrap().items_center().gap(s(4.));
            for (ix, pr) in Preset::ALL.into_iter().enumerate() {
                let sel = pr == current;
                chips = chips.child(
                    crate::ui::id_div(("svc-preset", ix))
                        .px(s(8.))
                        .h(s(22.))
                        .flex()
                        .items_center()
                        .rounded(s(11.))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(if sel { p.c(p.accent) } else { p.c(p.muted) })
                        .when(sel, |d| d.bg(p.c(p.accent).opacity(0.15)))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_preset(pr, cx)))
                        .child(pr.label()),
                );
            }
            body = body.child(chips);
            let users = self.oidc.as_ref().map_or_else(String::new, |c| {
                c.users
                    .iter()
                    .map(|u| u.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!(
                        "Test users: {}",
                        if users.is_empty() { "none" } else { &users }
                    ))
                    .children(self.oidc_note.clone().map(|n| {
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(n)
                    }))
                    .when(
                        self.root
                            .as_ref()
                            .is_some_and(|r| !r.join(OIDC_FILE).exists()),
                        |d| {
                            d.child(
                                button(
                                    "svc-oidc-create",
                                    "Create oidc.toml",
                                    Some("file-plus"),
                                    BtnKind::Secondary,
                                    BtnSize::Sm,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.create_oidc_file(cx))),
                            )
                        },
                    ),
            );
        }
        if svc == Service::Mock {
            let src = self
                .cfg
                .mock
                .collection
                .clone()
                .unwrap_or_else(|| "no collection chosen".into());
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!("Serves: {src}"))
                    .child(
                        button(
                            "svc-mock-use",
                            "Use open collection",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.use_open_collection(cx))),
                    ),
            );
        }
        if on {
            let vars: Vec<_> = self
                .cfg
                .env_vars(live, self.oidc.as_ref())
                .into_iter()
                .filter(|e| e.service == svc)
                .collect();
            for (ix, e) in vars.into_iter().enumerate() {
                let line = format!("{}={}", e.key, e.value);
                let copy = line.clone();
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .px(s(8.))
                                .py(s(2.))
                                .rounded(s(radius::S))
                                .bg(p.c(p.raised))
                                .text_size(s(font::S))
                                .font_family(font::MONO)
                                .text_color(p.c(p.text))
                                .child(line),
                        )
                        .children(e.note.map(|n| {
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child(n)
                        }))
                        .child(
                            icon_btn(
                                (gpui::SharedString::from(format!("svc-copy-{key}")), ix),
                                "@copy",
                                "Copy",
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.copy(copy.clone(), "Variable", cx),
                            )),
                        ),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .px(s(16.))
            .py(s(12.))
            .when(!first, |d| d.border_t_1().border_color(p.c(p.hairline)))
            .child(head)
            .child(body)
            .into_any_element()
    }
}

impl Render for ServicesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if self.root.is_none() {
            return div()
                .size_full()
                .bg(p.c(p.bg))
                .child(empty_state(
                    "No project open",
                    "Open a project to set up its test services.",
                    p,
                ))
                .into_any_element();
        }
        let any = self.running(cx);
        let live = self.live(cx);
        let starting = self.inbox.read(cx).starting();
        let toggle = if any {
            button(
                "svc-stop",
                "Stop all",
                Some("circle-stop"),
                BtnKind::Secondary,
                BtnSize::Md,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            button(
                "svc-start",
                "Start",
                Some("play"),
                BtnKind::Primary,
                BtnSize::Md,
                starting,
                p,
            )
            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
        };
        let block = self.env_block(cx);
        let top = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .px(s(16.))
            .h(s(52.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child("Local stand-ins for the services your app depends on"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "svc-status".into())
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(self.status.clone().unwrap_or_else(|| {
                                "Loopback only. Switching to the real provider later is configuration only."
                                    .into()
                            })),
                    ),
            )
            .child(
                button(
                    "svc-copy-env",
                    "Copy .env block",
                    Some("copy"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.copy(block.clone(), ".env block", cx)
                })),
            )
            .child(toggle);
        let mut card = crate::ui::settings_card(p);
        for (i, svc) in Service::ALL.into_iter().enumerate() {
            card = card.child(self.row(svc, i == 0, &live, any, p, cx));
        }
        let foot = div()
            .text_size(s(font::XS))
            .text_color(p.c(p.faint))
            .child(format!(
                "Saved in {SERVICES_FILE} (test users in {OIDC_FILE}). In CI: rigel services up; \
                 rigel services down. The signing key stays in your user config, not the project."
            ));
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(top)
            .child(
                div()
                    .id("svc-body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(s(10.))
                    .p(s(16.))
                    .overflow_y_scroll()
                    .child(card)
                    .child(foot),
            )
            .into_any_element()
    }
}
