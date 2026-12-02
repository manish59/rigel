//! App settings window: appearance, proxy, TLS and client certificates,
//! default timeout and redirects, outside-file opt-in, scripting info.
//!
//! The view edits a [`prefs::NetPrefs`] copy and emits events; `AppView`
//! persists them and applies them to sends (see `host.rs`).

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, IntoElement, Subscription, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_model::{ProxyMode, TlsVersion};

use super::request::settings::form::parse_timeout;
use super::request::settings::{checkbox, chip, hint, row, small_btn, well};
use crate::model::{EDITOR_PX_RANGE, ThemeMode};
use crate::theme::{font, pal, s};
use crate::ui::{label, vscroll};
use crate::widgets::file_pick;

pub mod open;
pub mod prefs;
#[cfg(test)]
mod tests;

use prefs::{CertPref, NetPrefs, validate_proxy_url};

/// What the window asks the app to do.
#[derive(Debug, Clone)]
pub enum AppSettingsEvent {
    /// Close the window.
    Close,
    /// New valid network preferences (persist and apply).
    Net(NetPrefs),
    /// New theme.
    Theme(ThemeMode),
    /// New editor font size in px.
    EditorPx(f32),
    /// Allow files outside the collection.
    AllowOutside(bool),
}

/// The values shown when the window opens.
#[derive(Debug, Clone)]
pub struct AppSettingsInit {
    /// Network preferences.
    pub prefs: NetPrefs,
    /// Theme.
    pub theme: ThemeMode,
    /// Editor font size.
    pub editor_px: f32,
    /// Files outside the collection allowed.
    pub allow_outside: bool,
}

/// Which text input a field is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    ProxyUrl,
    NoProxy,
    Timeout,
    CertHost(usize),
}

/// Which file a picker fills.
#[derive(Clone, Copy)]
enum Pick {
    Ca,
    Cert(usize),
    Key(usize),
}

/// The window entity.
pub struct AppSettingsView {
    prefs: NetPrefs,
    theme: ThemeMode,
    editor_px: f32,
    allow_outside: bool,
    inputs: Vec<(Field, Entity<InputState>, Subscription)>,
    proxy_err: Option<String>,
    timeout_err: Option<String>,
}

impl EventEmitter<AppSettingsEvent> for AppSettingsView {}

impl AppSettingsView {
    /// Create the window state.
    pub fn new(init: AppSettingsInit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut me = Self {
            prefs: init.prefs,
            theme: init.theme,
            editor_px: init.editor_px,
            allow_outside: init.allow_outside,
            inputs: Vec::new(),
            proxy_err: None,
            timeout_err: None,
        };
        me.rebuild_inputs(window, cx);
        me
    }

    /// The current preferences (for tests).
    #[cfg(test)]
    pub fn prefs(&self) -> &NetPrefs {
        &self.prefs
    }

