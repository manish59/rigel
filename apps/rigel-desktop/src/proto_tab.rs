//! Protocol items (WebSocket, SSE, gRPC, Kafka, Redis and the other message
//! sources, database queries) as normal editor tabs: the same tab strip, request
//! bar, sub-tab strip, splitter and response pane as an HTTP request. The
//! hosted view and its connections belong to the tab and close with it.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, FontWeight, HighlightStyle, SharedString, StyledText,
    Subscription, UnderlineStyle, Window, div, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::layer::deferred;
use rigel_model::{Request, RequestKind};

use crate::app::AppView;
use crate::panels::protocols::tab::{AppCtx, Bar, COMMON, ProtoView, Status, SubTab, Tone};
use crate::panels::request::{PANELS, PanelCtx};
use crate::panels::response::tests::TestsView;
use crate::theme::{font, pal, radius, s};
use crate::ui::{kbd, pill};

/// Which dropdown of the request bar is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProtoMenu {
    /// The kind badge (WebSocket, Socket.IO, ... or the message source).
    Kind,
    /// The target selector (database connection).
    Choice,
}

/// The hosted protocol state of a tab.
pub struct ProtoLive {
    /// The hosted view.
    pub view: ProtoView,
    /// The item as last saved (normalized through the view).
    pub saved: Request,
    /// Edits that are not visible as a difference to `saved` (a scratch tab,
    /// a restored unsaved draft).
    pub force_dirty: bool,
    /// The request as of the last refresh (starts as the loaded one): autosave starts
    /// only when this changes, not on every redraw.
    pub last_now: Option<Request>,
    /// Active sub-tab.
    pub sub: usize,
    /// Active response view (`resp_tabs().len()` is Tests).
    pub resp_ix: usize,
    /// Script test results of this tab.
    pub tests: Entity<TestsView>,
    /// Open dropdown of the request bar.
    pub menu: Option<ProtoMenu>,
    /// Key of the last result the post-response scripts ran for.
    pub script_key: Option<u64>,
    /// A script run is in flight (newer results wait for it).
    pub script_busy: bool,
    /// Tests the pre-request scripts reported for the current run.
    pub pre_tests: Vec<rigel_script::TestResult>,
    _subs: Vec<Subscription>,
}

/// A method or kind badge as shown: HTTP methods upper-case, `gRPC` as written.
pub fn badge_case(m: &str) -> String {
    if m == "gRPC" {
        m.to_owned()
    } else {
        m.to_uppercase()
    }
}

/// The badge of a messaging source scheme (`servicebus` is `SBUS`, none is `MSG`).
pub fn scheme_badge(scheme: &str) -> String {
    match scheme {
        "servicebus" => "SBUS".into(),
        "" => "MSG".into(),
        s => s.to_uppercase(),
    }
}

/// The badge a tab and its request bar show for `req`.
pub fn tab_badge(req: &Request) -> String {
    match req.kind {
        RequestKind::Http | RequestKind::Graphql => req.method.to_uppercase(),
        RequestKind::Message => {
            let scheme = req
                .message
                .as_ref()
                .and_then(|m| m.source.split_once(':').map(|(s, _)| s.to_owned()))
                .unwrap_or_default();
            scheme_badge(&scheme)
        }
        k => k.badge().unwrap_or("REQ").to_owned(),
    }
}

impl AppView {
    /// What hosted views read from the app.
    pub(crate) fn proto_ctx(&self, cx: &mut Context<Self>) -> AppCtx {
        // "Copy from another collection…" lists the recent collections.
        crate::panels::database::set_recent_collections(cx, &self.settings.recent);
        let root = self.ws.as_ref().map(|w| w.root.clone());
        let trusted = self
            .ws
            .as_ref()
            .is_none_or(|w| w.trust.level() == rigel_engine::Trust::Full);
        let db = root.clone().map(|root| {
            let env = self.active_env_color();
            let production = env.as_ref().is_some_and(|(name, c)| {
                rigel_model::env::is_production(
                    name,
                    *c == Some(crate::panels::env::color::EnvColor::Red),
                )
            });
            crate::panels::database::conn::DbContext {
                root,
                scopes: self.scopes(),
                env_name: env.map(|(n, _)| n),
                production,
                trusted,
            }
        });
        AppCtx {
            scopes: self.scopes(),
            root,
            trusted,
            db,
        }
    }

