//! Secrets tab: secret references (Vault, AWS, Azure, GCP, keychain, env),
//! test-resolve with a masked result, verify all and provider setup.

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::InputState;

use super::secrets::{self, Resolved, SecretRow, SessionCfg, Source};
use super::{
    Note, SafetyView, caption, field_box, input, needs_collection, note_line, secret_input,
    set_text, small_btn, td, text, th,
};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, badge, empty_state_i, icon, segmented, vscroll};

type RowKey = (Option<String>, String);

/// Outcome of testing one reference.
#[derive(Clone)]
pub(super) enum Status {
    Checking,
    Ok(Resolved),
    Failed(String),
}

/// State of the Secrets tab.
pub(super) struct State {
    pub(super) sub: usize,
    pub(super) rows: Vec<SecretRow>,
    pub(super) status: HashMap<RowKey, Status>,
    /// The row whose resolved value is on screen (explicit reveal).
    pub(super) revealed: Option<RowKey>,
    /// Environment the form saves into (ADR 0030: variables live only in environments);
    /// the active one when the tab opens.
    pub(super) scope: Option<String>,
    /// `false`: save a reference; `true`: keep a typed value in the keychain.
    pub(super) keep_value: bool,
    pub(super) name: Entity<InputState>,
    pub(super) reference: Entity<InputState>,
    pub(super) value: Entity<InputState>,
    pub(super) vault_addr: Entity<InputState>,
    pub(super) vault_token: Entity<InputState>,
    pub(super) vault_ns: Entity<InputState>,
    pub(super) aws_region: Entity<InputState>,
    pub(super) azure_token: Entity<InputState>,
    pub(super) gcp_token: Entity<InputState>,
    pub(super) summary: Note,
    pub(super) note: Note,
    /// "Reset saved secrets" is waiting for its confirmation.
    pub(super) confirm_reset: bool,
    /// Why the saved secrets cannot be read, from the store's typed errors.
    pub(super) vault: Option<VaultProblem>,
}

/// What the person can do about unreadable saved secrets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum VaultProblem {
    /// The key is only unavailable right now (locked keychain): Retry.
    Retry,
    /// The vault cannot be opened for good: Reset. `all` when the key itself is gone, so
    /// every vault (all projects and the GitHub sign-in) is affected.
    Reset { all: bool },
}

/// Classify a store failure by its type (never by its text).
pub(super) fn problem_of(e: &rigel_secrets::SecretError) -> Option<VaultProblem> {
    use rigel_secrets::SecretError as E;
    match e {
        E::KeyUnavailable(_) => Some(VaultProblem::Retry),
        E::Undecryptable => Some(VaultProblem::Reset { all: false }),
        E::KeyMissing(_) => Some(VaultProblem::Reset { all: true }),
        _ => None,
    }
}

impl State {
    /// Retry fits a locked keychain; on Windows a key Windows cannot unlock may also be
    /// transient (domain account offline), so Retry sits beside Reset there.
    fn offers_retry(&self) -> bool {
        match self.vault {
            Some(VaultProblem::Retry) => true,
            Some(VaultProblem::Reset { all: true }) => cfg!(windows),
            _ => false,
        }
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<SafetyView>) -> Self {
        let cfg = secrets::session_cfg();
        Self {
            sub: 0,
            rows: Vec::new(),
            status: HashMap::new(),
            revealed: None,
            scope: None,
            keep_value: false,
            name: input(window, cx, "variable_name", ""),
            reference: input(window, cx, "vault://secret/data/app#password", ""),
            value: secret_input(window, cx, "value (stored securely)"),
            vault_addr: input(
                window,
                cx,
                "https://vault.example.com:8200",
                &cfg.vault_addr,
            ),
            vault_token: secret_input(window, cx, "token"),
            vault_ns: input(window, cx, "namespace (optional)", &cfg.vault_namespace),
            aws_region: input(window, cx, "us-east-1", &cfg.aws_region),
            azure_token: secret_input(window, cx, "access token"),
            gcp_token: secret_input(window, cx, "access token"),
            summary: None,
            note: None,
            confirm_reset: false,
            vault: None,
        }
    }
}

