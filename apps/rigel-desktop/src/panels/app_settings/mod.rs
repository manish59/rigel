//! App settings window: appearance, proxy, TLS and client certificates,
//! default timeout and redirects, files outside the collection, scripting info, updates.
//!
//! The view edits a [`prefs::NetPrefs`] copy and emits events; `AppView`
//! persists them and applies them to sends (see `host.rs`).

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, IntoElement, SharedString, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::{ProxyMode, ScriptLang, TlsVersion};

use super::request::settings::form::parse_timeout;
use crate::model::{AutosaveMode, EDITOR_PX_RANGE, OutsideFiles, ThemeMode};
use crate::theme::{font, pal, radius, s};
use crate::ui::{
    BtnKind, BtnSize, button, field_box, icon, menu_item, reset_link, select_trigger,
    settings_card, settings_group, settings_row, switch, vscroll,
};
use crate::widgets::file_pick;

pub mod assistants;
pub mod open;
pub mod prefs;
#[cfg(test)]
mod tests;
pub mod update_demo;
mod updates;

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
    /// What picking a file outside the collection does.
    OutsideFiles(OutsideFiles),
    /// Open the "Report a problem" sheet.
    ReportProblem,
    /// Language of new scripts.
    ScriptLang(ScriptLang),
    /// When edited requests are saved to their files.
    Autosave(AutosaveMode),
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
    /// What picking a file outside the collection does.
    pub outside_files: OutsideFiles,
    /// The app's update controller (Settings > Updates).
    pub updater: Entity<crate::updater::Updater>,
    /// Open on the Updates section.
    pub open_updates: bool,
    /// Language of new scripts.
    pub script_lang: ScriptLang,
    /// When edited requests are saved to their files.
    pub autosave: AutosaveMode,
    /// Where Settings > AI assistants looks (the real home, or a fake one in tests).
    pub assistants_env: assistants::Env,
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
    outside_files: OutsideFiles,
    script_lang: ScriptLang,
    autosave: AutosaveMode,
    assist: assistants::Assistants,
    inputs: Vec<(Field, Entity<InputState>, Subscription)>,
    proxy_err: Option<String>,
    timeout_err: Option<String>,
    section: Section,
    menu: Option<&'static str>,
    updater: Entity<crate::updater::Updater>,
    /// The package-manager command was copied.
    copied: bool,
    /// The error details are expanded.
    show_details: bool,
    _upd_sub: Subscription,
}

impl EventEmitter<AppSettingsEvent> for AppSettingsView {}

impl AppSettingsView {
    /// Create the window state.
    pub fn new(init: AppSettingsInit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let upd_sub = cx.observe(&init.updater, |_, _, cx| cx.notify());
        let mut me = Self {
            prefs: init.prefs,
            theme: init.theme,
            editor_px: init.editor_px,
            outside_files: init.outside_files,
            script_lang: init.script_lang,
            autosave: init.autosave,
            assist: assistants::Assistants::new(init.assistants_env),
            inputs: Vec::new(),
            proxy_err: None,
            timeout_err: None,
            section: if init.open_updates {
                Section::Updates
            } else {
                Section::Appearance
            },
            menu: None,
            updater: init.updater,
            copied: false,
            show_details: false,
            _upd_sub: upd_sub,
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

/// A section of the settings window (left navigation).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Network,
    Security,
    Requests,
    Scripting,
    Assistants,
    Updates,
}

impl Section {
    const ALL: [Section; 7] = [
        Section::Appearance,
        Section::Network,
        Section::Security,
        Section::Requests,
        Section::Scripting,
        Section::Assistants,
        Section::Updates,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Network => "Proxy",
            Section::Security => "TLS and certificates",
            Section::Requests => "Requests",
            Section::Scripting => "Scripting",
            Section::Assistants => "AI assistants",
            Section::Updates => "Updates",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::Appearance => "palette",
            Section::Network => "network",
            Section::Security => "shield-check",
            Section::Requests => "sliders-horizontal",
            Section::Scripting => "terminal",
            Section::Assistants => "plug",
            Section::Updates => "download",
        }
    }
}

/// The "Files outside the collection" choices, in menu order.
const OUTSIDE_MODES: [OutsideFiles; 3] =
    [OutsideFiles::Ask, OutsideFiles::Copy, OutsideFiles::InPlace];

/// The "Save edits to files automatically" choices, in menu order.
const AUTOSAVE_MODES: [AutosaveMode; 3] =
    [AutosaveMode::Pause, AutosaveMode::Switch, AutosaveMode::Off];

/// Network log memory budgets offered (MiB) and their labels.
const NETLOG_MEM_MB: [u32; 7] = [8, 16, 24, 32, 64, 128, 256];
const NETLOG_MEM_LABELS: [&str; 7] = [
    "8 MB", "16 MB", "24 MB", "32 MB", "64 MB", "128 MB", "256 MB",
];

/// Options of the select menus, by menu key.
fn menu_options(key: &str) -> &'static [&'static str] {
    match key {
        "theme" => &["System", "Light", "Dark"],
        "proxy" => &["System", "No proxy", "Custom"],
        "channel" => &["Stable", "Beta"],
        "outside" => &["Ask", "Copy into the project", "Use in place"],
        "script_lang" => &["Python", "JavaScript"],
        "autosave" => &[
            "After a pause",
            "When you switch tabs or leave the app",
            "Off",
        ],
        "netlog_mem" => &NETLOG_MEM_LABELS,
        _ => &["Default (1.2)", "1.2", "1.3"],
    }
}

