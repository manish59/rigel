//! Settings panel: every `RequestSettings` and `NetworkSettings` field
//! (timeout, redirects, TLS verification, proxy, TLS floor and CAs, client
//! certificates, HTTP version). Edits are pure functions in [`form`].

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyElement, AnyView, App, Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::{HttpVersion, ProxyMode, RequestSettings, TlsVersion};

pub mod form;

use form::{PathTarget, TextTarget};

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::icon_btn;
use crate::widgets::file_pick::{self, Placement, Plan};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "settings",
    title: "Settings",
    badge: |r| {
        let d = RequestSettings::default();
        let s = &r.settings;
        (s.timeout_ms != d.timeout_ms
            || !s.follow_redirects
            || !s.verify_tls
            || s.network.is_some())
        .then(|| "•".to_owned())
    },
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    let root = ctx.root.clone();
    cx.new(|cx| SettingsPanel::new(draft, root, window, cx))
        .into()
}

struct Field {
    target: TextTarget,
    input: Entity<InputState>,
    _sub: Subscription,
}

/// The Settings panel entity.
pub struct SettingsPanel {
    draft: Entity<Draft>,
    root: Option<PathBuf>,
    fields: Vec<Field>,
    timeout_err: Option<String>,
    /// A picked file outside the collection waiting for a placement choice.
    pending: Option<(PathTarget, PathBuf)>,
    notice: Option<String>,
    /// The open select menu.
    menu: Option<&'static str>,
}

