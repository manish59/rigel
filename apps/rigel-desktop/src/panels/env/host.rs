//! Glue between the app and the environment editor: the one `EnvHost` field
//! on `AppView`, the window color bar, the production send confirmation and
//! the `{{var}}` hover text.

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, Subscription, Window, div};
use gpui_component::layer::deferred;

use super::color::{self, EnvColor};
use super::scope::{self, Layers};
use super::view::{EnvEditor, EnvEvent, EnvSnapshot, Saved};
use crate::app::AppView;
use crate::theme::{font, pal, radius, s};

/// State the environment feature keeps on `AppView`.
#[derive(Default)]
pub struct EnvHost {
    /// The open editor sheet.
    pub editor: Option<Entity<EnvEditor>>,
    /// Chosen environment colors by name (the editor also writes them to the files).
    pub colors: HashMap<String, EnvColor>,
    /// Showing the "send to production?" dialog.
    pub confirm_send: bool,
    /// The next `send` was confirmed; skip the gate once.
    pub bypass: bool,
    /// The missing-values prompt before a send (its sentence).
    pub missing_send: Option<String>,
    /// The next `send` skips the missing-values prompt once ("Send anyway").
    pub bypass_missing: bool,
    /// Where each run value ("From earlier steps") came from, by name. Kept beside
    /// `Workspace::run`; set by [`AppView::apply_var_sets`] and the variable popup.
    pub run_from: HashMap<String, scope::RunFrom>,
    sub: Option<Subscription>,
}

/// Fill blank secret values of every environment from the store. Blocking (keychain): call
/// off the UI thread.
pub fn fill_workspace_secrets(root: &std::path::Path, envs: &mut [rigel_model::Environment]) {
    let (store, scope) = super::secrets::store_for(root);
    for e in envs {
        super::secrets::fill_secrets(&*store, &scope, Some(&e.name), &mut e.variables);
    }
}

/// Make a run's variables complete, as Send does (blocking: the keychain and the personal
/// overlay file). The run's environment gets its `.local/` overlay (ADR 0030) and its blank
/// secret values from the keychain. Returns the secret values (for redacting the run
/// record).
pub fn fill_run_secrets(
    root: &std::path::Path,
    opts: &mut rigel_engine::runner::RunOptions,
) -> Vec<String> {
    let (store, scope) = super::secrets::store_for(root);
    let mut out = Vec::new();
    if let Some(env) = opts.environment.as_mut() {
        if let Ok(with) =
            rigel_model::project::context_for(root).and_then(|ctx| ctx.with_overlay(env))
        {
            *env = with;
        }
        super::secrets::fill_secrets(&*store, &scope, Some(&env.name), &mut env.variables);
        out.extend(
            env.variables
                .iter()
                .filter(|v| v.secret && !v.value.is_empty())
                .map(|v| v.value.clone()),
        );
    }
    out
}

/// The question before a run whose environment leaves values the collection uses empty
/// (ADR 0030): "prod is missing `user`. Fill them or run anyway?". `None` when nothing is
/// missing or the run has no environment. Call after [`fill_run_secrets`].
pub fn run_missing(
    collection: &rigel_model::Collection,
    opts: &rigel_engine::runner::RunOptions,
) -> Option<String> {
    let env = opts.environment.as_ref()?;
    let used = rigel_model::env::used_variables(collection);
    let given = |k: &str| {
        [&opts.environment_overrides, &opts.run_values]
            .iter()
            .any(|m| m.get(k).is_some_and(|v| !v.is_empty()))
    };
    let names = super::grid::empty_values(env, &used, given);
    (!names.is_empty()).then(|| super::grid::missing_message(&env.name, &names, "run"))
}

impl AppView {
    /// The missing-values question before sending the active request: the variables it
    /// uses that the active environment lists but leaves empty, and that nothing else
    /// (run values) fills.
    pub fn send_missing(&self, req: &rigel_model::Request) -> Option<String> {
        let ws = self.ws.as_ref()?;
        let env = ws.active_env.and_then(|i| ws.envs.get(i))?;
        let mut env = env.clone();
        if let Some(over) = ws.overlays.get(&env.name) {
            rigel_model::project::overlay_variables(&mut env.variables, over.clone());
        }
        let mut used = std::collections::BTreeSet::new();
        if let Ok(text) = toml::to_string(req) {
            rigel_model::env::placeholders(&text, &mut used);
        }
        for x in &req.extract {
            used.remove(&x.name);
        }
        let scopes = self.scopes();
        let given = |k: &str| scopes.local.get(k).is_some_and(|v| !v.is_empty());
        let names = super::grid::empty_values(&env, &used, given);
        (!names.is_empty()).then(|| super::grid::missing_message(&env.name, &names, "send"))
    }