    fn rebuild_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut specs: Vec<(Field, &'static str, String)> = vec![
            (
                Field::ProxyUrl,
                "http://proxy.local:8080",
                self.prefs.proxy_url.clone(),
            ),
            (
                Field::NoProxy,
                "localhost,.corp.example,10.0.0.0/8",
                self.prefs.no_proxy.clone(),
            ),
            (
                Field::Timeout,
                "No limit",
                self.prefs
                    .timeout_ms
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
            ),
        ];
        for (i, c) in self.prefs.client_certs.iter().enumerate() {
            specs.push((
                Field::CertHost(i),
                "Host, e.g. *.example.com",
                c.host.clone(),
            ));
        }
        self.inputs = specs
            .into_iter()
            .map(|(field, ph, text)| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
                input.update(cx, |st, cx| st.set_value(text, window, cx));
                let sub = cx.subscribe(&input, move |this: &mut Self, input, ev, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        this.typed(field, &text, cx);
                    }
                });
                (field, input, sub)
            })
            .collect();
    }

    fn input(&self, f: Field) -> Option<&Entity<InputState>> {
        self.inputs
            .iter()
            .find(|(k, _, _)| *k == f)
            .map(|(_, i, _)| i)
    }

    fn typed(&mut self, f: Field, text: &str, cx: &mut Context<Self>) {
        match f {
            Field::ProxyUrl => self.prefs.proxy_url = text.trim().to_owned(),
            Field::NoProxy => self.prefs.no_proxy = text.trim().to_owned(),
            Field::Timeout => match parse_timeout(text) {
                Ok(v) => {
                    self.prefs.timeout_ms = v;
                    self.timeout_err = None;
                }
                Err(e) => self.timeout_err = Some(e),
            },
            Field::CertHost(i) => {
                if let Some(c) = self.prefs.client_certs.get_mut(i) {
                    c.host = text.trim().to_owned();
                }
            }
        }
        self.commit(cx);
    }

    /// Validate, then tell the app. Invalid input is kept in the form but not applied.
    fn commit(&mut self, cx: &mut Context<Self>) {
        self.proxy_err = if self.prefs.proxy_mode == ProxyMode::Custom {
            validate_proxy_url(&self.prefs.proxy_url).err().or_else(|| {
                self.prefs
                    .proxy_url
                    .is_empty()
                    .then(|| "Enter the proxy URL".to_owned())
            })
        } else {
            None
        };
        if self.proxy_err.is_none() && self.timeout_err.is_none() {
            cx.emit(AppSettingsEvent::Net(self.prefs.clone()));
        }
        cx.notify();
    }

    fn pick(&mut self, what: Pick, cx: &mut Context<Self>) {
        let fut = file_pick::pick_files(cx, false, "Choose file");
        cx.spawn(async move |this, cx| {
            let paths = fut.await;
            this.update(cx, |this, cx| this.picked(what, paths, cx))
                .ok();
        })
        .detach();
    }

    fn picked(&mut self, what: Pick, paths: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        let Some(p) = paths.and_then(|p| p.into_iter().next()) else {
            return;
        };
        let text = p.to_string_lossy().into_owned();
        match what {
            Pick::Ca => self.prefs.ca_bundles.push(text),
            Pick::Cert(i) => {
                if let Some(c) = self.prefs.client_certs.get_mut(i) {
                    c.cert_path = text;
                }
            }
            Pick::Key(i) => {
                if let Some(c) = self.prefs.client_certs.get_mut(i) {
                    c.key_path = Some(text);
                }
            }
        }
        self.commit(cx);
    }

    fn set_mode(&mut self, m: ProxyMode, cx: &mut Context<Self>) {
        self.prefs.proxy_mode = m;
        self.commit(cx);
    }

    fn set_editor_px(&mut self, px: f32, cx: &mut Context<Self>) {
        let px = px.clamp(EDITOR_PX_RANGE.0, EDITOR_PX_RANGE.1);
        self.editor_px = px;
        cx.emit(AppSettingsEvent::EditorPx(px));
        cx.notify();
    }
}