impl SettingsPanel {
    fn new(
        draft: Entity<Draft>,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            draft,
            root,
            fields: Vec::new(),
            timeout_err: None,
            pending: None,
            notice: None,
            menu: None,
        };
        this.rebuild_fields(window, cx);
        this
    }

    fn settings(&self, cx: &App) -> RequestSettings {
        self.draft.read(cx).request.settings.clone()
    }

    /// (Re)create every text input from the current settings.
    fn rebuild_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let st = self.settings(cx);
        let net = st.network.clone().unwrap_or_default();
        let mut specs: Vec<(TextTarget, &'static str, String, bool)> = vec![
            (
                TextTarget::Timeout,
                "No limit",
                st.timeout_ms.map(|t| t.to_string()).unwrap_or_default(),
                false,
            ),
            (
                TextTarget::ProxyUrl,
                "http://proxy.local:8080",
                net.proxy.url.clone(),
                false,
            ),
            (
                TextTarget::ProxyUser,
                "Username",
                net.proxy.username.clone().unwrap_or_default(),
                false,
            ),
            (
                TextTarget::ProxyPass,
                "Password",
                net.proxy.password.clone().unwrap_or_default(),
                true,
            ),
            (
                TextTarget::NoProxy,
                "localhost,.corp.example,10.0.0.0/8",
                net.proxy.no_proxy.clone(),
                false,
            ),
        ];
        for (i, c) in net.tls.client_certs.iter().enumerate() {
            specs.push((
                TextTarget::CertHost(i),
                "Host, e.g. *.example.com",
                c.host.clone(),
                false,
            ));
            specs.push((
                TextTarget::CertPass(i),
                "Passphrase (optional)",
                c.passphrase.clone().unwrap_or_default(),
                true,
            ));
        }
        self.fields = specs
            .into_iter()
            .map(|(target, ph, text, masked)| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(ph).masked(masked));
                input.update(cx, |st, cx| st.set_value(text, window, cx));
                let _sub = cx.subscribe(&input, move |this: &mut Self, input, ev, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        this.set_text(target, &text, cx);
                    }
                });
                Field {
                    target,
                    input,
                    _sub,
                }
            })
            .collect();
    }

    fn field(&self, t: TextTarget) -> Option<&Entity<InputState>> {
        self.fields.iter().find(|f| f.target == t).map(|f| &f.input)
    }

    /// Apply an edit to the draft's settings; no-op edits do not dirty the tab.
    fn edit(&mut self, f: impl FnOnce(&mut RequestSettings), cx: &mut Context<Self>) {
        let mut next = self.settings(cx);
        f(&mut next);
        if next != self.draft.read(cx).request.settings {
            self.draft.update(cx, |d, cx| {
                d.request.settings = next;
                d.dirty = true;
                cx.emit(DraftEvent::Edited);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn set_text(&mut self, target: TextTarget, text: &str, cx: &mut Context<Self>) {
        let mut err = None;
        self.edit(
            |st| {
                let mut tmp = st.clone();
                match form::set_text(&mut tmp, target, text) {
                    Ok(()) => *st = tmp,
                    Err(e) => err = Some(e),
                }
            },
            cx,
        );
        if target == TextTarget::Timeout {
            self.timeout_err = err;
        }
    }

    fn pick(&mut self, target: PathTarget, cx: &mut Context<Self>) {
        let fut = file_pick::pick_files(cx, false, "Choose file");
        cx.spawn(async move |this, cx| {
            let paths = fut.await;
            this.update(cx, |this, cx| this.picked(target, paths, cx))
                .ok();
        })
        .detach();
    }

    fn picked(&mut self, target: PathTarget, paths: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        let Some(path) = paths.and_then(|p| p.into_iter().next()) else {
            return;
        };
        self.notice = None;
        match &self.root {
            Some(root) => match file_pick::plan(root, &path) {
                Plan::Inside(rel) => self.edit(|st| form::set_path(st, target, rel), cx),
                Plan::NeedsChoice(p) => {
                    self.pending = Some((target, p));
                    cx.notify();
                }
            },
            None => {
                self.pending = Some((target, path));
                cx.notify();
            }
        }
    }

    fn place(&mut self, how: Placement, cx: &mut Context<Self>) {
        let Some((target, path)) = self.pending.take() else {
            return;
        };
        let Some(root) = self.root.clone() else {
            if how == Placement::AbsoluteReference {
                let stored = path.to_string_lossy().into_owned();
                self.edit(|st| form::set_path(st, target, stored), cx);
                self.notice = Some(OUTSIDE_NOTE.to_owned());
            }
            cx.notify();
            return;
        };
        match file_pick::resolve(&root, &path, how) {
            Ok(r) => {
                if r.needs_opt_in {
                    self.notice = Some(OUTSIDE_NOTE.to_owned());
                }
                self.edit(|st| form::set_path(st, target, r.stored), cx);
            }
            Err(e) => self.notice = Some(format!("Could not use that file: {e}")),
        }
        cx.notify();
    }

    fn structure_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rebuild_fields(window, cx);
        cx.notify();
    }
}

const OUTSIDE_NOTE: &str = "This file is outside the collection. Enable \"allow files outside the collection\" in app settings to send with it.";

// ---- small widgets ------------------------------------------------------------

pub(crate) fn checkbox(
    id: &'static str,
    text: &'static str,
    on: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(s(8.))
        .h(s(28.))
        .cursor_pointer()
        .tab_index(0)
        .text_size(s(font::M))
        .text_color(p.c(p.text))
        .child(
            div()
                .size(s(16.))
                .flex_none()
                .rounded(s(4.))
                .border_1()
                .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                .when(on, |d| d.bg(p.c(p.accent)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(s(10.))
                .text_color(p.c(p.on_accent))
                .child(if on { "✓" } else { "" }),
        )
        .child(text)
}

pub(crate) fn chip(
    id: impl Into<gpui::ElementId>,
    text: &'static str,
    on: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
        .text_size(s(font::S))
        .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
        .when(on, |d| d.bg(p.c(p.raised)))
        .cursor_pointer()
        .tab_index(0)
        .focus(move |st| st.border_color(p.c(p.accent)))
        .child(text)
}

pub(crate) fn well(input: &Entity<InputState>, p: Palette, mono: bool) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .h(s(30.))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S + 0.5))
        .when(mono, |d| d.font_family(font::MONO))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

pub(crate) fn row(name: &'static str, p: Palette) -> gpui::Div {
    div().flex().items_center().gap(s(10.)).min_h(s(34.)).child(
        div()
            .w(s(150.))
            .flex_none()
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .child(name),
    )
}

pub(crate) fn hint(text: String, color: u32, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::S))
        .text_color(p.c(color))
        .child(text)
        .pl(s(160.))
}

pub(crate) fn path_chip(text: String, p: Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .font_family(font::MONO)
        .text_size(s(font::S))
        .text_color(p.c(p.text))
        .child(text)
}