impl AppSettingsView {
    fn choose(&mut self, key: &str, ix: usize, cx: &mut Context<Self>) {
        match key {
            "theme" => {
                let m = [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark][ix];
                self.theme = m;
                cx.emit(AppSettingsEvent::Theme(m));
                cx.notify();
            }
            "proxy" => self.set_mode(
                [ProxyMode::System, ProxyMode::None, ProxyMode::Custom][ix],
                cx,
            ),
            "channel" => self.choose_channel(ix, cx),
            "outside" => {
                let m = OUTSIDE_MODES[ix];
                self.outside_files = m;
                cx.emit(AppSettingsEvent::OutsideFiles(m));
                cx.notify();
            }
            "autosave" => {
                let m = AUTOSAVE_MODES[ix];
                self.autosave = m;
                cx.emit(AppSettingsEvent::Autosave(m));
                cx.notify();
            }
            "netlog_mem" => {
                crate::panels::netlog::service::netlog().set_memory_mb(NETLOG_MEM_MB[ix]);
                cx.notify();
            }
            "script_lang" => {
                let l = [ScriptLang::Python, ScriptLang::Js][ix];
                self.script_lang = l;
                cx.emit(AppSettingsEvent::ScriptLang(l));
                cx.notify();
            }
            _ => {
                self.prefs.min_tls = [None, Some(TlsVersion::V1_2), Some(TlsVersion::V1_3)][ix];
                self.commit(cx);
            }
        }
    }