impl Render for AppSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let pr = self.prefs.clone();

        let section = |title: &str| {
            div()
                .flex()
                .flex_col()
                .gap(s(2.))
                .pt(s(6.))
                .child(label(title, p))
        };
        let field = |f: Field, mono: bool| {
            self.input(f)
                .map(|i| well(i, p, mono).into_any_element())
                .unwrap_or_else(|| div().into_any_element())
        };

        let theme_chips = div().flex().gap(s(6.)).children(
            [
                ("th-sys", "System", ThemeMode::System),
                ("th-light", "Light", ThemeMode::Light),
                ("th-dark", "Dark", ThemeMode::Dark),
            ]
            .map(|(id, name, m)| {
                chip(id, name, self.theme == m, p).on_click(cx.listener(move |this, _, _, cx| {
                    this.theme = m;
                    cx.emit(AppSettingsEvent::Theme(m));
                    cx.notify();
                }))
            }),
        );
        let px = self.editor_px;
        let size_row = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .child(
                small_btn("px-dn", "−", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_editor_px(px - 1.0, cx))),
            )
            .child(
                div()
                    .min_w(s(54.))
                    .text_center()
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child(format!("{px:.0} px")),
            )
            .child(
                small_btn("px-up", "+", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_editor_px(px + 1.0, cx))),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Editors and the response viewer (monospace)."),
            );

        let appearance = section("Appearance")
            .child(row("Theme", p).child(theme_chips))
            .child(row("Editor font size", p).child(size_row));

        let mode_chips = div().flex().gap(s(6.)).children(
            [
                ("px-sys", "System", ProxyMode::System),
                ("px-none", "No proxy", ProxyMode::None),
                ("px-custom", "Custom", ProxyMode::Custom),
            ]
            .map(|(id, name, m)| {
                chip(id, name, pr.proxy_mode == m, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_mode(m, cx)))
            }),
        );
        let proxy = section("Proxy")
            .child(row("Use", p).child(mode_chips))
            .when(pr.proxy_mode == ProxyMode::System, |d| {
                d.child(hint(
                    "Reads HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY from the environment."
                        .to_owned(),
                    p.faint,
                    p,
                ))
            })
            .when(pr.proxy_mode == ProxyMode::Custom, |d| {
                d.child(row("Proxy URL", p).child(field(Field::ProxyUrl, true)))
                    .when_some(self.proxy_err.clone(), |d, e| d.child(hint(e, p.err, p)))
            })
            .child(row("Bypass hosts", p).child(field(Field::NoProxy, true)))
            .child(hint(
                "Proxy credentials: put them in the URL of a request-level override, not here."
                    .to_owned(),
                p.faint,
                p,
            ));

        let min_chips = div().flex().gap(s(6.)).children(
            [
                ("tls-def", "Default (1.2)", None),
                ("tls-12", "1.2", Some(TlsVersion::V1_2)),
                ("tls-13", "1.3", Some(TlsVersion::V1_3)),
            ]
            .map(|(id, name, v)| {
                chip(id, name, pr.min_tls == v, p).on_click(cx.listener(move |this, _, _, cx| {
                    this.prefs.min_tls = v;
                    this.commit(cx);
                }))
            }),
        );
        let cas = pr.ca_bundles.iter().enumerate().map(|(i, path)| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .min_h(s(30.))
                .child(crate::panels::request::settings::path_chip(path.clone(), p))
                .child(small_btn(("ca-rm", i), "Remove", p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if i < this.prefs.ca_bundles.len() {
                            this.prefs.ca_bundles.remove(i);
                        }
                        this.commit(cx);
                    },
                )))
        });
        let tls = section("TLS and CA certificates")
            .child(
                checkbox("verify-tls", "Verify server certificates", pr.verify_tls, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.prefs.verify_tls = !this.prefs.verify_tls;
                        this.commit(cx);
                    }),
                ),
            )
            .when(!pr.verify_tls, |d| {
                d.child(hint(
                    "Unsafe: every request skips certificate checks. Prefer adding a CA bundle."
                        .to_owned(),
                    p.warn,
                    p,
                ))
            })
            .child(row("Lowest TLS version", p).child(min_chips))
            .child(div().flex().flex_col().children(cas))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(
                        small_btn("ca-add", "Add CA bundle (PEM)...", p)
                            .on_click(cx.listener(|this, _, _, cx| this.pick(Pick::Ca, cx))),
                    )
                    .child(
                        checkbox(
                            "ca-replace",
                            "Trust only these bundles",
                            pr.replace_system_roots,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.prefs.replace_system_roots = !this.prefs.replace_system_roots;
                            this.commit(cx);
                        })),
                    ),
            );

        let certs = pr.client_certs.iter().enumerate().map(|(i, c)| {
            let name = |s: &str| {
                std::path::Path::new(s)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| s.to_owned())
            };
            div()
                .flex()
                .flex_col()
                .gap(s(4.))
                .py(s(6.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(row("Host", p).child(field(Field::CertHost(i), true)))
                .child(
                    row("Certificate", p)
                        .child(crate::panels::request::settings::path_chip(
                            if c.cert_path.is_empty() {
                                "Not chosen".to_owned()
                            } else {
                                name(&c.cert_path)
                            },
                            p,
                        ))
                        .child(small_btn(("cert-pick", i), "Choose...", p).on_click(
                            cx.listener(move |this, _, _, cx| this.pick(Pick::Cert(i), cx)),
                        )),
                )
                .child(
                    row("Private key", p)
                        .child(crate::panels::request::settings::path_chip(
                            c.key_path
                                .as_deref()
                                .map(name)
                                .unwrap_or_else(|| "None (PKCS#12 bundle)".to_owned()),
                            p,
                        ))
                        .child(small_btn(("key-pick", i), "Choose...", p).on_click(
                            cx.listener(move |this, _, _, cx| this.pick(Pick::Key(i), cx)),
                        ))
                        .child(small_btn(("cert-rm", i), "Remove", p).on_click(cx.listener(
                            move |this, _, window, cx| {
                                if i < this.prefs.client_certs.len() {
                                    this.prefs.client_certs.remove(i);
                                }
                                this.rebuild_inputs(window, cx);
                                this.commit(cx);
                            },
                        ))),
                )
        });
        let client_certs = section("Client certificates (mTLS)")
            .children(certs)
            .child(div().flex().pt(s(4.)).child(
                small_btn("cert-add", "Add client certificate", p).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.prefs.client_certs.push(CertPref {
                            host: "*".into(),
                            ..CertPref::default()
                        });
                        this.rebuild_inputs(window, cx);
                        this.commit(cx);
                    },
                )),
            ))
            .child(hint(
                "Key passphrases are never stored here; set them on the request.".to_owned(),
                p.faint,
                p,
            ));

        let requests = section("Requests")
            .child(
                row("Default timeout (ms)", p)
                    .child(field(Field::Timeout, true).into_any_element()),
            )
            .when_some(self.timeout_err.clone(), |d, e| d.child(hint(e, p.err, p)))
            .child(
                checkbox(
                    "follow-redirects",
                    "Follow redirects",
                    pr.follow_redirects,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prefs.follow_redirects = !this.prefs.follow_redirects;
                    this.commit(cx);
                })),
            )
            .child(hint(
                "Applies to requests that do not set their own timeout or redirect handling."
                    .to_owned(),
                p.faint,
                p,
            ))
            .child(
                checkbox(
                    "allow-outside",
                    "Allow files outside the collection (uploads, certificates)",
                    self.allow_outside,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.allow_outside = !this.allow_outside;
                    cx.emit(AppSettingsEvent::AllowOutside(this.allow_outside));
                    cx.notify();
                })),
            );

        let python = if cfg!(feature = "python") {
            "Python scripts are on in this build (choose the language per script on the Scripts tab)."
        } else {
            "This build has no Python support. Rebuild with the `python` feature to run Python scripts."
        };
        let scripting = section("Scripting").child(hint(python.to_owned(), p.muted, p));

        let content = div()
            .flex()
            .flex_col()
            .p(s(16.))
            .gap(s(12.))
            .child(appearance)
            .child(proxy)
            .child(tls)
            .child(client_certs)
            .child(requests)
            .child(scripting);

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(s(40.))
                    .px(s(16.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Settings"),
                    )
                    .child(
                        small_btn("app-settings-close", "Close", p)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AppSettingsEvent::Close))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(vscroll(
                "app-settings-scroll",
                window,
                cx,
                content,
            )))
    }
}
