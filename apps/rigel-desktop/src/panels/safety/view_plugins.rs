//! Plugins tab: installed plugins, their manifest, requested capabilities and
//! the grants the user has given.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, PathPromptOptions, SharedString, Window, div};
use rigel_plugin::{Capabilities, FsAccess, InstalledPlugin, PluginStore};

use super::{Note, SafetyView, caption, note_line, small_btn};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, badge, empty_state_i, icon, vscroll};

/// State of the Plugins tab.
#[derive(Default)]
pub(super) struct State {
    pub(super) store: Option<PluginStore>,
    pub(super) list: Vec<InstalledPlugin>,
    pub(super) problems: Vec<String>,
    pub(super) sel: Option<String>,
    pub(super) confirm_remove: bool,
    pub(super) note: Note,
}

/// One requested capability and whether it is granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapRow {
    /// Human line (`network: api.example.com`).
    pub label: String,
    /// The user has granted it.
    pub granted: bool,
    /// A capability holding only this item, for grant and revoke.
    pub only: Capabilities,
    /// Needs a folder chosen before it can be granted.
    pub needs_dir: bool,
}

/// Every capability the plugin requests, one row each.
pub fn cap_rows(pl: &InstalledPlugin) -> Vec<CapRow> {
    let req = &pl.manifest.capabilities;
    let g = &pl.granted;
    let mut out = Vec::new();
    for h in &req.network {
        out.push(CapRow {
            label: format!("network: {h}"),
            granted: g.network.contains(h),
            only: Capabilities {
                network: vec![h.clone()],
                ..Capabilities::default()
            },
            needs_dir: false,
        });
    }
    for e in &req.env {
        out.push(CapRow {
            label: format!("env: {e}"),
            granted: g.env.contains(e),
            only: Capabilities {
                env: vec![e.clone()],
                ..Capabilities::default()
            },
            needs_dir: false,
        });
    }
    for x in &req.secrets {
        out.push(CapRow {
            label: format!("secret: {x}"),
            granted: g.secrets.contains(x),
            only: Capabilities {
                secrets: vec![x.clone()],
                ..Capabilities::default()
            },
            needs_dir: false,
        });
    }
    if let Some(fs) = &req.filesystem {
        let mode = if fs.write { "read/write" } else { "read-only" };
        out.push(CapRow {
            label: match g.filesystem.as_ref().and_then(|f| f.dir.as_ref()) {
                Some(d) => format!("filesystem: {mode} in {}", d.display()),
                None => format!("filesystem: {mode} in a folder you choose"),
            },
            granted: g.filesystem.as_ref().is_some_and(|f| f.dir.is_some()),
            only: Capabilities {
                filesystem: Some(FsAccess {
                    dir: None,
                    write: fs.write,
                }),
                ..Capabilities::default()
            },
            needs_dir: true,
        });
    }
    if req.time {
        out.push(CapRow {
            label: "time: read the clock".into(),
            granted: g.time,
            only: Capabilities {
                time: true,
                ..Capabilities::default()
            },
            needs_dir: false,
        });
    }
    if req.random {
        out.push(CapRow {
            label: "random: random bytes".into(),
            granted: g.random,
            only: Capabilities {
                random: true,
                ..Capabilities::default()
            },
            needs_dir: false,
        });
    }
    out
}

impl SafetyView {
    /// Use `store` instead of the default one (tests).
    #[cfg(test)]
    pub fn set_plugin_store(&mut self, store: PluginStore, cx: &mut Context<Self>) {
        self.plugins.store = Some(store);
        self.load_plugins(cx);
    }

    pub(super) fn load_plugins(&mut self, cx: &mut Context<Self>) {
        let store = self
            .plugins
            .store
            .get_or_insert_with(PluginStore::default_store)
            .clone();
        match store.list() {
            Ok((list, problems)) => {
                self.plugins.list = list;
                self.plugins.problems = problems;
            }
            Err(e) => {
                self.plugins.list.clear();
                self.plugins.note = Some((e.to_string(), true));
            }
        }
        if self
            .plugins
            .sel
            .as_ref()
            .is_none_or(|id| !self.plugins.list.iter().any(|p| &p.manifest.id == id))
        {
            self.plugins.sel = self.plugins.list.first().map(|p| p.manifest.id.clone());
        }
        self.plugins.confirm_remove = false;
        cx.notify();
    }