    /// Before a send: ask when the active environment leaves a value the request uses
    /// empty. True when the send must wait for an answer (the prompt is showing).
    pub fn env_gate_missing(&mut self, cx: &mut Context<Self>) -> bool {
        if std::mem::take(&mut self.env_panel.bypass_missing) {
            return false;
        }
        let Some(req) = self.active_live().map(|l| l.draft.read(cx).request.clone()) else {
            return false;
        };
        match self.send_missing(&req) {
            Some(m) => {
                self.env_panel.missing_send = Some(m);
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// Name and color of the active environment (a colour chosen this session, else the
    /// one saved in its file, else the name's suggestion).
    pub fn active_env_color(&self) -> Option<(String, Option<EnvColor>)> {
        let ws = self.ws.as_ref()?;
        let env = ws.envs.get(ws.active_env?)?;
        let chosen = self
            .env_panel
            .colors
            .get(&env.name)
            .copied()
            .or_else(|| env.color.as_deref().and_then(EnvColor::parse));
        Some((env.name.clone(), color::effective(&env.name, chosen)))
    }

    /// The variable layers of the open workspace: run values (with where each came from)
    /// over the active environment.
    pub fn var_layers(&self) -> Option<Layers<'_>> {
        let ws = self.ws.as_ref()?;
        let env = ws.active_env.and_then(|i| ws.envs.get(i));
        Some(Layers {
            run: &ws.run,
            run_from: Some(&self.env_panel.run_from),
            environment: env.map(|e| e.variables.as_slice()),
            env_name: env.map(|e| e.name.as_str()),
        })
    }

    /// Hover text for the `{{var}}`s in `text` (value and where it comes from), if any.
    pub fn var_hover(&self, text: &str) -> Option<String> {
        scope::hover_summary(self.var_layers()?, text)
    }

    /// Open the environment editor sheet.
    pub fn open_env_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else {
            self.toast("Open a collection first", cx);
            return;
        };
        if self.env_panel.editor.is_some() {
            return;
        }
        // Every collection of the project uses these environments (bounded search).
        let collections = rigel_model::project::find_collections(&ws.project.project_root);
        let snap = EnvSnapshot {
            root: ws.root.clone(),
            envs: ws.envs.clone(),
            colors: self.env_panel.colors.clone(),
            active: ws.active_env,
            collections,
        };
        let editor = cx.new(|cx| EnvEditor::new(snap, window, cx));
        self.env_panel.sub = Some(cx.subscribe_in(
            &editor,
            window,
            |this: &mut Self, _, ev: &EnvEvent, window, cx| match ev {
                EnvEvent::Saved(s) => this.apply_env_saved(s, cx),
                EnvEvent::Close => {
                    this.close_env_editor(cx);
                }
                EnvEvent::Open(path) => {
                    this.close_env_editor(cx);
                    this.open_request(path, window, cx);
                }
            },
        ));
        self.env_panel.editor = Some(editor);
        cx.notify();
    }

    fn apply_env_saved(&mut self, s: &Saved, cx: &mut Context<Self>) {
        self.env_panel.colors = s.colors.clone();
        let mut select = None;
        if let Some(ws) = &mut self.ws {
            ws.envs = s.envs.clone();
            let active = s.active.filter(|i| *i < ws.envs.len());
            // The project file follows the selection, also after a rename.
            select = Some(active);
            ws.active_env = active;
        }
        // The project file follows the selection (and renames).
        if let Some(ix) = select {
            self.set_env(ix, cx);
        }
        cx.notify();
    }

    /// Close the editor sheet or the send dialog. True if something closed
    /// (Escape handling).
    pub fn close_env_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.env_panel.editor.take().is_some()
            || self.env_panel.confirm_send
            || self.env_panel.missing_send.is_some();
        self.env_panel.confirm_send = false;
        self.env_panel.missing_send = None;
        self.env_panel.bypass_missing = false;
        self.env_panel.sub = None;
        if was {
            cx.notify();
        }
        was
    }

    /// Production guard for `send`: returns true when the request must wait
    /// for the user's confirmation (the dialog is now showing).
    pub fn env_gate_send(&mut self, cx: &mut Context<Self>) -> bool {
        if std::mem::take(&mut self.env_panel.bypass) {
            return false;
        }
        let Some((name, _)) = self.active_env_color() else {
            return false;
        };
        let chosen = self.env_panel.colors.get(&name).copied();
        if !color::needs_confirm(&name, chosen) {
            return false;
        }
        self.env_panel.confirm_send = true;
        cx.notify();
        true
    }

