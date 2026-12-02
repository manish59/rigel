//! Glue between the app and the environment editor: the one `EnvHost` field
//! on `AppView`, the window color bar, the production send confirmation and
//! the `{{var}}` hover text.

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, Subscription, Window, deferred, div};
use rigel_model::Variable;
use rigel_script::VariableScopes;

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
    /// Global variables (session only until the model grows a place for them).
    pub globals: Vec<Variable>,
    /// Chosen environment colors by name (until the model stores them).
    pub colors: HashMap<String, EnvColor>,
    /// Showing the "send to production?" dialog.
    pub confirm_send: bool,
    /// The next `send` was confirmed; skip the gate once.
    pub bypass: bool,
    sub: Option<Subscription>,
}

impl EnvHost {
    /// Put globals into the engine scopes (lowest precedence; never overrides).
    pub fn apply_globals(&self, v: &mut VariableScopes) {
        for g in self.globals.iter().filter(|g| g.enabled) {
            v.globals.insert(g.key.clone(), g.value.clone());
        }
    }
}

/// Fill blank secret values of the collection and every environment from the
/// store. Blocking (keychain): call off the UI thread.
pub fn fill_workspace_secrets(
    root: &std::path::Path,
    envs: &mut [rigel_model::Environment],
    vars: &mut [Variable],
) {
    let store = super::secrets::default_store();
    let scope = super::secrets::scope_id(root);
    super::secrets::fill_secrets(&*store, &scope, None, vars);
    for e in envs {
        super::secrets::fill_secrets(&*store, &scope, Some(&e.name), &mut e.variables);
    }
}

impl AppView {
    /// Name and color of the active environment.
    pub fn active_env_color(&self) -> Option<(String, Option<EnvColor>)> {
        let ws = self.ws.as_ref()?;
        let env = ws.envs.get(ws.active_env?)?;
        Some((
            env.name.clone(),
            color::effective(&env.name, self.env_panel.colors.get(&env.name).copied()),
        ))
    }

    /// Hover text for the `{{var}}`s in `text` (value and scope), if any.
    pub fn var_hover(&self, text: &str) -> Option<String> {
        let ws = self.ws.as_ref()?;
        let env = ws
            .active_env
            .and_then(|i| ws.envs.get(i))
            .map(|e| e.variables.as_slice());
        scope::hover_summary(
            Layers {
                globals: &self.env_panel.globals,
                collection: &ws.vars,
                environment: env,
            },
            text,
        )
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
        let snap = EnvSnapshot {
            root: ws.root.clone(),
            globals: self.env_panel.globals.clone(),
            collection: ws.vars.clone(),
            envs: ws.envs.clone(),
            colors: self.env_panel.colors.clone(),
            active: ws.active_env,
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
        self.env_panel.globals = s.globals.clone();
        self.env_panel.colors = s.colors.clone();
        if let Some(ws) = &mut self.ws {
            ws.vars = s.collection.clone();
            ws.envs = s.envs.clone();
            ws.active_env = s.active.filter(|i| *i < ws.envs.len());
        }
        cx.notify();
    }

    /// Close the editor sheet or the send dialog. True if something closed
    /// (Escape handling).
    pub fn close_env_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.env_panel.editor.take().is_some() || self.env_panel.confirm_send;
        self.env_panel.confirm_send = false;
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
                div()
                    .id("env-bar")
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
                div()
                    .id(id)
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
        if let Some(e) = &self.env_panel.editor {
            out.push(deferred(e.clone()).into_any_element());
        }
        out
    }
}
