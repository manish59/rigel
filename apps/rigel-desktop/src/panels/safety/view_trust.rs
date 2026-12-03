//! Trusted folders tab: what restricted mode does, the list of trusted
//! folders, trust and revoke.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, PathPromptOptions, SharedString, Window, div};
use rigel_workspace::{TrustEntry, TrustStore};

use super::{Note, SafetyEvent, SafetyView, caption, note_line, small_btn};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, badge, empty_state_i, icon, vscroll};

/// What restricted mode withholds, shown for an untrusted collection.
pub const RESTRICTED: &[&str] = &[
    "Scripts are skipped (pre-request, tests, teardown).",
    "Request-level proxy and TLS overrides are ignored.",
    "File bodies and multipart files are not read.",
    "External secret references (Vault, AWS, ...) are not fetched.",
    "The collection's own policy file is not applied.",
];

/// State of the Trusted folders tab.
#[derive(Default)]
pub(super) struct State {
    pub(super) entries: Vec<TrustEntry>,
    pub(super) store: Option<TrustStore>,
    /// Folder whose revoke awaits a second click.
    pub(super) confirm: Option<PathBuf>,
    pub(super) note: Note,
}

/// Trust `path` in `store`; the entries afterwards.
pub fn trust_folder(store: &TrustStore, path: &Path) -> Result<Vec<TrustEntry>, String> {
    store.trust(path).map_err(|e| e.to_string())?;
    Ok(store.list())
}

/// Stop trusting exactly `path`; the entries afterwards.
pub fn revoke_folder(store: &TrustStore, path: &Path) -> Result<Vec<TrustEntry>, String> {
    if !store.revoke(path).map_err(|e| e.to_string())? {
        return Err("That folder is not listed itself; a parent folder may cover it".into());
    }
    Ok(store.list())
}

impl SafetyView {
    /// Use `store` instead of the app's (tests).
    #[cfg(test)]
    pub fn set_trust_store(&mut self, store: TrustStore) {
        self.trust.store = Some(store);
    }

    pub(super) fn load_trust(&mut self, cx: &mut Context<Self>) {
        if self.trust.store.is_none() {
            self.trust.store = crate::trust::store();
        }
        self.trust.entries = self
            .trust
            .store
            .as_ref()
            .map(TrustStore::list)
            .unwrap_or_default();
        self.trust.confirm = None;
        cx.notify();
    }