pub(crate) fn small_btn(
    id: impl Into<gpui::ElementId>,
    text: &'static str,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .cursor_pointer()
        .tab_index(0)
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .child(text)
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let st = self.settings(cx);
        let over = st.network.is_some();
        let net = st.network.clone().unwrap_or_default();
        let warns = form::warnings(&st);

        use crate::ui::{
            field_box, reset_link, settings_card, settings_group, settings_row, switch,
        };
        let timeout_ctl = match self.field(TextTarget::Timeout) {
            Some(i) => field_box(p)
                .font_family(font::MONO)
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(i)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child("ms"),
                )
                .into_any_element(),
            None => div().into_any_element(),
        };
        let redirect_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .when(!st.follow_redirects, |d| {
                d.child(reset_link("redir-reset", p).on_click(
                    cx.listener(|this, _, _, cx| this.edit(|s| s.follow_redirects = true, cx)),
                ))
            })
            .child(
                switch("set-redirects", st.follow_redirects, p).on_click(cx.listener(
                    |this, _, _, cx| this.edit(|s| s.follow_redirects = !s.follow_redirects, cx),
                )),
            );
        let verify_ctl =
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .when(!st.verify_tls, |d| {
                    d.child(reset_link("verify-reset", p).on_click(
                        cx.listener(|this, _, _, cx| this.edit(|s| s.verify_tls = true, cx)),
                    ))
                })
                .child(switch("set-verify", st.verify_tls, p).on_click(
                    cx.listener(|this, _, _, cx| this.edit(|s| s.verify_tls = !s.verify_tls, cx)),
                ));
        let timeout_help = self
            .timeout_err
            .clone()
            .unwrap_or_else(|| "Empty means no limit.".to_owned());
        let general = settings_group("Request", "Behaviour of this request when it is sent.", p)
            .child(
                settings_card(p)
                    .child(settings_row(
                        "Timeout",
                        Some(&timeout_help),
                        true,
                        timeout_ctl,
                        p,
                    ))
                    .child(settings_row(
                        "Follow redirects",
                        Some("Follow 3xx responses automatically."),
                        false,
                        redirect_ctl,
                        p,
                    ))
                    .child(settings_row(
                        "Verify TLS certificates",
                        Some(if st.verify_tls {
                            "Reject servers whose certificate cannot be verified."
                        } else {
                            "Certificates are not checked. Use only for trusted test servers."
                        }),
                        false,
                        verify_ctl,
                        p,
                    )),
            );

        let override_ctl =
            switch("set-override", over, p).on_click(cx.listener(|this, _, window, cx| {
                let on = this.settings(cx).network.is_none();
                this.edit(|s| form::set_network_override(s, on), cx);
                this.structure_changed(window, cx);
            }));
        let override_box = settings_group(
            "Network",
            "Proxy, TLS and HTTP version for this request.",
            p,
        )
        .child(settings_card(p).child(settings_row(
            "Override network settings",
            Some("Off uses the app's proxy and TLS defaults (Cmd+,)."),
            true,
            override_ctl,
            p,
        )));

        let network = over.then(|| self.network_section(&net, p, cx));

        let content = div()
            .id("settings-body")
            .flex()
            .flex_col()
            .max_w(s(820.))
            .p(s(20.))
            .gap(s(24.))
            .child(general)
            .child(override_box)
            .children(network)
            .children(
                warns
                    .into_iter()
                    .map(|w| hint(format!("Warning: {w}"), p.warn, p).pl(s(0.))),
            );
        crate::ui::vscroll("settings-scroll", window, cx, content)
    }
}