    /// Overlays: the colored bar across the window, the send confirmation and
    /// the editor sheet. Render after the main layout.
    pub fn render_env_overlays(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = pal(cx);
        let mut out = Vec::new();
        if let Some((name, Some(c))) = self.active_env_color() {
            out.push(
                crate::qa::idiv("env-bar")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(s(3.))
                    .bg(c.hsla(p))
                    .tooltip(crate::ui::tip(format!("Environment: {name}")))
                    .into_any_element(),
            );
        }
        if self.env_panel.confirm_send {
            let name = self.active_env_color().map(|(n, _)| n).unwrap_or_default();
            let btn = |id: &'static str, text: &'static str, primary: bool| {
                crate::qa::idiv(id)
                    .flex()
                    .items_center()
                    .h(s(30.))
                    .px(s(14.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .border_1()
                    .border_color(if primary { p.c(p.err) } else { p.c(p.border) })
                    .when(primary, |d| {
                        d.bg(p.c(p.err).opacity(0.16)).text_color(p.c(p.err))
                    })
                    .when(!primary, |d| d.text_color(p.c(p.text)))
                    .focus(move |d| d.border_color(p.c(p.accent)))
                    .tab_index(0)
                    .child(text)
            };
            out.push(
                deferred(
                    div()
                        .absolute()
                        .size_full()
                        .top_0()
                        .left_0()
                        .occlude()
                        .bg(gpui::black().opacity(0.45))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(s(8.))
                                .w(s(400.))
                                .p(s(18.))
                                .rounded(s(radius::L))
                                .bg(p.c(p.panel))
                                .border_1()
                                .border_color(p.c(p.err))
                                .shadow_lg()
                                .child(
                                    div()
                                        .text_size(s(font::L))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(format!("Send to {name}?")),
                                )
                                .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                                    "This environment is marked as production. \
                                             The request will hit live systems.",
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .justify_end()
                                        .gap(s(8.))
                                        .pt(s(6.))
                                        .child(btn("env-send-cancel", "Cancel", false).on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_env_editor(cx);
                                            }),
                                        ))
                                        .child(btn("env-send-ok", "Send", true).on_click(
                                            cx.listener(|this, _, w, cx| {
                                                this.env_panel.confirm_send = false;
                                                this.env_panel.bypass = true;
                                                this.send(w, cx);
                                                this.env_panel.bypass = false;
                                            }),
                                        )),
                                ),
                        ),
                )
                .into_any_element(),
            );
        }
        if let Some(msg) = self.env_panel.missing_send.clone() {
            out.push(self.missing_dialog(msg, cx));
        }
        if let Some(e) = &self.env_panel.editor {
            out.push(deferred(e.clone()).into_any_element());
        }
        out
    }

    /// "staging is missing `user`. Fill them or send anyway?" over the window.
    fn missing_dialog(&mut self, msg: String, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let btn = |id: &'static str, text: &'static str, primary: bool| {
            crate::qa::idiv(id)
                .flex()
                .items_center()
                .h(s(30.))
                .px(s(14.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::M))
                .border_1()
                .border_color(if primary {
                    p.c(p.accent)
                } else {
                    p.c(p.border)
                })
                .when(primary, |d| {
                    d.bg(p.c(p.accent)).text_color(p.c(p.on_accent))
                })
                .when(!primary, |d| d.text_color(p.c(p.text)))
                .focus(move |d| d.border_color(p.c(p.text)))
                .tab_index(0)
                .child(text)
        };
        deferred(
            div()
                .absolute()
                .size_full()
                .top_0()
                .left_0()
                .occlude()
                .bg(gpui::black().opacity(0.45))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    crate::qa::idiv("env-missing")
                        .flex()
                        .flex_col()
                        .gap(s(8.))
                        .w(s(440.))
                        .p(s(18.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.err).opacity(0.7))
                        .shadow_lg()
                        .child(
                            div()
                                .text_size(s(font::L))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Empty values"),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(msg),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(s(8.))
                                .pt(s(6.))
                                .child(btn("env-missing-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.close_env_editor(cx);
                                    }),
                                ))
                                .child(btn("env-missing-anyway", "Send anyway", false).on_click(
                                    cx.listener(|this, _, w, cx| {
                                        this.env_panel.missing_send = None;
                                        this.env_panel.bypass_missing = true;
                                        this.send(w, cx);
                                    }),
                                ))
                                .child(btn("env-missing-fill", "Fill them", true).on_click(
                                    cx.listener(|this, _, w, cx| {
                                        this.env_panel.missing_send = None;
                                        this.open_env_editor(w, cx);
                                    }),
                                )),
                        ),
                ),
        )
        .with_priority(20)
        .into_any_element()
    }
}
