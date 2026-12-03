//! The Safety window's seam with `AppView`: opening it, the policy guard on
//! sends, and reacting to its events.

use std::sync::Arc;

use gpui::{Context, Window};
use rigel_engine::{SecretResolver, Trust, single::SendGuard};
use rigel_policy::PolicyGuard;

use super::{Ctx, SafetyEvent, Section, blocks, effective, guard};
use crate::app::AppView;
use crate::panels::host::Tool;
use crate::trust::WorkspaceTrust;

/// What a send needs from the Safety side: the guard to pass to the engine
/// (and keep, to read what it refused) and the secret resolver.
pub struct SendSafety {
    /// Enforces the effective policy; `None` when no policy applies.
    pub policy: Option<Arc<PolicyGuard>>,
    /// Resolves secret references (`None` in restricted mode: they are not fetched).
    pub resolver: Option<Arc<dyn SecretResolver>>,
}

impl SendSafety {
    /// The guard as the engine wants it.
    pub fn guard(&self) -> Option<Arc<dyn SendGuard>> {
        self.policy.clone().map(|g| g as Arc<dyn SendGuard>)
    }
}

impl AppView {
    /// What the Safety window should know about the open collection.
    pub fn safety_ctx(&self) -> Ctx {
        let ws = self.ws.as_ref();
        Ctx {
            root: ws.map(|w| w.root.clone()),
            collection: ws.map(|w| w.index.collection_name.clone()),
            trusted: ws.is_some_and(|w| w.trust.level() == Trust::Full),
            env: ws.and_then(|w| {
                w.active_env
                    .and_then(|i| w.envs.get(i))
                    .map(|e| e.name.clone())
            }),
            envs: ws
                .map(|w| w.envs.iter().map(|e| e.name.clone()).collect())
                .unwrap_or_default(),
            tokens: Some(self.tokens.clone()),
        }
    }

    /// Open the Safety window on `section` (switching sections when it is open).
    pub fn open_safety(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        let demo = self.ephemeral && super::demo::wanted();
        if demo && let Some(ws) = self.ws.as_ref() {
            super::demo::seed(&ws.root, &self.tokens);
        }
        let ctx = self.safety_ctx();
        if self.tools.open != Some(Tool::Safety) {
            self.close_tool(cx);
            self.git_panel = None;
        }
        self.tools
            .safety
            .update(cx, |v, cx| v.open(section, ctx, window, cx));
        if demo {
            self.tools
                .safety
                .update(cx, |v, cx| super::demo::drive(v, section, cx));
        }
        self.tools.open = Some(Tool::Safety);
        cx.notify();
    }

    /// The policy guard and secret resolver for a send of the active tab.
    /// `Err` carries a message when the policy cannot be loaded: the send must
    /// not go out unchecked.
    pub fn send_safety(&mut self, cx: &mut Context<Self>) -> Result<SendSafety, String> {
        let Some(ws) = self.ws.as_ref() else {
            return Ok(SendSafety {
                policy: None,
                resolver: None,
            });
        };
        let full = ws.trust.level() == Trust::Full;
        let loaded = effective(&ws.root, full)?;
        let env = ws
            .active_env
            .and_then(|i| ws.envs.get(i))
            .map(|e| e.name.clone());
        let name = ws.index.collection_name.clone();
        let approve = self.tools.safety.update(cx, |v, _| v.take_approval());
        let policy =
            (!loaded.policy.is_empty()).then(|| guard(loaded.policy, env, Some(name), approve));
        let resolver = if full {
            super::secrets::resolver()
                .ok()
                .map(|r| r as Arc<dyn SecretResolver>)
        } else {
            None
        };
        Ok(SendSafety { policy, resolver })
    }

    /// After a send: if the guard refused something, show the enforcement prompt.
    pub fn after_policy_send(&mut self, g: &PolicyGuard, cx: &mut Context<Self>) {
        let rows = blocks(g);
        if rows.is_empty() {
            return;
        }
        let ctx = self.safety_ctx();
        self.tools.safety.update(cx, |v, cx| {
            v.set_ctx(ctx, cx);
            v.show_block(rows, cx);
        });
        self.tools.open = Some(Tool::Safety);
        cx.notify();
    }

    /// Events from the Safety window.
    pub(crate) fn on_safety_event(
        &mut self,
        ev: &SafetyEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SafetyEvent::Close => {
                self.close_tool(cx);
            }
            SafetyEvent::TrustChanged => {
                if !self.ephemeral
                    && let Some(ws) = self.ws.as_mut()
                {
                    ws.trust = WorkspaceTrust::open(&ws.root);
                }
                let ctx = self.safety_ctx();
                self.tools.safety.update(cx, |v, cx| v.set_ctx(ctx, cx));
                cx.notify();
            }
            SafetyEvent::ApproveAndResend => {
                self.close_tool(cx);
                self.send(window, cx);
            }
        }
    }
}