    /// A select: trigger plus a floating menu of the key's options.
    fn select(
        &self,
        key: &'static str,
        current: usize,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let open = self.menu == Some(key);
        let opts = menu_options(key);
        let trigger = select_trigger(
            SharedString::from(format!("sel-{key}")),
            opts[current],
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
                list = list.child(
                    menu_item(("selopt", i), check, name, None, false, p).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.menu = None;
                            this.choose(key, i, cx);
                        },
                    )),
                );
            }
            gpui_component::layer::deferred(list).with_priority(10)
        });
        div()
            .relative()
            .w_full()
            .child(trigger)
            .children(menu)
            .into_any_element()
    }

    fn field_ctl(
        &self,
        f: Field,
        suffix: Option<&'static str>,
        p: crate::theme::Palette,
    ) -> gpui::AnyElement {
        let Some(i) = self.input(f) else {
            return div().into_any_element();
        };
        field_box(p)
            .font_family(font::MONO)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(i)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                ),
            )
            .children(suffix.map(|t| {
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child(t)
            }))
            .into_any_element()
    }

    fn appearance(&self, p: crate::theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let px = self.editor_px;
        let theme_ix = match self.theme {
            ThemeMode::System => 0,
            ThemeMode::Light => 1,
            ThemeMode::Dark => 2,
        };
        let stepper = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .when((px - 13.0).abs() > f32::EPSILON, |d| {
                d.child(
                    reset_link("px-reset", p)
                        .on_click(cx.listener(|this, _, _, cx| this.set_editor_px(13.0, cx))),
                )
            })
            .child(
                button(
                    "px-dn",
                    "-",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_editor_px(px - 1.0, cx))),
            )
            .child(
                div()
                    .w(s(52.))
                    .text_center()
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child(format!("{px:.0} px")),
            )
            .child(
                button(
                    "px-up",
                    "+",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_editor_px(px + 1.0, cx))),
            );
        let theme_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .w_full()
            .when(theme_ix != 0, |d| {
                d.child(
                    reset_link("theme-reset", p)
                        .on_click(cx.listener(|this, _, _, cx| this.choose("theme", 0, cx))),
                )
            })
            .child(self.select("theme", theme_ix, p, cx));
        settings_group("Appearance", "How Rigel looks on this device.", p).child(
            settings_card(p)
                .child(settings_row(
                    "Theme",
                    Some("Follow the system or force light or dark."),
                    true,
                    theme_ctl,
                    p,
                ))
                .child(settings_row(
                    "Editor font size",
                    Some("Editors and the response viewer (monospace)."),
                    false,
                    stepper,
                    p,
                )),
        )
    }

    fn proxy_group(&self, p: crate::theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let pr = &self.prefs;
        let mode_ix = match pr.proxy_mode {
            ProxyMode::System => 0,
            ProxyMode::None => 1,
            ProxyMode::Custom => 2,
        };
        let mode_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .w_full()
            .when(mode_ix != 0, |d| {
                d.child(
                    reset_link("proxy-reset", p)
                        .on_click(cx.listener(|this, _, _, cx| this.choose("proxy", 0, cx))),
                )
            })
            .child(self.select("proxy", mode_ix, p, cx));
        let mut card = settings_card(p).child(settings_row(
            "Proxy",
            Some(if pr.proxy_mode == ProxyMode::System {
                "Reads HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY."
            } else {
                "Where requests are sent through."
            }),
            true,
            mode_ctl,
            p,
        ));
        if pr.proxy_mode == ProxyMode::Custom {
            let help = self
                .proxy_err
                .clone()
                .unwrap_or_else(|| "http://, https://, socks5:// or socks5h://".to_owned());
            card = card.child(settings_row(
                "Proxy URL",
                Some(&help),
                false,
                self.field_ctl(Field::ProxyUrl, None, p),
                p,
            ));
        }
        card = card.child(settings_row(
            "Bypass hosts",
            Some("Comma separated hosts, suffixes or CIDRs. Credentials go in the URL of a request override."),
            false,
            self.field_ctl(Field::NoProxy, None, p),
            p,
        ));
        settings_group("Proxy", "Route traffic through a proxy server.", p).child(card)
    }

    fn tls_group(&self, p: crate::theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let pr = &self.prefs;
        let tls_ix = match pr.min_tls {
            None => 0,
            Some(TlsVersion::V1_2) => 1,
            Some(_) => 2,
        };
        let verify_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .when(!pr.verify_tls, |d| {
                d.child(
                    reset_link("verify-reset", p).on_click(cx.listener(|this, _, _, cx| {
                        this.prefs.verify_tls = true;
                        this.commit(cx);
                    })),
                )
            })
            .child(switch("verify-tls", pr.verify_tls, p).on_click(cx.listener(
                |this, _, _, cx| {
                    this.prefs.verify_tls = !this.prefs.verify_tls;
                    this.commit(cx);
                },
            )));
        let min_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .w_full()
            .when(tls_ix != 0, |d| {
                d.child(
                    reset_link("tls-reset", p)
                        .on_click(cx.listener(|this, _, _, cx| this.choose("tls", 0, cx))),
                )
            })
            .child(self.select("tls", tls_ix, p, cx));
        let cas = pr.ca_bundles.iter().enumerate().map(|(i, path)| {
            settings_row(
                "CA bundle",
                Some(path),
                false,
                button(
                    ("ca-rm", i),
                    "Remove",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if i < this.prefs.ca_bundles.len() {
                        this.prefs.ca_bundles.remove(i);
                    }
                    this.commit(cx);
                })),
                p,
            )
        });
        let replace = switch("ca-replace", pr.replace_system_roots, p).on_click(cx.listener(
            |this, _, _, cx| {
                this.prefs.replace_system_roots = !this.prefs.replace_system_roots;
                this.commit(cx);
            },
        ));
        let tls = settings_group("TLS", "Certificate checks and trusted authorities.", p).child(
            settings_card(p)
                .child(settings_row(
                    "Verify server certificates",
                    Some(if pr.verify_tls {
                        "Reject servers whose certificate cannot be verified."
                    } else {
                        "Unsafe: every request skips certificate checks."
                    }),
                    true,
                    verify_ctl,
                    p,
                ))
                .child(settings_row(
                    "Lowest TLS version",
                    Some("Refuse connections below this version."),
                    false,
                    min_ctl,
                    p,
                ))
                .children(cas)
                .child(settings_row(
                    "Trust only added bundles",
                    Some("Ignore the system root store."),
                    false,
                    replace,
                    p,
                ))
                .child(settings_row(
                    "Add CA bundle",
                    Some("A PEM file with extra trusted authorities."),
                    false,
                    button(
                        "ca-add",
                        "Choose file...",
                        Some("plus"),
                        BtnKind::Secondary,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.pick(Pick::Ca, cx))),
                    p,
                )),
        );

        let certs = pr.client_certs.iter().enumerate().map(|(i, c)| {
            let name = |s: &str| {
                std::path::Path::new(s)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| s.to_owned())
            };
            let cert = if c.cert_path.is_empty() {
                "Not chosen".to_owned()
            } else {
                name(&c.cert_path)
            };
            let key = c
                .key_path
                .as_deref()
                .map(name)
                .unwrap_or_else(|| "None (PKCS#12 bundle)".to_owned());
            settings_card(p)
                .mb(s(12.))
                .child(settings_row(
                    "Host",
                    Some("Pattern such as *.example.com"),
                    true,
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .w_full()
                        .child(self.field_ctl(Field::CertHost(i), None, p)),
                    p,
                ))
                .child(settings_row(
                    "Certificate",
                    Some(&cert),
                    false,
                    button(
                        ("cert-pick", i),
                        "Choose...",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(Pick::Cert(i), cx))),
                    p,
                ))
                .child(settings_row(
                    "Private key",
                    Some(&key),
                    false,
                    button(
                        ("key-pick", i),
                        "Choose...",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(Pick::Key(i), cx))),
                    p,
                ))
                .child(settings_row(
                    "Remove",
                    None,
                    false,
                    button(
                        ("cert-rm", i),
                        "Remove certificate",
                        None,
                        BtnKind::Danger,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if i < this.prefs.client_certs.len() {
                            this.prefs.client_certs.remove(i);
                        }
                        this.rebuild_inputs(window, cx);
                        this.commit(cx);
                    })),
                    p,
                ))
        });
        let mtls = settings_group(
            "Client certificates (mTLS)",
            "Present a certificate to hosts that ask for one. Key passphrases are never stored here.",
            p,
        )
        .children(certs)
        .child(
            div().flex().child(
                button(
                    "cert-add",
                    "Add client certificate",
                    Some("plus"),
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.prefs.client_certs.push(CertPref {
                        host: "*".into(),
                        ..CertPref::default()
                    });
                    this.rebuild_inputs(window, cx);
                    this.commit(cx);
                })),
            ),
        );
        div().flex().flex_col().gap(s(28.)).child(tls).child(mtls)
    }

    fn requests_group(&self, p: crate::theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let pr = &self.prefs;
        let timeout_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .w_full()
            .when(pr.timeout_ms.is_some(), |d| {
                d.child(reset_link("timeout-reset", p).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.prefs.timeout_ms = None;
                        this.timeout_err = None;
                        this.rebuild_inputs(window, cx);
                        this.commit(cx);
                    },
                )))
            })
            .child(self.field_ctl(Field::Timeout, Some("ms"), p));
        let redirect_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .when(!pr.follow_redirects, |d| {
                d.child(
                    reset_link("redir-reset", p).on_click(cx.listener(|this, _, _, cx| {
                        this.prefs.follow_redirects = true;
                        this.commit(cx);
                    })),
                )
            })
            .child(
                switch("follow-redirects", pr.follow_redirects, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prefs.follow_redirects = !this.prefs.follow_redirects;
                        this.commit(cx);
                    },
                )),
            );
        let outside_ix = OUTSIDE_MODES
            .iter()
            .position(|m| *m == self.outside_files)
            .unwrap_or(0);
        let outside_ctl = self.select("outside", outside_ix, p, cx);
        let autosave_ix = AUTOSAVE_MODES
            .iter()
            .position(|m| *m == self.autosave)
            .unwrap_or(0);
        let autosave_ctl = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .w_full()
            .when(autosave_ix != 0, |d| {
                d.child(
                    reset_link("autosave-reset", p)
                        .on_click(cx.listener(|this, _, _, cx| this.choose("autosave", 0, cx))),
                )
            })
            .child(self.select("autosave", autosave_ix, p, cx));
        let log = crate::panels::netlog::service::netlog();
        let mem_mb = log.memory_mb();
        let mem_ix = NETLOG_MEM_MB
            .iter()
            .position(|m| *m >= mem_mb)
            .unwrap_or(NETLOG_MEM_MB.len() - 1);
        let mem_ctl = self.select("netlog_mem", mem_ix, p, cx);
        let mem_help = format!(
            "Response and request bodies the Network log keeps in memory, newest first. \
             Older bodies stay on disk and load when you open them. In use: {}.",
            crate::model::human_size(log.memory_used())
        );
        let timeout_help = self.timeout_err.clone().unwrap_or_else(|| {
            "Applies to requests that do not set their own. Empty means no limit.".to_owned()
        });
        settings_group("Requests", "Defaults for every request you send.", p).child(
            settings_card(p)
                .child(settings_row(
                    "Default timeout",
                    Some(&timeout_help),
                    true,
                    timeout_ctl,
                    p,
                ))
                .child(settings_row(
                    "Follow redirects",
                    Some("Applies to requests that do not set their own redirect handling."),
                    false,
                    redirect_ctl,
                    p,
                ))
                .child(settings_row(
                    "Save edits to files automatically",
                    Some(
                        "Saved requests only. A file changed on disk by someone else is never \
                         overwritten: you choose Reload or Keep mine first.",
                    ),
                    false,
                    autosave_ctl,
                    p,
                ))
                .child(settings_row(
                    "Files outside the project",
                    Some(
                        "When you pick one: ask, copy it into the project (teammates and \
                         CI get it), or use it from where it is (this computer only).",
                    ),
                    false,
                    outside_ctl,
                    p,
                ))
                .child(settings_row(
                    "Network log memory",
                    Some(&mem_help),
                    false,
                    mem_ctl,
                    p,
                )),
        )
    }
}