    /// Trust `path` (a folder the user picked, or the open collection).
    pub fn trust_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(store) = self.trust.store.clone() else {
            self.trust.note = Some(("No config directory to store trust in".into(), true));
            return;
        };
        match trust_folder(&store, path) {
            Ok(list) => {
                self.trust.entries = list;
                self.trust.note = Some((format!("Trusted {}", path.display()), false));
                self.after_trust_change(cx);
            }
            Err(e) => self.trust.note = Some((e, true)),
        }
        cx.notify();
    }

    /// Revoke trust in `path`.
    pub fn revoke_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(store) = self.trust.store.clone() else {
            return;
        };
        self.trust.confirm = None;
        match revoke_folder(&store, path) {
            Ok(list) => {
                self.trust.entries = list;
                self.trust.note = Some((format!("Revoked {}", path.display()), false));
                self.after_trust_change(cx);
            }
            Err(e) => self.trust.note = Some((e, true)),
        }
        cx.notify();
    }

    fn after_trust_change(&mut self, cx: &mut Context<Self>) {
        if let (Some(root), Some(store)) = (self.ctx.root.as_ref(), self.trust.store.as_ref()) {
            self.ctx.trusted = store.is_trusted(root);
        }
        cx.emit(SafetyEvent::TrustChanged);
    }

    fn pick_trust_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Trust".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.trust_path(&p, cx)).ok();
            }
        })
        .detach();
    }

    pub(super) fn render_trust(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = self.ctx.root.clone();
        let trusted = self.ctx.trusted;
        let this_card = root.as_ref().map(|r| {
            let (label, col, ic) = if trusted {
                ("Trusted", p.ok, "shield-check")
            } else {
                ("Restricted mode", p.warn, "triangle-alert")
            };
            let r2 = r.clone();
            let r3 = r.clone();
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(8.))
                .p(s(12.))
                .rounded(s(radius::L))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon(ic, 16.0, p.c(col)))
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(
                                    self.ctx
                                        .collection
                                        .clone()
                                        .unwrap_or_else(|| "This collection".into()),
                                )),
                        )
                        .child(badge(label, p.c(col)))
                        .child(div().flex_1())
                        .child(if trusted {
                            small_btn("trust-revoke-this", "Revoke trust", None, BtnKind::Danger, p)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke_path(&r2, cx)
                                }))
                        } else {
                            small_btn(
                                "trust-this",
                                "Trust this collection",
                                Some("shield-check"),
                                BtnKind::Primary,
                                p,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.trust_path(&r3, cx)))
                        }),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(SharedString::from(r.display().to_string())),
                )
                .when(!trusted, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(3.))
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child("Restricted mode keeps a collection from someone else safe to open:"),
                            )
                            .children(RESTRICTED.iter().map(|t| {
                                div()
                                    .flex()
                                    .gap(s(6.))
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child(icon("minus", 12.0, p.c(p.faint)))
                                    .child(*t)
                            })),
                    )
                })
        });

        let mut rows = div().flex().flex_col();
        for e in self.trust.entries.clone() {
            let path = e.path.clone();
            let confirming = self.trust.confirm.as_deref() == Some(path.as_path());
            let (p1, p2) = (path.clone(), path.clone());
            rows = rows.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .min_h(s(40.))
                    .py(s(4.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(icon("folder", 16.0, p.c(p.muted)))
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
                                    .child(SharedString::from(path.display().to_string())),
                            )
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.faint))
                                    .overflow_hidden()
                                    .child(SharedString::from(match &e.remote {
                                        Some(r) => format!("Trusted {} - {r}", e.date),
                                        None => format!("Trusted {}", e.date),
                                    })),
                            ),
                    )
                    .child(if confirming {
                        small_btn(
                            SharedString::from(format!("tr-yes-{}", path.display())),
                            "Confirm revoke",
                            None,
                            BtnKind::Danger,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.revoke_path(&p1, cx)))
                    } else {
                        small_btn(
                            SharedString::from(format!("tr-rev-{}", path.display())),
                            "Revoke",
                            Some("trash-2"),
                            BtnKind::Secondary,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.trust.confirm = Some(p2.clone());
                            cx.notify();
                        }))
                    }),
            );
        }
        let list: AnyElement = if self.trust.entries.is_empty() {
            empty_state_i(
                "shield-check",
                "No trusted folders",
                "Collections you open from elsewhere run in restricted mode until you trust them. A trusted folder covers everything inside it.",
                None,
                p,
            )
            .into_any_element()
        } else {
            rows.into_any_element()
        };

        let content =
            div()
                .flex()
                .flex_col()
                .gap(s(12.))
                .p(s(14.))
                .children(this_card)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(caption("Trusted folders", p))
                        .child(div().flex_1())
                        .child(
                            small_btn(
                                "trust-add",
                                "Trust a folder",
                                Some("folder-plus"),
                                BtnKind::Secondary,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.pick_trust_folder(cx))),
                        ),
                )
                .children(note_line(&self.trust.note, p))
                .child(list)
                .child(div().text_size(s(font::S)).text_color(p.c(p.faint)).child(
                    SharedString::from(match self.trust.store.as_ref() {
                        Some(s) => format!(
                            "Stored in {} (never inside a collection).",
                            s.file().display()
                        ),
                        None => {
                            "No config directory is available, so trust cannot be saved.".into()
                        }
                    }),
                ));
        vscroll("trust-scroll", window, cx, content).into_any_element()
    }
}