impl State {
    /// The test result of row `ix` as text (masked): `ok **** (N chars)`, `failed: ...`.
    #[cfg(test)]
    pub(super) fn status_text(&self, ix: usize) -> String {
        match self.rows.get(ix).and_then(|r| self.status.get(&key_of(r))) {
            None => String::new(),
            Some(Status::Checking) => "checking".into(),
            Some(Status::Ok(v)) => format!("ok {}", secrets::masked(&v.value)),
            Some(Status::Failed(e)) => format!("failed: {e}"),
        }
    }
}

fn key_of(r: &SecretRow) -> RowKey {
    (r.env.clone(), r.name.clone())
}

impl SafetyView {
    pub(super) fn load_secrets(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let envs = &self.ctx.envs;
        if self
            .secrets
            .scope
            .as_ref()
            .is_none_or(|s| !envs.contains(s))
        {
            self.secrets.scope = self
                .ctx
                .env
                .clone()
                .filter(|e| envs.contains(e))
                .or_else(|| envs.first().cloned());
        }
        self.secrets.status.clear();
        self.secrets.summary = None;
        self.reload_secret_rows(cx);
    }

    /// Forget resolved values (called when the window closes).
    pub fn forget(&mut self) {
        self.secrets.status.clear();
        self.secrets.revealed = None;
    }

    /// Ask the OS for the key again after the user unlocked the keychain.
    fn retry_vault(&mut self, cx: &mut Context<Self>) {
        crate::panels::env::secrets::default_store().retry_key();
        self.secrets.note = None;
        self.secrets.vault = None;
        self.secrets.confirm_reset = false;
        self.reload_secret_rows(cx);
    }

    /// Set this project's unreadable saved secrets aside (the file is kept) so new ones can
    /// be saved.
    fn reset_vault(&mut self, all: bool, cx: &mut Context<Self>) {
        self.secrets.confirm_reset = false;
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        let (store, scope) = crate::panels::env::secrets::store_for(&root);
        let done: Result<Vec<String>, _> = if all {
            store.reset_all(false).map(|r| r.set_aside)
        } else {
            store.reset(&scope, false).map(|n| n.into_iter().collect())
        };
        self.secrets.note = Some(match done {
            Ok(names) if names.is_empty() => (
                "Nothing to reset: the saved secrets open fine.".to_owned(),
                false,
            ),
            Ok(names) => (
                format!(
                    "Saved secrets set aside ({}). Enter them again.",
                    names.join(", ")
                ),
                false,
            ),
            Err(e) => (e.to_string(), true),
        });
        self.secrets.vault = None;
        self.reload_secret_rows(cx);
    }

    fn reload_secret_rows(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        let store = crate::panels::env::secrets::default_store();
        match secrets::list(&root, &*store) {
            Ok(rows) => {
                self.secrets.rows = rows;
                self.secrets.vault = None;
            }
            Err(e) => {
                self.secrets.rows.clear();
                self.secrets.note = Some((e, true));
                // What kind of problem it is comes from the store's typed errors.
                let (store, scope) = crate::panels::env::secrets::store_for(&root);
                self.secrets.vault = store
                    .get(&rigel_secrets::SecretKey::new(scope, None, "__probe__"))
                    .err()
                    .and_then(|e| problem_of(&e));
            }
        }
        cx.notify();
    }