impl SettingsPanel {
    fn network_section(
        &self,
        net: &rigel_model::NetworkSettings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::ui::{settings_card, settings_group, settings_row, switch};
        let mode = net.proxy.mode;
        let custom = mode == ProxyMode::Custom;
        let proxy_modes = ["System", "None", "Custom"];
        let proxy_cur = match mode {
            ProxyMode::System => 0,
            ProxyMode::None => 1,
            ProxyMode::Custom => 2,
        };
        let proxy_sel = self.select(
            "proxy-mode",
            &proxy_modes,
            proxy_cur,
            p,
            cx,
            |this, i, cx| {
                let m = [ProxyMode::System, ProxyMode::None, ProxyMode::Custom][i];
                this.edit(|s| form::set_proxy_mode(s, m), cx)
            },
        );
        let mut proxy_card = settings_card(p).child(settings_row(
            "Mode",
            Some("System follows the OS; None connects directly."),
            true,
            proxy_sel,
            p,
        ));
        if custom {
            for (name, t) in [
                ("URL", TextTarget::ProxyUrl),
                ("Username", TextTarget::ProxyUser),
                ("Password", TextTarget::ProxyPass),
            ] {
                proxy_card = proxy_card.child(settings_row(
                    name,
                    None,
                    false,
                    self.field_or_empty(t, p),
                    p,
                ));
            }
        }
        if mode != ProxyMode::None {
            proxy_card = proxy_card.child(settings_row(
                "Bypass hosts",
                Some("Comma separated hosts that skip the proxy."),
                false,
                self.field_or_empty(TextTarget::NoProxy, p),
                p,
            ));
        }
        let proxy =
            settings_group("Proxy", "How this request reaches the network.", p).child(proxy_card);

        let min = net.tls.min_version;
        let tls_opts = ["Default (1.2)", "TLS 1.2", "TLS 1.3"];
        let tls_cur = match min {
            None => 0,
            Some(TlsVersion::V1_2) => 1,
            Some(TlsVersion::V1_3) => 2,
        };
        let tls_sel = self.select("tls-min", &tls_opts, tls_cur, p, cx, |this, i, cx| {
            let v = [None, Some(TlsVersion::V1_2), Some(TlsVersion::V1_3)][i];
            this.edit(|s| form::set_min_tls(s, v), cx)
        });
        let roots_on = net.tls.replace_system_roots;
        let roots_ctl =
            switch("tls-only-custom", roots_on, p).on_click(cx.listener(|this, _, _, cx| {
                let on = !this
                    .settings(cx)
                    .network
                    .is_some_and(|n| n.tls.replace_system_roots);
                this.edit(|s| form::set_replace_roots(s, on), cx)
            }));
        let mut tls_card = settings_card(p)
            .child(settings_row("Minimum version", None, true, tls_sel, p))
            .child(settings_row(
                "Trust only these CA bundles",
                Some("Ignore the system root certificates."),
                false,
                roots_ctl,
                p,
            ));
        for (i, c) in net.tls.ca_bundles.iter().enumerate() {
            tls_card = tls_card.child(settings_row(
                "CA bundle",
                None,
                false,
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .w_full()
                    .child(path_chip(c.clone(), p))
                    .child(icon_btn(("ca-del", i), "✕", "Remove", p).on_click(
                        cx.listener(move |this, _, _, cx| this.edit(|s| form::remove_ca(s, i), cx)),
                    )),
                p,
            ));
        }
        tls_card = tls_card.child(settings_row(
            "Add CA bundle",
            Some("A PEM file with extra root certificates."),
            false,
            small_btn("ca-add", "Choose…", p)
                .on_click(cx.listener(|this, _, _, cx| this.pick(PathTarget::CaBundle, cx))),
            p,
        ));
        for (i, c) in net.tls.client_certs.iter().enumerate() {
            let cert = if c.cert_path.is_empty() {
                "No certificate file".to_owned()
            } else {
                c.cert_path.clone()
            };
            let key = c
                .key_path
                .clone()
                .unwrap_or_else(|| "No key file (PKCS#12 bundle)".to_owned());
            tls_card = tls_card
                .child(settings_row(
                    "Client certificate host",
                    Some("The host this certificate is presented to."),
                    false,
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .w_full()
                        .child(self.field_or_empty(TextTarget::CertHost(i), p))
                        .child(
                            icon_btn(("cert-del", i), "✕", "Remove certificate", p).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.edit(|s| form::remove_cert(s, i), cx);
                                    this.structure_changed(window, cx);
                                }),
                            ),
                        ),
                    p,
                ))
                .child(settings_row(
                    "Certificate file",
                    None,
                    false,
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .w_full()
                        .child(path_chip(cert, p))
                        .child(
                            small_btn(("cert-pick", i), "Choose…", p).on_click(cx.listener(
                                move |this, _, _, cx| this.pick(PathTarget::CertFile(i), cx),
                            )),
                        ),
                    p,
                ))
                .child(settings_row(
                    "Private key",
                    None,
                    false,
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .w_full()
                        .child(path_chip(key, p))
                        .child(small_btn(("key-pick", i), "Choose…", p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.pick(PathTarget::KeyFile(i), cx)
                            }),
                        ))
                        .when(c.key_path.is_some(), |d| {
                            d.child(icon_btn(("key-clear", i), "✕", "Clear key", p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.edit(|s| form::clear_key(s, i), cx)
                                }),
                            ))
                        }),
                    p,
                ))
                .child(settings_row(
                    "Passphrase",
                    None,
                    false,
                    self.field_or_empty(TextTarget::CertPass(i), p),
                    p,
                ));
        }
        tls_card = tls_card.child(settings_row(
            "Client certificates",
            Some("Present a certificate for mutual TLS."),
            false,
            small_btn("cert-add", "Add certificate", p).on_click(cx.listener(
                |this, _, window, cx| {
                    this.edit(
                        |s| {
                            form::add_cert(s);
                        },
                        cx,
                    );
                    this.structure_changed(window, cx);
                },
            )),
            p,
        ));
        let tls =
            settings_group("TLS", "Certificate trust and client certificates.", p).child(tls_card);

        let ver = net.http_version;
        let ver_opts = ["Auto", "HTTP/1.1", "HTTP/2 (prior knowledge)"];
        let ver_cur = match ver {
            HttpVersion::Auto => 0,
            HttpVersion::Http1 => 1,
            HttpVersion::Http2PriorKnowledge => 2,
        };
        let ver_sel = self.select("http-version", &ver_opts, ver_cur, p, cx, |this, i, cx| {
            let v = [
                HttpVersion::Auto,
                HttpVersion::Http1,
                HttpVersion::Http2PriorKnowledge,
            ][i];
            this.edit(|s| form::set_http_version(s, v), cx)
        });
        let http = settings_group("Protocol", "HTTP version used on the wire.", p)
            .child(settings_card(p).child(settings_row("HTTP version", None, true, ver_sel, p)));

        let pending = self.pending.as_ref().map(|(_, path)| {
            let name = path.to_string_lossy().into_owned();
            let can_copy = self.root.is_some();
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(10.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.warn))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.text))
                        .child(format!("{name} is outside the collection.")),
                )
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .when(can_copy, |d| {
                            d.child(
                                small_btn("pend-copy", "Copy into collection (recommended)", p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.place(Placement::CopyIntoCollection, cx)
                                    })),
                            )
                        })
                        .child(
                            small_btn("pend-abs", "Use absolute path", p).on_click(cx.listener(
                                |this, _, _, cx| this.place(Placement::AbsoluteReference, cx),
                            )),
                        )
                        .child(small_btn("pend-cancel", "Cancel", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.pending = None;
                                cx.notify();
                            },
                        ))),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap(s(24.))
            .child(proxy)
            .child(tls)
            .child(http)
            .children(pending)
            .children(self.notice.clone().map(|n| hint(n, p.warn, p).pl(s(0.))))
            .into_any_element()
    }

    /// A select: trigger plus a menu of `opts`; `pick` gets the chosen index.
    fn select(
        &self,
        key: &'static str,
        opts: &[&str],
        current: usize,
        p: Palette,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, usize, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        use crate::ui::{menu_item, select_trigger};
        let open = self.menu == Some(key);
        let trigger = select_trigger(
            gpui::SharedString::from(format!("sel-{key}")),
            opts[current.min(opts.len() - 1)],
            open,
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.menu = if this.menu == Some(key) {
                None
            } else {
                Some(key)
            };
            cx.notify();
        }));
        let pick = std::rc::Rc::new(pick);
        let menu = open.then(|| {
            let mut list = div()
                .absolute()
                .top(s(36.))
                .left(gpui::px(0.))
                .w_full()
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }));
            for (i, name) in opts.iter().enumerate() {
                let check = (i == current).then_some("check");
                let pick = pick.clone();
                list = list.child(
                    menu_item(("selopt", i), check, name, None, false, p).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.menu = None;
                            pick(this, i, cx);
                        },
                    )),
                );
            }
            gpui::deferred(list).with_priority(10)
        });
        div()
            .relative()
            .w_full()
            .child(trigger)
            .children(menu)
            .into_any_element()
    }

    fn field_or_empty(&self, t: TextTarget, p: Palette) -> AnyElement {
        match self.field(t) {
            Some(i) => well(i, p, true).into_any_element(),
            None => div().flex_1().into_any_element(),
        }
    }
}