    fn plugin_store(&self) -> PluginStore {
        self.plugins
            .store
            .clone()
            .unwrap_or_else(PluginStore::default_store)
    }

    /// Install from a manifest, a `.wasm` file or a plugin folder.
    pub fn install_plugin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let store = self.plugin_store();
        self.blocking(
            cx,
            move || store.install_path(&path, None).map_err(|e| e.to_string()),
            |this, res, cx| {
                match res {
                    Ok(o) => {
                        let consent = o.needs_consent.describe();
                        this.plugins.note = Some((
                            if consent.is_empty() {
                                format!("Installed {} {}", o.id, o.version)
                            } else {
                                format!(
                                    "Installed {} {}: grant {} capability(ies) to let it work",
                                    o.id,
                                    o.version,
                                    consent.len()
                                )
                            },
                            false,
                        ));
                        this.plugins.sel = Some(o.id);
                    }
                    Err(e) => this.plugins.note = Some((format!("Install failed: {e}"), true)),
                }
                this.load_plugins(cx);
            },
        );
    }

    fn pick_plugin(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Install".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.install_plugin(p, cx)).ok();
            }
        })
        .detach();
    }

    /// Grant (`on`) or revoke one capability of plugin `id`.
    pub fn set_grant(&mut self, id: &str, cap: &Capabilities, on: bool, cx: &mut Context<Self>) {
        let store = self.plugin_store();
        let res = if on {
            store.grant(id, cap).map(|_| ())
        } else {
            store.revoke(id, Some(cap))
        };
        self.plugins.note = Some(match res {
            Ok(()) => (
                format!(
                    "{} {}",
                    if on { "Granted" } else { "Revoked" },
                    cap.describe().join(", ")
                ),
                false,
            ),
            Err(e) => (e.to_string(), true),
        });
        self.load_plugins(cx);
    }

    fn pick_fs_dir(&mut self, id: String, cap: Capabilities, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Allow access".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let mut cap = cap;
                if let Some(fs) = cap.filesystem.as_mut() {
                    fs.dir = Some(dir);
                }
                this.update(cx, |this, cx| this.set_grant(&id, &cap, true, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Uninstall plugin `id` and drop its grants.
    pub fn remove_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        self.plugins.note = Some(match self.plugin_store().remove(id) {
            Ok(()) => (format!("Removed {id}"), false),
            Err(e) => (e.to_string(), true),
        });
        self.load_plugins(cx);
    }

    pub(super) fn render_plugins(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let install = small_btn(
            "plug-install",
            "Install from file",
            Some("download"),
            BtnKind::Primary,
            p,
        )
        .on_click(cx.listener(|this, _, _, cx| this.pick_plugin(cx)));
        if self.plugins.list.is_empty() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .child(empty_state_i(
                    "plug",
                    "No plugins installed",
                    "Plugins are sandboxed WebAssembly components (database drivers, importers, auth schemes, script libraries). They get no access until you grant it.",
                    Some(install.into_any_element()),
                    p,
                ))
                .children(note_line(&self.plugins.note, p).map(|n| div().p(s(14.)).child(n)))
                .into_any_element();
        }
        let mut list = div().flex().flex_col().gap(s(2.));
        for pl in &self.plugins.list {
            let id = pl.manifest.id.clone();
            let on = self.plugins.sel.as_deref() == Some(id.as_str());
            let missing = !pl.missing.is_empty();
            let sel = id.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("plug-{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .h(s(40.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .bg(p.c(if on { p.raised } else { p.bg }))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.plugins.sel = Some(sel.clone());
                        this.plugins.confirm_remove = false;
                        cx.notify();
                    }))
                    .child(icon("plug", 15.0, p.c(p.muted)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .overflow_hidden()
                                    .child(SharedString::from(id.clone())),
                            )
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(SharedString::from(pl.manifest.version.clone())),
                            ),
                    )
                    .when(missing, |d| d.child(badge("needs grant", p.c(p.warn)))),
            );
        }
        let sidebar = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(260.))
            .min_h_0()
            .p(s(10.))
            .gap(s(8.))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(install)
            .child(list)
            .children(self.plugins.problems.iter().map(|m| {
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.err))
                    .child(SharedString::from(m.clone()))
            }));
        let detail = self.plugin_detail(p, window, cx);
        div()
            .flex()
            .size_full()
            .min_h_0()
            .child(sidebar)
            .child(div().flex_1().min_w_0().min_h_0().child(detail))
            .into_any_element()
    }

    fn plugin_detail(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pl) = self
            .plugins
            .sel
            .as_ref()
            .and_then(|id| self.plugins.list.iter().find(|x| &x.manifest.id == id))
            .cloned()
        else {
            return div().into_any_element();
        };
        let id = pl.manifest.id.clone();
        let kinds = pl
            .manifest
            .kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(", ");
        let rows = cap_rows(&pl);
        let mut caps = div().flex().flex_col();
        if rows.is_empty() {
            caps = caps.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("This plugin asks for nothing: it runs with no network, files, environment or secrets."),
            );
        }
        for (i, r) in rows.into_iter().enumerate() {
            let (pid, cap) = (id.clone(), r.only.clone());
            let btn_id = SharedString::from(format!("cap-{id}-{i}"));
            let action =
                if r.granted {
                    small_btn(btn_id, "Revoke", None, BtnKind::Secondary, p).on_click(
                        cx.listener(move |this, _, _, cx| this.set_grant(&pid, &cap, false, cx)),
                    )
                } else if r.needs_dir {
                    small_btn(
                        btn_id,
                        "Choose folder...",
                        Some("folder-open"),
                        BtnKind::Primary,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_fs_dir(pid.clone(), cap.clone(), cx)
                    }))
                } else {
                    small_btn(btn_id, "Grant", Some("check"), BtnKind::Primary, p).on_click(
                        cx.listener(move |this, _, _, cx| this.set_grant(&pid, &cap, true, cx)),
                    )
                };
            caps = caps.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .min_h(s(36.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(icon(
                        if r.granted {
                            "circle-check"
                        } else {
                            "circle-alert"
                        },
                        15.0,
                        p.c(if r.granted { p.ok } else { p.warn }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::M))
                            .overflow_hidden()
                            .child(SharedString::from(r.label)),
                    )
                    .child(badge(
                        if r.granted { "GRANTED" } else { "NOT GRANTED" },
                        p.c(if r.granted { p.ok } else { p.faint }),
                    ))
                    .child(action),
            );
        }
        let remove_id = id.clone();
        let revoke_id = id.clone();
        let confirm = self.plugins.confirm_remove;
        let content = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .p(s(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(id.clone())),
                    )
                    .child(badge(format!("v{}", pl.manifest.version), p.c(p.muted)))
                    .child(badge(kinds, p.c(p.accent)))
                    .child(div().flex_1())
                    .child(
                        small_btn("plug-revoke-all", "Revoke all", None, BtnKind::Secondary, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.plugins.note = Some(
                                    match this.plugin_store().revoke(&revoke_id, None) {
                                        Ok(()) => ("Revoked every grant".into(), false),
                                        Err(e) => (e.to_string(), true),
                                    },
                                );
                                this.load_plugins(cx);
                            })),
                    )
                    .child(if confirm {
                        small_btn("plug-remove-yes", "Confirm remove", None, BtnKind::Danger, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_plugin(&remove_id, cx)
                            }))
                    } else {
                        small_btn("plug-remove", "Remove", Some("trash-2"), BtnKind::Danger, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plugins.confirm_remove = true;
                                cx.notify();
                            }))
                    }),
            )
            .child(
                div()
                    .text_size(s(font::M))
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(pl.manifest.description.clone())),
            )
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .font_family(font::MONO)
                    .child(SharedString::from(format!("sha256 {}", pl.manifest.sha256))),
            )
            .children(note_line(&self.plugins.note, p))
            .child(caption("Requested capabilities", p))
            .child(caps)
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Everything is denied unless granted here. Updating a plugin keeps only the grants it still asks for."),
            );
        vscroll("plug-scroll", window, cx, content).into_any_element()
    }
}