    /// Resolve the reference of row `ix` and show the masked result.
    pub fn test_secret(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.secrets.rows.get(ix).cloned() else {
            return;
        };
        let Source::Reference { raw, .. } = row.source.clone() else {
            return;
        };
        let key = key_of(&row);
        self.secrets.status.insert(key.clone(), Status::Checking);
        self.secrets.revealed = None;
        let resolver = match secrets::resolver() {
            Ok(r) => r,
            Err(e) => {
                self.secrets.status.insert(key, Status::Failed(e));
                cx.notify();
                return;
            }
        };
        self.spawn_async(
            cx,
            async move { secrets::resolve(&resolver, &raw).await },
            move |this, res, cx| {
                this.secrets.status.insert(
                    key,
                    match res {
                        Ok(v) => Status::Ok(v),
                        Err(e) => Status::Failed(e),
                    },
                );
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Resolve every reference and summarise.
    pub fn verify_secrets(&mut self, cx: &mut Context<Self>) {
        let refs: Vec<(RowKey, String)> = self
            .secrets
            .rows
            .iter()
            .filter_map(|r| match &r.source {
                Source::Reference { raw, .. } => Some((key_of(r), raw.clone())),
                _ => None,
            })
            .collect();
        if refs.is_empty() {
            self.secrets.summary = Some(("No references to verify".into(), false));
            cx.notify();
            return;
        }
        let resolver = match secrets::resolver() {
            Ok(r) => r,
            Err(e) => {
                self.secrets.summary = Some((e, true));
                cx.notify();
                return;
            }
        };
        for (k, _) in &refs {
            self.secrets.status.insert(k.clone(), Status::Checking);
        }
        self.secrets.summary = Some(("Verifying...".into(), false));
        self.spawn_async(
            cx,
            async move {
                let mut out = Vec::new();
                for (k, raw) in refs {
                    out.push((k, secrets::resolve(&resolver, &raw).await));
                }
                out
            },
            |this, results, cx| {
                let total = results.len();
                let mut ok = 0;
                for (k, r) in results {
                    this.secrets.status.insert(
                        k,
                        match r {
                            Ok(v) => {
                                ok += 1;
                                Status::Ok(v)
                            }
                            Err(e) => Status::Failed(e),
                        },
                    );
                }
                this.secrets.summary =
                    Some((format!("{ok} of {total} reference(s) resolve"), ok != total));
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Save the form: a reference, or a value kept in the keychain.
    pub fn save_secret(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        let (name, reference, value) = (
            text(&self.secrets.name, cx),
            text(&self.secrets.reference, cx),
            text(&self.secrets.value, cx),
        );
        let scope = self.secrets.scope.clone();
        let res = if self.secrets.keep_value {
            let store = crate::panels::env::secrets::default_store();
            secrets::set_keychain_value(&*store, &root, scope.as_deref(), &name, &value)
        } else {
            secrets::set_reference(&root, scope.as_deref(), &name, &reference)
        };
        self.secrets.note = Some(match res {
            Ok(()) => (format!("Saved {}", name.trim()), false),
            Err(e) => (e, true),
        });
        self.reload_secret_rows(cx);
    }

    /// Remove row `ix` (variable and keychain entry).
    pub fn delete_secret(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (Some(root), Some(row)) = (self.ctx.root.clone(), self.secrets.rows.get(ix).cloned())
        else {
            return;
        };
        let store = crate::panels::env::secrets::default_store();
        self.secrets.note = Some(
            match secrets::remove(&*store, &root, row.env.as_deref(), &row.name) {
                Ok(()) => (format!("Removed {}", row.name), false),
                Err(e) => (e, true),
            },
        );
        self.secrets.status.remove(&key_of(&row));
        self.reload_secret_rows(cx);
    }

    /// Use the typed provider settings for this session.
    pub fn apply_providers(&mut self, cx: &mut Context<Self>) {
        let st = &self.secrets;
        let mut cfg = secrets::session_cfg();
        cfg.vault_addr = text(&st.vault_addr, cx);
        cfg.vault_namespace = text(&st.vault_ns, cx);
        cfg.aws_region = text(&st.aws_region, cx);
        // A blank token field keeps the token already set.
        for (dst, e) in [
            (&mut cfg.vault_token, &st.vault_token),
            (&mut cfg.azure_token, &st.azure_token),
            (&mut cfg.gcp_token, &st.gcp_token),
        ] {
            let v = text(e, cx);
            if !v.trim().is_empty() {
                *dst = v;
            }
        }
        secrets::apply_session(cfg);
        self.secrets.status.clear();
        self.secrets.note = Some((
            "Provider settings applied for this session (kept in memory only)".into(),
            false,
        ));
        cx.notify();
    }

    pub(super) fn render_secrets(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        let sub = segmented(
            "secrets-sub",
            &["References", "Providers"],
            self.secrets.sub,
            p,
            move |i, _, cx| {
                this.update(cx, |v, cx| {
                    v.secrets.sub = i;
                    cx.notify();
                })
            },
        );
        let body = if self.secrets.sub == 0 {
            if self.ctx.root.is_none() {
                needs_collection("manage its secret references", p)
            } else {
                self.render_refs(p, window, cx)
            }
        } else {
            self.render_providers(p, window, cx)
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(s(14.))
            .gap(s(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(8.))
                    .child(sub)
                    .child(div().flex_1())
                    .children(note_line(&self.secrets.summary, p))
                    .when(
                        self.secrets.sub == 0
                            && self.ctx.root.is_some()
                            && self.secrets.offers_retry(),
                        |d| {
                            d.child(
                                small_btn("sec-retry", "Retry", None, BtnKind::Secondary, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.retry_vault(cx))),
                            )
                        },
                    )
                    .when(
                        self.secrets.sub == 0
                            && self.ctx.root.is_some()
                            && matches!(self.secrets.vault, Some(VaultProblem::Reset { .. })),
                        |d| {
                            let all = matches!(
                                self.secrets.vault,
                                Some(VaultProblem::Reset { all: true })
                            );
                            if self.secrets.confirm_reset {
                                d.child(div().text_size(s(12.)).text_color(p.c(p.muted)).child(
                                    if all {
                                        "The key that unlocks your saved secrets is gone, so none \
                                         of them can be read. Rigel will keep the old files \
                                         (renamed) and start fresh. You'll need to enter your \
                                         secrets again, for every project and the GitHub sign-in."
                                    } else {
                                        "This project's saved secrets cannot be read. Rigel will \
                                         keep the old file (renamed) and start fresh. You'll need \
                                         to enter this project's secrets again."
                                    },
                                ))
                                .child(
                                    small_btn(
                                        "sec-reset-yes",
                                        if all {
                                            "Set aside all saved secrets"
                                        } else {
                                            "Set aside and start over"
                                        },
                                        None,
                                        BtnKind::Danger,
                                        p,
                                    )
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.reset_vault(all, cx)
                                        }),
                                    ),
                                )
                                .child(
                                    small_btn(
                                        "sec-reset-no",
                                        "Cancel",
                                        None,
                                        BtnKind::Secondary,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.secrets.confirm_reset = false;
                                            cx.notify();
                                        },
                                    )),
                                )
                            } else {
                                d.child(
                                    small_btn(
                                        "sec-reset",
                                        if all {
                                            "Reset all saved secrets…"
                                        } else {
                                            "Reset this project's saved secrets…"
                                        },
                                        None,
                                        BtnKind::Secondary,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.secrets.confirm_reset = true;
                                            cx.notify();
                                        },
                                    )),
                                )
                            }
                        },
                    )
                    .when(self.secrets.sub == 0 && self.ctx.root.is_some(), |d| {
                        d.child(
                            small_btn(
                                "sec-verify",
                                "Verify all",
                                Some("shield-check"),
                                BtnKind::Primary,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.verify_secrets(cx))),
                        )
                    }),
            )
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_refs(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows = div().flex().flex_col();
        for (i, r) in self.secrets.rows.iter().enumerate() {
            let key = key_of(r);
            let status = self.secrets.status.get(&key).cloned();
            let is_ref = matches!(r.source, Source::Reference { .. });
            let revealed = self.secrets.revealed.as_ref() == Some(&key);
            let source: AnyElement = match &r.source {
                Source::Reference { raw, provider } => div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .min_w_0()
                    .child(badge(*provider, p.c(p.accent)))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(raw.clone())),
                    )
                    .into_any_element(),
                Source::Keychain { present } => div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(badge("OS keychain", p.c(p.muted)))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(if *present { p.ok } else { p.warn }))
                            .child(if *present {
                                "value stored"
                            } else {
                                "no value stored"
                            }),
                    )
                    .into_any_element(),
            };
            let status_el: AnyElement = match &status {
                None => div().into_any_element(),
                Some(Status::Checking) => div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Resolving...")
                    .into_any_element(),
                Some(Status::Ok(v)) => div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(icon("circle-check", 14.0, p.c(p.ok)))
                    .child(div().font_family(font::MONO).text_size(s(font::S)).child(
                        SharedString::from(if revealed {
                            v.value.clone()
                        } else {
                            secrets::masked(&v.value)
                        }),
                    ))
                    .into_any_element(),
                Some(Status::Failed(e)) => div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .min_w_0()
                    .child(icon("circle-x", 14.0, p.c(p.err)))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .child(SharedString::from(e.clone())),
                    )
                    .into_any_element(),
            };
            let k2 = key.clone();
            let can_reveal = matches!(status, Some(Status::Ok(_)));
            rows = rows.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .min_h(s(38.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(td(Some(96.)).child(SharedString::from(r.scope_label().to_owned())))
                    .child(td(Some(150.)).child(SharedString::from(r.name.clone())))
                    .child(td(None).child(source))
                    .child(td(Some(230.)).child(status_el))
                    .child(
                        td(Some(250.))
                            .when(is_ref, |d| {
                                d.child(
                                    small_btn(
                                        SharedString::from(format!("sec-test-{i}")),
                                        "Test",
                                        Some("play"),
                                        BtnKind::Secondary,
                                        p,
                                    )
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.test_secret(i, cx)),
                                    ),
                                )
                            })
                            .when(can_reveal, |d| {
                                d.child(
                                    small_btn(
                                        SharedString::from(format!("sec-reveal-{i}")),
                                        if revealed { "Hide" } else { "Reveal" },
                                        Some(if revealed { "eye-off" } else { "eye" }),
                                        BtnKind::Ghost,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.secrets.revealed =
                                                if this.secrets.revealed.as_ref() == Some(&k2) {
                                                    None
                                                } else {
                                                    Some(k2.clone())
                                                };
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .child(
                                small_btn(
                                    SharedString::from(format!("sec-del-{i}")),
                                    "",
                                    Some("trash-2"),
                                    BtnKind::Ghost,
                                    p,
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.delete_secret(i, cx)),
                                ),
                            ),
                    ),
            );
        }
        let list: AnyElement = if self.secrets.rows.is_empty() {
            empty_state_i(
                "key",
                "No secret variables",
                "Add a reference to a secret in Vault, AWS, Azure, GCP, the OS keychain or an environment variable, or keep a value stored securely on this computer. Nothing secret is written to the project.",
                None,
                p,
            )
            .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(s(4.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(s(10.))
                        .child(th("Scope", Some(96.), p))
                        .child(th("Variable", Some(150.), p))
                        .child(th("Source", None, p))
                        .child(th("Resolves to", Some(230.), p))
                        .child(th("", Some(250.), p)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(vscroll("sec-scroll", window, cx, rows)),
                )
                .into_any_element()
        };
        let form = self.secret_form(p, cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap(s(10.))
            .child(div().flex().flex_col().flex_1().min_h_0().child(list))
            .child(form)
            .into_any_element()
    }

    fn secret_form(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let chip = |id: String, label: String, on: bool| {
            crate::qa::idiv(SharedString::from(id))
                .flex()
                .items_center()
                .flex_none()
                .h(s(24.))
                .px(s(10.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .text_color(p.c(if on { p.text } else { p.muted }))
                .bg(p.c(if on { p.raised } else { p.panel }))
                .child(label)
        };
        let mut scopes = vec![];
        for e in self.ctx.envs.clone() {
            let on = self.secrets.scope.as_deref() == Some(e.as_str());
            let name = e.clone();
            scopes.push(
                chip(format!("sf-{e}"), e, on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.secrets.scope = Some(name.clone());
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let templates = secrets::TEMPLATES.iter().map(|(label, tpl)| {
            chip(format!("tpl-{label}"), (*label).to_owned(), false)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.secrets.keep_value = false;
                    set_text(&this.secrets.reference, tpl, w, cx);
                    cx.notify();
                }))
                .into_any_element()
        });
        let this = cx.entity();
        let mode = segmented(
            "sf-mode",
            &["Reference", "Stored value"],
            usize::from(self.secrets.keep_value),
            p,
            move |i, _, cx| {
                this.update(cx, |v, cx| {
                    v.secrets.keep_value = i == 1;
                    cx.notify();
                })
            },
        );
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
                    .flex_wrap()
                    .items_center()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .mr(s(6.))
                            .child("Set a secret"),
                    )
                    .children(scopes)
                    .child(div().w(s(12.)))
                    .child(mode),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field_box(p, &self.secrets.name, Some(200.)))
                    .child(if self.secrets.keep_value {
                        field_box(p, &self.secrets.value, None)
                    } else {
                        field_box(p, &self.secrets.reference, None)
                    })
                    .child(
                        small_btn("sec-save", "Save", Some("save"), BtnKind::Primary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.save_secret(cx))),
                    ),
            )
            .when(!self.secrets.keep_value, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(s(6.))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.faint))
                                .child("Start from"),
                        )
                        .children(templates),
                )
            })
            .children(note_line(&self.secrets.note, p))
            .into_any_element()
    }

    fn render_providers(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cfg: SessionCfg = secrets::session_cfg();
        let status = secrets::provider_status(&cfg.config());
        let mut list = div().flex().flex_col().gap(s(2.));
        for (name, ok, note) in status {
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .min_h(s(36.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(icon(
                        if ok { "circle-check" } else { "circle-alert" },
                        15.0,
                        p.c(if ok { p.ok } else { p.warn }),
                    ))
                    .child(
                        div()
                            .w(s(170.))
                            .flex_none()
                            .text_size(s(font::M))
                            .child(name),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(note)),
                    ),
            );
        }
        let row = |label: &str, e: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    div()
                        .w(s(110.))
                        .flex_none()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(label.to_owned()),
                )
                .child(field_box(p, e, Some(300.)))
        };
        let st = &self.secrets;
        let content = div()
            .flex()
            .flex_col()
            .gap(s(12.))
            .child(caption("Providers", p))
            .child(list)
            .child(caption("Session settings", p))
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Layered over the standard environment variables (VAULT_ADDR, VAULT_TOKEN, AWS_*, AZURE_*, GOOGLE_APPLICATION_CREDENTIALS). Kept in memory for this session only: never written to disk, never shown again."),
            )
            .child(row("Vault address", &st.vault_addr))
            .child(row("Vault token", &st.vault_token))
            .child(row("Vault namespace", &st.vault_ns))
            .child(row("AWS region", &st.aws_region))
            .child(row("Azure token", &st.azure_token))
            .child(row("GCP token", &st.gcp_token))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        small_btn("prov-apply", "Apply for this session", Some("check"), BtnKind::Primary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.apply_providers(cx))),
                    )
                    .children(note_line(&self.secrets.note, p)),
            );
        vscroll("prov-scroll", window, cx, content).into_any_element()
    }
}