    /// The title-bar environment changed: every open item tab and the Database window
    /// re-resolve their connections by name for it (ADR 0027).
    pub(crate) fn follow_env(&mut self, cx: &mut Context<Self>) {
        let ctx = self.proto_ctx(cx);
        let views: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|t| t.live.as_ref()?.proto.as_ref().map(|p| p.view.clone()))
            .collect();
        for v in views {
            v.set_context(&ctx, cx);
        }
        if let Some(db) = ctx.db {
            self.tools.database.update(cx, |v, cx| v.follow_env(db, cx));
        }
    }

    /// Build the hosted state of tab `id` from `req`.
    pub(crate) fn make_proto(
        &mut self,
        id: u64,
        req: &Request,
        dirty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ProtoLive {
        let view = ProtoView::create(req.kind, window, cx);
        view.set_context(&self.proto_ctx(cx), cx);
        view.load_request(req, window, cx);
        let saved = view.to_request(req, cx);
        let mut subs = view.observe_all(window, cx, move |this: &mut Self, _, cx| {
            this.proto_refresh(id, cx)
        });
        if let ProtoView::Db(v) = &view {
            subs.push(cx.subscribe(
                v,
                move |this: &mut Self, v, ev: &crate::panels::database::DbEvent, cx| match ev {
                    crate::panels::database::DbEvent::TrustRequested => this.trust_from_db(v, cx),
                    crate::panels::database::DbEvent::Renamed { old, new } => {
                        this.proto_db_renamed(id, old, new, cx)
                    }
                    // A query item runs like any item: pre-request scripts first, then the
                    // view binds its params from the variables they leave.
                    crate::panels::database::DbEvent::RunItem => this.proto_db_pre(id, cx),
                    crate::panels::database::DbEvent::Reveal(p) => {
                        this.reveal_in_file_manager(p.clone(), cx)
                    }
                },
            ));
            v.update(cx, |v, _| v.host_scripts = true);
        }
        // `{{` autocomplete in targets, message fields and payload editors
        // (database tabs keep their own SQL completion).
        if !matches!(view, ProtoView::Db(_)) {
            let w = view.watch(cx);
            for i in &w.inputs {
                crate::widgets::var_complete::attach_input(i, window, cx);
            }
            for e in &w.editors {
                crate::widgets::var_complete::attach_editor(e, window, cx);
            }
        }
        ProtoLive {
            view,
            last_now: Some(saved.clone()),
            saved,
            force_dirty: dirty,
            sub: 0,
            resp_ix: 0,
            tests: crate::panels::response::tests::build_entity(cx),
            menu: None,
            script_key: None,
            script_busy: false,
            pre_tests: Vec::new(),
            _subs: subs,
        }
    }

    /// The connection of database tab `id` was renamed and its item file rewritten: the
    /// saved copy follows, so the tab does not turn dirty.
    fn proto_db_renamed(&mut self, id: u64, old: &str, new: &str, cx: &mut Context<Self>) {
        let pr = self
            .tabs
            .iter_mut()
            .find(|t| t.id == id)
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.proto.as_mut());
        if let Some(d) = pr
            .and_then(|pr| pr.saved.db.as_mut())
            .filter(|d| d.connection == old)
        {
            d.connection = new.to_owned();
        }
        // The rename rewrote this item's file itself: that is its new baseline.
        if let Some(src) = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.src.clone())
        {
            self.note_disk_open_tabs(&[src]);
        }
        self.proto_refresh(id, cx);
    }

    /// A query item's Run: clear its tests and run its pre-request scripts; their result
    /// goes back to the view (see `proto_run_scripts`).
    fn proto_db_pre(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(pr) = self
            .tabs
            .iter_mut()
            .find(|t| t.id == id)
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.proto.as_mut())
        {
            pr.pre_tests.clear();
            pr.tests.update(cx, |t, cx| t.set_results(&[], cx));
        }
        self.proto_run_scripts(id, rigel_engine::ItemStage::Pre, cx);
    }

    /// The hosted state of the active tab.
    pub fn active_proto(&self) -> Option<&ProtoLive> {
        self.active_live().and_then(|l| l.proto.as_ref())
    }

    /// The request tab `ix` describes right now (hosted edits included).
    pub(crate) fn proto_request(&self, ix: usize, cx: &gpui::App) -> Option<Request> {
        let l = self.tabs.get(ix)?.live.as_ref()?;
        let pr = l.proto.as_ref()?;
        Some(pr.view.to_request(&l.draft.read(cx).request, cx))
    }

    /// Recompute the dirty dot and the badge of tab `id` after an edit.
    pub(crate) fn proto_refresh(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let Some(now) = self.proto_request(pos, cx) else {
            return;
        };
        let t = &mut self.tabs[pos];
        let Some(pr) = t.live.as_mut().and_then(|l| l.proto.as_mut()) else {
            return;
        };
        if let Some(g) = pr.view.take_goto(cx)
            && let Some(ix) = pr.view.subtabs(cx).iter().position(|s| s.id == g)
        {
            pr.sub = ix;
        }
        if pr.view.take_open_choices(cx) {
            pr.menu = Some(ProtoMenu::Choice);
        }
        if let Some(name) = pr.view.take_resp_goto(cx)
            && let Some(ix) = pr.view.resp_tabs(cx).iter().position(|n| *n == name)
        {
            pr.resp_ix = ix;
        }
        let dirty = pr.force_dirty || now != pr.saved;
        let badge = tab_badge(&now);
        // Content edited since the last refresh.
        let edited = pr.last_now.as_ref().is_some_and(|l| *l != now);
        if pr.last_now.as_ref() != Some(&now) {
            pr.last_now = Some(now.clone());
        }
        let changed = t.dirty != dirty || t.method != badge;
        t.dirty = dirty;
        t.method = badge;
        if changed {
            self.schedule_session_save(cx);
        }
        if dirty && edited {
            self.autosave_after_edit(id, cx);
        }
        self.proto_poll_scripts(id, cx);
        cx.notify();
    }

    /// Start the post-response scripts when the hosted view holds a result
    /// they have not seen (a new message, a finished query).
    fn proto_poll_scripts(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let Some(pr) = self.tabs[pos].live.as_ref().and_then(|l| l.proto.as_ref()) else {
            return;
        };
        if pr.script_busy {
            return;
        }
        let Some((key, body, summary)) = pr.view.script_snapshot(cx) else {
            return;
        };
        if pr.script_key == Some(key) {
            return;
        }
        if let Some(pr) = self.tabs[pos].live.as_mut().and_then(|l| l.proto.as_mut()) {
            pr.script_key = Some(key);
        }
        self.proto_run_scripts(id, rigel_engine::ItemStage::Post { body, summary }, cx);
    }

    /// Run one stage of the item's scripts and show the tests in the Tests tab.
    pub(crate) fn proto_run_scripts(
        &mut self,
        id: u64,
        stage: rigel_engine::ItemStage,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let Some(request) = self.proto_request(pos, cx) else {
            return;
        };
        let safety = match self.send_safety(cx) {
            Ok(s) => s,
            Err(e) => {
                self.toast(format!("Policy error, scripts not run: {e}"), cx);
                return;
            }
        };
        let (guard, secret_resolver) = (safety.guard(), safety.resolver.clone());
        let capture = self.tools.inbox.read(cx).service();
        let scopes = self.scopes();
        let root = crate::model::base_dir_for(self.root(), &self.cache_dir);
        let client = self.client.clone();
        let tokens = self.tokens.clone();
        let trust = self
            .ws
            .as_ref()
            .map_or(rigel_engine::Trust::Full, |w| w.trust.level());
        let environment = self
            .ws
            .as_ref()
            .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)).cloned());
        let src = self.tabs[pos].src.clone();
        let is_post = matches!(stage, rigel_engine::ItemStage::Post { .. });
        let Some(pr) = self.tabs[pos].live.as_mut().and_then(|l| l.proto.as_mut()) else {
            return;
        };
        pr.script_busy = true;
        let task = crate::exec::runtime().spawn_blocking(move || {
            if !root.exists() {
                let _ = std::fs::create_dir_all(&root);
            }
            let ctxinfo = crate::exec::read_context(&root, src.as_deref());
            let vars = scopes;
            let allowed_outside_files = crate::outside_files::allowed(&root);
            let env = crate::exec::Env {
                client,
                tokens,
                vars,
                base_dir: root,
                inherited_auth: ctxinfo.auth,
                allowed_outside_files,
                collection: Some(ctxinfo.collection),
                path: src.unwrap_or_default(),
                run_scripts: true,
                trust,
                environment,
                guard,
                secret_resolver,
                capture,
                seed: None,
                netlog_key: None,
            };
            tokio::runtime::Handle::current()
                .block_on(crate::exec::run_item_stage(env, request, stage))
        });
        cx.spawn(async move |this, cx| {
            let run = match task.await {
                Ok(r) => r,
                Err(e) => crate::exec::ItemRun {
                    tests: Vec::new(),
                    error: Some(e.to_string()),
                    variables: None,
                },
            };
            this.update(cx, |this, cx| {
                let Some(pr) = this
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == id)
                    .and_then(|t| t.live.as_mut())
                    .and_then(|l| l.proto.as_mut())
                else {
                    return;
                };
                pr.script_busy = false;
                // A query item waits for its pre-request scripts before it runs.
                if !is_post && let ProtoView::Db(v) = &pr.view {
                    let (vars, err) = (run.variables.clone(), run.error.clone());
                    v.clone().update(cx, |v, cx| v.item_pre_done(vars, err, cx));
                }
                let mut shown = if is_post {
                    pr.pre_tests.clone()
                } else {
                    Vec::new()
                };
                if !is_post {
                    pr.pre_tests = run.tests.clone();
                }
                shown.extend(run.tests);
                if let Some(e) = &run.error {
                    shown.push(rigel_script::TestResult {
                        name: "script error".into(),
                        status: rigel_script::TestStatus::Failed,
                        error: Some(e.clone()),
                    });
                }
                let tests = pr.tests.clone();
                tests.update(cx, |t, cx| t.set_results(&shown, cx));
                // A result that arrived while the scripts ran gets its own run.
                this.proto_poll_scripts(id, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// After a successful save: the saved baseline becomes what was written.
    pub(crate) fn proto_saved(&mut self, ix: usize, req: &Request, cx: &mut Context<Self>) {
        let Some(live) = self.tabs.get_mut(ix).and_then(|t| t.live.as_mut()) else {
            return;
        };
        let Some(pr) = live.proto.as_mut() else {
            return;
        };
        pr.saved = req.clone();
        pr.force_dirty = false;
        let r = req.clone();
        live.draft.update(cx, |d, _| {
            d.request = r;
            d.dirty = false;
        });
        cx.notify();
    }

    /// The tab's primary action (Send position): Connect, Disconnect, Publish,
    /// Invoke, Run. `true` when the active tab is a hosted protocol tab.
    pub(crate) fn proto_primary(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.active_proto().map(|p| p.view.clone()) else {
            return false;
        };
        if self.env_gate_send(cx) {
            return true;
        }
        self.sync_proto_sub(&view, cx);
        view.set_context(&self.proto_ctx(cx), cx);
        if let Some(a) = self
            .active_live()
            .map(|l| l.draft.read(cx).request.auth.clone())
        {
            view.set_auth(&a, cx);
        }
        let starting = !view.bar(cx).busy;
        let id = self.tabs.get(self.active).map(|t| t.id);
        // Query items start their pre-request scripts themselves (`DbEvent::RunItem`).
        let db = matches!(view, ProtoView::Db(_));
        if starting
            && !db
            && let Some(id) = id
        {
            if let Some(pr) = self
                .tabs
                .get_mut(self.active)
                .and_then(|t| t.live.as_mut())
                .and_then(|l| l.proto.as_mut())
            {
                pr.pre_tests.clear();
                pr.tests.update(cx, |t, cx| t.set_results(&[], cx));
            }
            self.proto_run_scripts(id, rigel_engine::ItemStage::Pre, cx);
        }
        view.primary(cx);
        cx.notify();
        true
    }

    /// Stop what the active hosted tab runs. `true` for a hosted tab.
    pub(crate) fn proto_stop(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.active_proto().map(|p| p.view.clone()) else {
            return false;
        };
        view.stop(cx);
        cx.notify();
        true
    }

    /// End the session of tab `ix` (the tab closes).
    pub(crate) fn close_proto(&mut self, ix: usize, cx: &mut Context<Self>) {
        let view = self
            .tabs
            .get(ix)
            .and_then(|t| t.live.as_ref())
            .and_then(|l| l.proto.as_ref())
            .map(|p| p.view.clone());
        if let Some(v) = view {
            v.close(cx);
        }
    }

    /// End every hosted session (leaving the collection).
    pub(crate) fn close_all_protos(&mut self, cx: &mut Context<Self>) {
        for ix in 0..self.tabs.len() {
            self.close_proto(ix, cx);
        }
    }

    /// Open a new scratch tab of `kind` (palette commands, the picker without a collection).
    pub fn new_scratch_kind(
        &mut self,
        kind: RequestKind,
        source: Option<crate::panels::protocols::messaging::model::Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tool(cx);
        let req = crate::panels::protocols::bind::starter("Untitled", kind, source);
        let ix = self.push_tab_pub(None, req, true);
        self.activate(ix, window, cx);
    }

    /// Switch the sub-tab of the active hosted tab.
    pub fn set_proto_sub(&mut self, ix: usize, cx: &mut Context<Self>) {
        let mut view = None;
        if let Some(pr) = self
            .tabs
            .get_mut(self.active)
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.proto.as_mut())
        {
            pr.sub = ix;
            pr.menu = None;
            view = Some(pr.view.clone());
        }
        if let Some(v) = view {
            self.sync_proto_sub(&v, cx);
            v.refresh_lists(cx);
        }
        cx.notify();
    }

    /// Tell the hosted view of the active tab which sub-tab is shown (its
    /// primary action follows it).
    fn sync_proto_sub(&self, view: &ProtoView, cx: &mut Context<Self>) {
        let Some(sub) = self.active_proto().map(|p| p.sub) else {
            return;
        };
        let subs = self.proto_subtab_list(view, cx);
        if let Some(t) = subs.get(sub.min(subs.len().saturating_sub(1))) {
            view.set_sub(t.id, cx);
        }
    }

    fn proto_menu_toggle(&mut self, m: ProtoMenu, cx: &mut Context<Self>) {
        if let Some(pr) = self
            .tabs
            .get_mut(self.active)
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.proto.as_mut())
        {
            pr.menu = if pr.menu == Some(m) { None } else { Some(m) };
            if pr.menu == Some(ProtoMenu::Choice) {
                // Connections saved since the tab opened show up while the menu is open.
                let view = pr.view.clone();
                view.refresh_lists(cx);
            }
        }
        cx.notify();
    }

    /// Close an open dropdown. `true` when one was open.
    pub(crate) fn close_proto_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pr) = self
            .tabs
            .get_mut(self.active)
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.proto.as_mut())
        else {
            return false;
        };
        let was = pr.menu.take().is_some();
        if was {
            cx.notify();
        }
        was
    }

    /// Focus the target field of the active hosted tab (the URL shortcut).
    pub(crate) fn focus_proto_target(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.active_proto().map(|p| p.view.clone()) else {
            return false;
        };
        if let Some(t) = view.bar(cx).target {
            t.update(cx, |s, cx| s.focus(window, cx));
        }
        true
    }

    /// A common sub-tab (scripts, settings, docs, validation): the same panel as HTTP.
    fn common_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(ix) = PANELS.iter().position(|d| d.id == id) else {
            return div().into_any_element();
        };
        let root = self.ws.as_ref().map(|w| w.root.clone());
        let project = self.ws.as_ref().map(|w| w.project.project_root.clone());
        let src = self.tabs.get(self.active).and_then(|t| t.src.clone());
        let Some(live) = self.tabs.get_mut(self.active).and_then(|t| t.live.as_mut()) else {
            return div().into_any_element();
        };
        if live.panels[ix].is_none() {
            let ctx = PanelCtx {
                draft: live.draft.clone(),
                root,
                project,
                src,
            };
            live.panels[ix] = Some((PANELS[ix].build)(&ctx, window, cx));
        }
        live.panels[ix]
            .clone()
            .map(IntoElement::into_any_element)
            .unwrap_or_else(|| div().into_any_element())
    }

    /// Titles of the sub-tabs of the active hosted tab (tests and the demo).
    #[cfg(test)]
    pub fn active_subtab_titles(&self, cx: &gpui::App) -> Vec<&'static str> {
        self.active_proto()
            .map(|p| {
                self.proto_subtab_list(&p.view, cx)
                    .into_iter()
                    .map(|t| t.title)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Switch the active hosted tab to the sub-tab titled `title`.
    pub fn open_proto_sub(&mut self, title: &str, cx: &mut Context<Self>) {
        let ix = self.active_proto().and_then(|p| {
            self.proto_subtab_list(&p.view, cx)
                .iter()
                .position(|t| t.title == title)
        });
        if let Some(ix) = ix {
            self.set_proto_sub(ix, cx);
        }
    }

    /// The sub-tabs of the active hosted tab: the kind's own, then the common ones.
    fn proto_subtab_list(&self, view: &ProtoView, cx: &gpui::App) -> Vec<SubTab> {
        let mut subs = view.subtabs(cx);
        let draft = self.active_live().map(|l| l.draft.clone());
        for (id, title) in COMMON {
            let mut t = SubTab::new(id, title);
            if let (Some(d), Some(def)) = (&draft, PANELS.iter().find(|d| d.id == id)) {
                t.badge = (def.badge)(&d.read(cx).request);
            }
            subs.push(t);
        }
        subs
    }
}

impl AppView {
    /// The request section of a hosted tab: kind badge, target, primary
    /// action, sub-tabs and the active panel.
    pub(crate) fn render_proto_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let Some((view, sub, menu)) = self
            .active_proto()
            .map(|pr| (pr.view.clone(), pr.sub, pr.menu))
        else {
            return div().into_any_element();
        };
        self.sync_proto_sub(&view, cx);
        let bar: Bar = view.bar(cx);
        let notice = view.notice(cx);
        let subs = self.proto_subtab_list(&view, cx);
        let sub = sub.min(subs.len().saturating_sub(1));
        let panel = match subs.get(sub) {
            Some(t) => match view.panel(t.id, window, cx) {
                Some(el) => el,
                None => self.common_panel(t.id, window, cx),
            },
            None => div().into_any_element(),
        };

        let ctx = rigel_app_core::state::variables::VarContext::new(self.scopes());
        let target_text = bar.target_text.clone();
        let issues = crate::request_bar::span_issues(&ctx, &target_text);
        let (target_el, focused) = match &bar.target {
            Some(input) => {
                self.target_field(input, &target_text, bar.placeholder, &ctx, window, cx)
            }
            None => {
                let shown = if target_text.is_empty() {
                    bar.placeholder.to_owned()
                } else {
                    target_text.clone()
                };
                let empty = target_text.is_empty();
                (
                    div()
                        .id("proto-choice")
                        .flex()
                        .items_center()
                        .gap(s(7.))
                        .h_full()
                        .cursor_pointer()
                        .tab_index(0)
                        .text_color(if empty { p.c(p.faint) } else { p.c(p.text) })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.proto_menu_toggle(ProtoMenu::Choice, cx)
                        }))
                        .child(div().truncate().child(shown))
                        .child(crate::ui::icon("chevron-down", 13.0, p.c(p.faint)))
                        .into_any_element(),
                    false,
                )
            }
        };

        // ---- dropdown behind the badge or the selector
        let entries: Option<(Vec<String>, usize, bool)> = match menu {
            Some(ProtoMenu::Kind) if !bar.kinds.is_empty() => {
                Some((bar.kinds.clone(), bar.kind_ix, false))
            }
            Some(ProtoMenu::Choice) if !bar.choices.is_empty() => {
                let cur = bar
                    .choices
                    .iter()
                    .position(|c| *c == bar.target_text)
                    .unwrap_or(usize::MAX);
                Some((bar.choices.clone(), cur, true))
            }
            _ => None,
        };
        let menu_el = entries.map(|(items, cur, wide)| {
            let rows = items.into_iter().enumerate().map(|(i, name)| {
                let view = view.clone();
                div()
                    .id(("proto-menu", i))
                    .flex()
                    .items_center()
                    .h(s(30.))
                    .px(s(12.))
                    .rounded(s(6.))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .font_weight(if i == cur {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if i == cur { p.c(p.accent) } else { p.c(p.text) })
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        view.choose(i, window, cx);
                        this.close_proto_menu(cx);
                        if let Some(id) = this.tabs.get(this.active).map(|t| t.id) {
                            this.proto_refresh(id, cx);
                        }
                    }))
                    .child(name)
            });
            // Database tabs: "N more connections in other environments" (not choosable).
            let hidden = match (&view, wide) {
                (ProtoView::Db(v), true) => v.read(cx).tab_hidden_hint(),
                _ => None,
            };
            let hint = hidden.map(|h| {
                div()
                    .id("proto-menu-hidden")
                    .mt(s(2.))
                    .px(s(12.))
                    .py(s(6.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(h)
            });
            deferred(
                div()
                    .absolute()
                    .top(s(40.))
                    .left(if wide { s(120.) } else { px(0.) })
                    .w(s(if wide { 260. } else { 190. }))
                    .p(s(4.))
                    .rounded(s(radius::L))
                    .bg(p.c(p.raised))
                    .border_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.close_proto_menu(cx);
                    }))
                    .children(rows)
                    .children(hint),
            )
            .with_priority(10)
        });

        let has_kinds = !bar.kinds.is_empty();
        let badge_text = bar.badge.clone();
        let busy = bar.busy;
        let action = bar.action.clone();
        let icon = bar.icon;
        let bar_el = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(10.))
            .px(s(16.))
            .pt(s(12.))
            .pb(s(8.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .h(s(38.))
                    .rounded(s(radius::L))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(if focused {
                        p.c(p.accent)
                    } else {
                        p.c(p.border)
                    })
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                div()
                                    .id("proto-kind")
                                    .flex()
                                    .items_center()
                                    .gap(s(7.))
                                    .h(s(36.))
                                    .min_w(s(104.))
                                    .px(s(14.))
                                    .rounded_l(s(radius::L))
                                    .when(has_kinds, |d| {
                                        d.cursor_pointer()
                                            .hover(move |h| h.bg(p.c(p.raised)))
                                            .focus(move |h| h.bg(p.c(p.raised)))
                                            .tab_index(0)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.proto_menu_toggle(ProtoMenu::Kind, cx)
                                            }))
                                    })
                                    .tooltip(crate::ui::tip(if has_kinds {
                                        "Request type"
                                    } else {
                                        "Request type (fixed for this item)"
                                    }))
                                    .child(
                                        div()
                                            .font_family(font::MONO)
                                            .text_size(s(font::S + 0.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.c(p.accent))
                                            .child(badge_text),
                                    )
                                    .when(has_kinds, |d| {
                                        d.child(crate::ui::icon("chevron-down", 13.0, p.c(p.faint)))
                                    }),
                            )
                            .children(menu_el),
                    )
                    .child(div().w(px(1.)).h(s(20.)).bg(p.c(p.border)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .px(s(10.))
                            .font_family(font::MONO)
                            .text_size(s(font::M))
                            .child(target_el),
                    ),
            )
            .child(crate::panels::preview::preview_button(cx))
            .child(
                crate::qa::idiv("send")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(8.))
                    .h(s(38.))
                    .min_w(s(112.))
                    .px(s(14.))
                    .rounded(s(radius::L))
                    .cursor_pointer()
                    .bg(if busy {
                        p.c(p.err).opacity(0.18)
                    } else {
                        p.c(p.accent)
                    })
                    .text_color(if busy { p.c(p.err) } else { p.c(p.on_accent) })
                    .border_1()
                    .border_color(if busy { p.c(p.err) } else { p.c(p.accent) })
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!busy, |d| d.hover(move |h| h.bg(p.c(p.accent_hi))))
                    .focus(move |h| h.border_color(p.c(p.text)))
                    .tab_index(0)
                    .tooltip(crate::ui::tip(format!(
                        "{action} ({}↵)",
                        crate::ui::mod_key()
                    )))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.proto_primary(cx);
                    }))
                    .child(crate::ui::icon(
                        icon,
                        15.0,
                        if busy { p.c(p.err) } else { p.c(p.on_accent) },
                    ))
                    .child(action.clone())
                    .when(!busy, |d| {
                        d.child(
                            kbd(&format!("{}↵", crate::ui::mod_key()), p)
                                .bg(p.c(p.on_accent).opacity(0.14))
                                .text_color(p.c(p.on_accent)),
                        )
                    }),
            );

        let notice_el = notice.map(|n| {
            div()
                .flex()
                .items_center()
                .gap(s(6.))
                .px(s(16.))
                .pb(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(p.err))
                .child(crate::ui::icon("circle-alert", 13.0, p.c(p.err)))
                .child(div().min_w_0().truncate().child(n))
        });
        let warn = issues.message().map(|msg| {
            div()
                .px(s(16.))
                .pb(s(4.))
                .text_size(s(font::S))
                .text_color(p.c(p.err))
                .child(msg)
        });
        let var_names = self
            .active_live()
            .map(|l| crate::varpop::request_var_names(&l.draft.read(cx).request, &target_text))
            .unwrap_or_default();
        let var_bar = self.render_var_bar(&var_names, cx);

        let tabs = subs.iter().enumerate().map(|(i, t)| {
            let on = i == sub;
            let badge = t.badge.clone();
            div()
                .id(("proto-sub", i))
                .flex()
                .items_center()
                .gap(s(6.))
                .h(s(30.))
                .px(s(10.))
                .cursor_pointer()
                .text_size(s(font::M))
                .border_b_2()
                .border_color(if on {
                    p.c(p.accent)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                .font_weight(FontWeight::MEDIUM)
                .when(!on, |d| d.hover(move |h| h.text_color(p.c(p.text))))
                .focus(move |h| h.bg(p.c(p.raised)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| this.set_proto_sub(i, cx)))
                .child(t.title)
                .children(badge.map(|b| {
                    div()
                        .px(s(5.))
                        .rounded(s(8.))
                        .bg(p.c(p.raised))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .child(b)
                }))
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(bar_el)
            .children(warn)
            .children(notice_el)
            .children(var_bar)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .px(s(10.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .children(tabs),
            )
            // The panel scrolls when it is taller than the space above the splitter (long
            // connection forms); panels that fill and scroll on their own keep doing so.
            .child(
                div()
                    .id("proto-panel")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(panel),
            )
            .into_any_element()
    }

    /// The target field: `{{var}}` highlighted when not focused (as the URL bar).
    fn target_field(
        &mut self,
        input: &Entity<InputState>,
        text: &str,
        placeholder: &'static str,
        ctx: &rigel_app_core::state::variables::VarContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        use gpui::Focusable as _;
        let p = pal(cx);
        let focus = input.read(cx).focus_handle(cx);
        let focused = focus.is_focused(window);
        let _ = placeholder;
        if focused || text.is_empty() {
            return (
                Input::new(input)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .into_any_element(),
                focused,
            );
        }
        let mut hl = Vec::new();
        for (r, ok) in crate::request_bar::span_highlights(ctx, text) {
            hl.push((
                r,
                HighlightStyle {
                    color: Some(p.c(if ok { p.accent } else { p.err })),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    underline: (!ok).then(|| UnderlineStyle {
                        thickness: px(1.),
                        color: Some(p.c(p.err)),
                        wavy: true,
                    }),
                    ..Default::default()
                },
            ));
        }
        let styled = StyledText::new(SharedString::from(text.to_owned())).with_highlights(hl);
        let handle = focus.clone();
        (
            div()
                .id("url-preview")
                .h_full()
                .flex()
                .items_center()
                .cursor_text()
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.focus(&handle);
                    cx.notify();
                }))
                .when_some(self.var_hover(text), |d, tip| {
                    d.tooltip(crate::ui::tip(tip))
                })
                .child(div().truncate().text_color(p.c(p.text)).child(styled))
                .into_any_element(),
            false,
        )
    }

    /// The response pane of a hosted tab: the HTTP response chrome (status
    /// strip, view switcher, body) around the kind's messages, stream or rows.
    pub(crate) fn render_proto_response(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some((view, resp_ix, tests)) = self
            .active_proto()
            .map(|pr| (pr.view.clone(), pr.resp_ix, pr.tests.clone()))
        else {
            return div().into_any_element();
        };
        let names = view.resp_tabs(cx);
        let on_tests = resp_ix >= names.len();
        let status: Status = view.status(cx);
        let col = match status.tone {
            Tone::Ok => p.c(p.ok),
            Tone::Warn => p.c(p.warn),
            Tone::Err => p.c(p.err),
            Tone::Faint => p.c(p.faint),
        };
        let stat = |label: &str, v: String| {
            div()
                .flex()
                .gap(s(5.))
                .text_size(s(font::S))
                .child(div().text_color(p.c(p.faint)).child(label.to_owned()))
                .child(div().text_color(p.c(p.text)).child(v))
        };
        let dot = || div().text_color(p.c(p.faint)).child("·");
        let mut stats = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .child(pill(status.text.clone(), col));
        for (label, v) in status.stats {
            stats = stats.child(dot()).child(stat(label, v));
        }
        let all: Vec<&'static str> = names.iter().copied().chain(["Tests"]).collect();
        let switcher = all.iter().enumerate().map(|(i, name)| {
            let on = i == resp_ix.min(all.len() - 1);
            div()
                .id(("proto-resp", i))
                .h(s(26.))
                .px(s(10.))
                .flex()
                .items_center()
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(gpui::Hsla::transparent_black())
                .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)))
                })
                .focus(move |st| st.border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(pr) = this
                        .tabs
                        .get_mut(this.active)
                        .and_then(|t| t.live.as_mut())
                        .and_then(|l| l.proto.as_mut())
                    {
                        pr.resp_ix = i;
                    }
                    cx.notify();
                }))
                .child(*name)
        });
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .flex_none()
            .gap_x(s(12.))
            .gap_y(s(4.))
            .min_h(s(42.))
            .py(s(5.))
            .px(s(12.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(stats)
            .child(div().flex_1().min_w_0())
            .child(div().flex().items_center().gap(s(2.)).children(switcher));
        let body = if on_tests {
            tests.into_any_element()
        } else {
            view.response(resp_ix, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .size_full()
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .overflow_hidden()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

impl AppView {
    /// Demo/screenshot runs only: `RIGEL_DEMO_OPEN=<sidebar item name>` opens that
    /// item as a tab; `RIGEL_DEMO_SUB=<sub-tab title>` picks its sub-tab;
    /// `RIGEL_DEMO_RUN=1` runs it (sample data for the views that need a server).
    pub(crate) fn demo_open_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicU8, Ordering};
        static STEP: AtomicU8 = AtomicU8::new(0);
        let Ok(name) = std::env::var("RIGEL_DEMO_OPEN") else {
            return;
        };
        if !self.ephemeral || self.ws.is_none() || STEP.load(Ordering::Relaxed) >= 2 {
            return;
        }
        if STEP.load(Ordering::Relaxed) == 0 {
            let Some(path) = self
                .rows
                .iter()
                .find(|r| r.label == name && matches!(r.kind, crate::app::RowKind::Req { .. }))
                .map(|r| r.path.clone())
            else {
                return;
            };
            STEP.store(1, Ordering::Relaxed);
            self.open_request(&path, window, cx);
            // The window may be idle: poke it until the item has loaded.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(900))
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
            return;
        }
        if self.active_proto().is_none() {
            return;
        }
        STEP.store(2, Ordering::Relaxed);
        if let Ok(sub) = std::env::var("RIGEL_DEMO_SUB") {
            self.open_proto_sub(&sub, cx);
        }
        if std::env::var("RIGEL_DEMO_RUN").is_ok() {
            let Some(view) = self.active_proto().map(|p| p.view.clone()) else {
                return;
            };
            match &view {
                ProtoView::Realtime(v) => v.update(cx, |v, cx| v.demo(window, cx)),
                ProtoView::Grpc(v) => v.update(cx, |v, cx| v.demo(window, cx)),
                ProtoView::Kafka(v) => v.update(cx, |v, cx| v.demo(window, cx)),
                ProtoView::Messaging(v) => v.update(cx, |v, cx| v.demo(window, cx)),
                ProtoView::Db(_) | ProtoView::Mail(_) => {
                    self.proto_primary(cx);
                }
            }
        }
        cx.notify();
    }
}