impl Render for AppSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let nav = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(210.))
            .h_full()
            .gap(s(2.))
            .p(s(12.))
            .border_r_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.raised).opacity(0.5))
            .children(Section::ALL.into_iter().enumerate().map(|(i, sec)| {
                let on = self.section == sec;
                crate::qa::idiv(("set-nav", i))
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .h(s(32.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .tab_index(0)
                    .when(on, |d| {
                        d.bg(p.c(p.panel))
                            .text_color(p.c(p.text))
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(!on, |d| {
                        d.text_color(p.c(p.muted))
                            .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = sec;
                        this.menu = None;
                        if sec == Section::Assistants {
                            this.ensure_assistants(cx);
                        }
                        cx.notify();
                    }))
                    .child(icon(
                        sec.icon(),
                        15.0,
                        if on { p.c(p.accent) } else { p.c(p.muted) },
                    ))
                    .child(sec.title())
            }))
            .child(div().flex_1())
            .child(
                crate::qa::idiv("set-report-problem")
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .h(s(32.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(AppSettingsEvent::ReportProblem)))
                    .child(icon("bug", 15.0, p.c(p.muted)))
                    .child("Report a problem…"),
            );

        let python = if cfg!(feature = "python") {
            "Python scripts are on in this build. Choose the language per script on the Scripts tab."
        } else {
            "This build has no Python support. Rebuild with the `python` feature to run Python scripts."
        };
        let body: gpui::AnyElement =
            match self.section {
                Section::Appearance => self.appearance(p, cx).into_any_element(),
                Section::Network => self.proxy_group(p, cx).into_any_element(),
                Section::Security => self.tls_group(p, cx).into_any_element(),
                Section::Requests => self.requests_group(p, cx).into_any_element(),
                Section::Updates => self.updates_section(p, cx).into_any_element(),
                Section::Assistants => self.assistants_section(p, cx),
                Section::Scripting => {
                    let lang_ix = usize::from(self.script_lang == ScriptLang::Js);
                    settings_group("Scripting", "Script languages available in this build.", p)
                    .child(settings_card(p).child(settings_row(
                        "Default script language",
                        Some("New scripts start in this language. Existing scripts keep theirs."),
                        true,
                        div().w(s(200.)).child(self.select("script_lang", lang_ix, p, cx)),
                        p,
                    )))
                    .child(settings_card(p).child(settings_row(
                        "Languages",
                        Some(python),
                        true,
                        div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                            if cfg!(feature = "python") {
                                "JavaScript, Python"
                            } else {
                                "JavaScript"
                            },
                        ),
                        p,
                    )))
                    .into_any_element()
                }
            };
        let content = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(s(820.))
            .p(s(24.))
            .child(body);

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(s(48.))
                    .px(s(16.))
                    .gap(s(10.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(icon("settings", 16.0, p.c(p.muted)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Settings"),
                    )
                    .child(
                        button(
                            "app-settings-close",
                            "Close",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AppSettingsEvent::Close))),
                    ),
            )
            .child(div().flex().flex_1().min_h_0().child(nav).child(
                div().flex_1().min_w_0().h_full().child(vscroll(
                    "app-settings-scroll",
                    window,
                    cx,
                    content,
                )),
            ))
    }
}
