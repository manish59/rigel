//! "Get new token" for OAuth 2.0, run by the app (not the panel) so it uses
//! exactly what Send uses: the tab's send environment (active environment,
//! globals, collection variables, inherited auth, secret references), the
//! shared HTTP client and the app's token cache, scoped to the collection.
//! The token lands where the next Send looks for it and is refreshed there.

use gpui::{Context, Window};

use super::{AuthPanel, TokenState};
use crate::app::AppView;
use crate::panels::request::PANELS;

impl AppView {
    /// Fetch an OAuth 2.0 token for the active tab's request (browser login
    /// when the grant needs one) and store it in the token cache. Opens the
    /// Authorization tab, which shows the progress and the masked token.
    pub(crate) fn get_oauth_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs.get(ix).is_none() {
            return;
        }
        self.ensure_live(ix, window, cx);
        let Some(auth_ix) = PANELS.iter().position(|d| d.id == "auth") else {
            return;
        };
        self.set_panel(auth_ix, window, cx);
        let Some(live) = self.tabs.get(ix).and_then(|t| t.live.as_ref()) else {
            return;
        };
        let Some(panel) = live.panels[auth_ix]
            .clone()
            .and_then(|v| v.downcast::<AuthPanel>().ok())
        else {
            return;
        };
        if *panel.read(cx).token_state() == TokenState::Fetching {
            return;
        }
        let request = live.draft.read(cx).request.clone();
        // The same environment Send builds; no policy guard: nothing but the
        // token endpoint (and the browser) is contacted, as on Send.
        let env = match self.send_env(ix, true, cx) {
            Ok(e) => e,
            Err(e) => {
                panel.update(cx, |p, cx| p.set_token_state(TokenState::Failed(e), cx));
                return;
            }
        };
        panel.update(cx, |p, cx| p.set_token_state(TokenState::Fetching, cx));
        let job = crate::exec::fetch_oauth_token(env.make, request);
        cx.spawn(async move |this, cx| {
            let res = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                let state = match res {
                    Ok(t) => {
                        this.toast("Token stored: Send uses it for this collection", cx);
                        TokenState::Done(t.into())
                    }
                    Err(e) => TokenState::Failed(e),
                };
                panel.update(cx, |p, cx| p.set_token_state(state, cx));
            })
            .ok();
        })
        .detach();
    }
}
