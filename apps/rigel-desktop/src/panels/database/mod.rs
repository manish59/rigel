//! Database window: test databases from the app.
//!
//! A connection tree (from the collection's `databases/*.toml`) with a lazy
//! schema browser, a SQL editor with completion from the loaded schema, a
//! virtualized results grid, and the same safety rules as the CLI and
//! `pm.db`: read-only by default, a per-session "Allow writes" switch, a typed
//! confirmation for production writes. All I/O runs on the shared tokio
//! runtime; this file only draws and applies messages.

pub mod carry;
pub mod conn;
mod copy;
mod edit;
pub mod model;
pub mod ops;
mod tab;

pub use self::copy::collection_name;
pub use self::copy::set_recent as set_recent_collections;
pub use self::edit::ConnEdited;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_component::input::{Input, InputState};
use rigel_app_core::editor::Language;
use rigel_db::{ConnectionConfig, Database, DbValue};
use tokio::task::JoinHandle;

use self::conn::{DbContext, Msg};
use self::model::{
    CompKind, Completion, Field, Form, FormError, Grid, Guard, HistoryEntry, RowKind, SchemaState,
    TreeRow,
};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label, pill};
use crate::widgets::editor::{CodeEditor, Edited};

const ROW_H: f32 = 24.0;
const TREE_H: f32 = 24.0;
/// Rows added by "Load more".
const PAGE: usize = 10_000;

/// Per-connection session state.
struct Session {
    db: Option<Arc<Database>>,
    connecting: bool,
    allow_writes: bool,
    mark_prod: bool,
    confirmed: Arc<AtomicBool>,
    history: Vec<HistoryEntry>,
    draft: String,
    /// A run requested while the connection was still opening.
    pending: Option<Vec<String>>,
}

impl Session {
    fn new(allow_writes: bool) -> Self {
        Self {
            db: None,
            connecting: false,
            allow_writes,
            mark_prod: false,
            confirmed: Arc::new(AtomicBool::new(false)),
            history: Vec::new(),
            draft: String::new(),
            pending: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Info,
    Ok,
    Error,
}

enum Mode {
    Main,
    NewConn,
    History,
    /// A production write waits for the typed phrase.
    Confirm {
        stmts: Vec<String>,
        reason: String,
    },
}

/// The "New connection" form: one input per [`Field`]; the kind decides which are shown.
struct FormInputs {
    kind: String,
    inputs: HashMap<Field, Entity<InputState>>,
    /// MongoDB / Redis: connect with a URL instead of host and port.
    use_url: bool,
    /// Advanced: password / URL fields take the name of an existing secret variable.
    existing_secret: bool,
    /// SQLite: create the file on Save when it does not exist.
    create_file: bool,
    /// The last validation problem, shown under its field.
    error: Option<FormError>,
    /// A file picked in the dialog, applied on the next frame.
    pending_file: Option<String>,
    /// The collection's environments (loaded in the background when the form opens).
    envs: Vec<model::EnvInfo>,
    /// "Different per environment": the table below replaces the shared fields.
    per_env: bool,
    /// Environments the connection exists in (empty: all).
    environments: Vec<String>,
    /// One row per environment while `per_env` is on.
    env_rows: Vec<EnvRow>,
    /// "Edit connection…": the saved connection this form changes (`None`: a new one).
    edit: Option<edit::EditOf>,
    /// Copied from another collection: settings the form does not show (no credentials).
    base: Option<ConnectionConfig>,
    /// Copied from another collection: its name (shown in the form).
    copied_from: Option<String>,
    _subs: Vec<gpui::Subscription>,
}

/// "Sign in": credentials this person has not stored yet for a connection in the active
/// environment (a teammate pulled the collection; files never hold user names or passwords).
struct SignIn {
    conn: String,
    env: Option<String>,
    /// `(secret variable, label, input)`.
    fields: Vec<(String, &'static str, Entity<InputState>)>,
    /// Statements to run once connected.
    then: Option<Vec<String>>,
}

/// Events the hosts act on.
pub enum DbEvent {
    /// "Trust this collection" was clicked: run the app's trust flow.
    TrustRequested,
    /// The connection this tab uses was renamed (its item file already follows).
    Renamed {
        /// Name before.
        old: String,
        /// Name after.
        new: String,
    },
}

impl gpui::EventEmitter<DbEvent> for DatabaseView {}

/// Why connecting stopped before the driver was reached.
enum OpenErr {
    Db(rigel_db::DbError),
    /// These secret variables have no value for the active environment.
    SignIn(Vec<String>),
}

/// One environment's row of the per-environment table.
struct EnvRow {
    env: String,
    production: bool,
    inputs: HashMap<Field, Entity<InputState>>,
    /// Result of "Test in every environment": `Ok(message)` or `Err(reason)`.
    test: Option<Result<String, String>>,
    testing: bool,
}

/// Everything Save writes, from either form mode.
struct SavePlan {
    name: String,
    config: ConnectionConfig,
    /// Keychain entries: `(environment or None, variable, value)`.
    secrets: Vec<(Option<String>, String, String)>,
    /// Non-secret values per environment file.
    env_vars: Vec<(String, Vec<(String, String)>)>,
    /// SQLite files the connection points at (created on Save when asked).
    sqlite_files: Vec<(Option<String>, String)>,
}

impl FormInputs {
    fn input(&self, f: Field) -> Option<&Entity<InputState>> {
        self.inputs.get(&f)
    }
}

/// Status when the window has no collection to read `databases/` from.
const NO_COLLECTION: &str =
    "Open a collection first: connections are saved in its databases/ folder";

/// Write a connection (blocking): SQLite files first (created when asked), then secrets to
/// the keychain, then environment values, then `databases/<name>.toml`. The collection
/// files only ever hold variable and secret names.
fn save_plan(root: &std::path::Path, plan: SavePlan, create: bool) -> Result<(), FormError> {
    for (env, path) in plan
        .sqlite_files
        .iter()
        .filter(|(_, p)| sqlite_file_path(p))
    {
        if std::path::Path::new(path).exists() {
            continue;
        }
        let at = env.as_deref().map_or(String::new(), |e| format!("{e}: "));
        if !create {
            return Err(FormError {
                field: Some(Field::File),
                msg: format!(
                    "{at}No file at {path}. Choose an existing file, or turn on \
                     \"Create the file\""
                ),
            });
        }
        std::fs::File::create_new(path).map_err(|e| FormError {
            field: Some(Field::File),
            msg: format!("{at}Cannot create {path}: {e}"),
        })?;
    }
    let fail = |msg: String| FormError { field: None, msg };
    conn::store_secrets(root, &plan.secrets).map_err(fail)?;
    let undo = |msg: String| {
        conn::forget_secrets(root, &plan.secrets);
        fail(msg)
    };
    if !plan.env_vars.is_empty() {
        conn::write_env_values(root, &plan.env_vars).map_err(undo)?;
    }
    rigel_db::save_connection(root, &plan.name, &plan.config)
        .map_err(|e| undo(format!("Cannot save databases/{}.toml: {e}", plan.name)))?;
    Ok(())
}

/// A SQLite `database` value that names a real file (not `:memory:` or a `{{var}}`).
fn sqlite_file_path(p: &str) -> bool {
    !p.is_empty() && p != ":memory:" && !p.contains("{{")
}

/// Bumped every time a connection is saved (any tab or window): every Database view
/// observes it and re-reads `databases/`, so lists never go stale.
#[derive(Default)]
pub struct ConnectionsChanged(pub u64);

impl gpui::Global for ConnectionsChanged {}

/// Tell every Database view and tab that `databases/` changed.
pub fn connections_changed(cx: &mut gpui::App) {
    let n = cx.try_global::<ConnectionsChanged>().map_or(0, |g| g.0);
    cx.set_global(ConnectionsChanged(n + 1));
}

/// The Database window.
pub struct DatabaseView {
    ctx: Option<DbContext>,
    conns: Vec<(String, ConnectionConfig)>,
    /// `conns` was read from `databases/` at least once for the current collection.
    loaded: bool,
    sessions: HashMap<String, Session>,
    states: HashMap<String, SchemaState>,
    expanded: HashSet<String>,
    tree: Vec<TreeRow>,
    tree_scroll: UniformListScrollHandle,
    active: Option<String>,
    editor: Entity<CodeEditor>,
    comps: Vec<Completion>,
    comp_range: Range<usize>,
    grid: Grid,
    grid_scroll: UniformListScrollHandle,
    last_run: Vec<String>,
    running: Option<JoinHandle<()>>,
    run_gen: u64,
    /// Counts finished runs without an error (post-response scripts key on it).
    result_rev: u64,
    /// Sub-tab a hosted view asks its tab to show (picking a history entry).
    pub(crate) goto: Option<&'static str>,
    status: Option<(String, Level)>,
    resizing: Option<(usize, f32, f32)>,
    mode: Mode,
    form: Option<FormInputs>,
    /// A "Test connection" is in flight (spinner on the button).
    testing: bool,
    /// Select, connect and focus this connection once `databases/` is re-read (after Save).
    select_after_reload: Option<String>,
    /// Focus the SQL editor on the next frame (needs a window).
    focus_editor: bool,
    confirm: Entity<InputState>,
    typed: String,
    demo: Option<(String, u8)>,
    /// Shown in an editor tab (the SQL belongs to the item, not the connection).
    hosted: bool,
    /// "Pick another": the tab opens its connection dropdown (taken once).
    pub(crate) open_choices: bool,
    /// The sign-in prompt for missing credentials.
    sign_in: Option<SignIn>,
    /// Sign-in requested by a connect that has no window yet: `(conn, variables, then)`.
    pending_sign_in: Option<(String, Vec<String>, Option<Vec<String>>)>,
    /// Right-click menu on a connection: `(position, connection)`.
    conn_menu: Option<(gpui::Point<gpui::Pixels>, String)>,
    /// An in-app confirmation (delete, rename).
    dialog: Option<edit::Dialog>,
    /// An edit that renames, waiting for its confirmation.
    pending_save: Option<(DbContext, SavePlan)>,
    /// Connect this connection once `databases/` is re-read (an edited, open session).
    reconnect_after_reload: Option<String>,
    /// "Copy from another collection…" picker.
    copy: Option<copy::Picker>,
    _subs: Vec<gpui::Subscription>,
}

impl DatabaseView {
    /// Create the (empty) window state. Call [`DatabaseView::set_context`] when it opens.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| CodeEditor::new("", Language::Text, cx));
        let sub = cx.subscribe(&editor, |this: &mut Self, _, _: &Edited, cx| {
            this.refresh_completions(cx);
        });
        let confirm =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type the connection name"));
        let sub2 = cx.subscribe(
            &confirm,
            |this: &mut Self, input, ev: &gpui_component::input::InputEvent, cx| {
                if matches!(ev, gpui_component::input::InputEvent::Change) {
                    this.typed = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        );
        // A connection saved anywhere (another tab, the Database window) shows up here too.
        let sub3 = cx.observe_global::<ConnectionsChanged>(|this: &mut Self, cx| this.reload(cx));
        // A connection edited, renamed or deleted anywhere: sessions on it close.
        let sub4 = cx.observe_global::<ConnEdited>(|this: &mut Self, cx| this.on_conn_edited(cx));
        Self {
            ctx: None,
            conns: Vec::new(),
            loaded: false,
            sessions: HashMap::new(),
            states: HashMap::new(),
            expanded: HashSet::new(),
            tree: Vec::new(),
            tree_scroll: UniformListScrollHandle::new(),
            active: None,
            editor,
            comps: Vec::new(),
            comp_range: 0..0,
            grid: Grid::default(),
            grid_scroll: UniformListScrollHandle::new(),
            last_run: Vec::new(),
            running: None,
            run_gen: 0,
            result_rev: 0,
            goto: None,
            status: None,
            resizing: None,
            mode: Mode::Main,
            form: None,
            testing: false,
            select_after_reload: None,
            focus_editor: false,
            confirm,
            typed: String::new(),
            demo: std::env::var("RIGEL_DB_DEMO").ok().map(|s| (s, 0)),
            hosted: false,
            open_choices: false,
            sign_in: None,
            pending_sign_in: None,
            conn_menu: None,
            dialog: None,
            pending_save: None,
            reconnect_after_reload: None,
            copy: None,
            _subs: vec![sub, sub2, sub3, sub4],
        }
    }

    // ---- context & loading ------------------------------------------------------

    /// Point the window at a collection and environment (called each time it opens).
    pub fn set_context(&mut self, ctx: DbContext, cx: &mut Context<Self>) {
        let changed =
            self.ctx.as_ref().map(|c| (&c.root, &c.env_name)) != Some((&ctx.root, &ctx.env_name));
        if changed {
            // Other collection or environment: drop sessions (their secrets may differ).
            self.close_sessions();
            self.sessions.clear();
            self.states.clear();
            self.active = None;
            self.grid = Grid::default();
            self.loaded = false;
            self.sign_in = None;
            self.pending_sign_in = None;
        }
        self.ctx = Some(ctx);
        self.reload(cx);
    }

    fn close_sessions(&mut self) {
        for sess in self.sessions.values_mut() {
            if let Some(db) = sess.db.take() {
                runtime().spawn(async move {
                    let _ = db.close().await;
                });
            }
        }
    }

    /// Re-read `databases/` in the background.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let job = runtime().spawn_blocking(move || {
            let list = rigel_db::list_connections(&root);
            (root, list)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                // A reload for a collection the view no longer shows is dropped.
                let res = match res {
                    Ok((root, list)) if this.ctx.as_ref().is_some_and(|c| c.root == root) => {
                        Ok(list)
                    }
                    Ok(_) => return,
                    Err(e) => Err(e),
                };
                match res {
                    Ok(Ok(list)) => {
                        this.conns = list;
                        this.loaded = true;
                    }
                    Ok(Err(e)) => {
                        this.conns.clear();
                        this.set_status(e.to_string(), Level::Error);
                    }
                    Err(_) => {}
                }
                for (name, cfg) in &this.conns {
                    this.sessions
                        .entry(name.clone())
                        .or_insert_with(|| Session::new(cfg.allow_writes));
                }
                this.rebuild_tree();
                if let Some(name) = this.select_after_reload.take()
                    && this.conns.iter().any(|(n, _)| *n == name)
                {
                    this.open_saved(&name, cx);
                }
                if let Some(name) = this.reconnect_after_reload.take()
                    && this.conns.iter().any(|(n, _)| *n == name)
                    && this.trusted()
                {
                    this.connect(&name, None, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_status(&mut self, text: impl Into<String>, level: Level) {
        self.status = Some((text.into(), level));
    }

    /// The active environment, if any.
    fn env_name(&self) -> Option<&str> {
        self.ctx.as_ref().and_then(|c| c.env_name.as_deref())
    }

    /// Connections offered in the active environment (database kinds only), sorted by name.
    pub(crate) fn visible(&self) -> impl Iterator<Item = &(String, ConnectionConfig)> {
        let env = self.env_name();
        self.conns
            .iter()
            .filter(move |(_, c)| c.available_in(env) && model::is_db_kind(&c.kind))
    }

    /// Connections that exist only in other environments.
    pub(crate) fn hidden_count(&self) -> usize {
        self.conns.len() - self.visible().count()
    }

    /// The workspace may connect (fully trusted, or no workspace).
    pub(crate) fn trusted(&self) -> bool {
        self.ctx.as_ref().is_none_or(|c| c.trusted)
    }

    /// Refuse a connection attempt in an untrusted collection. `true` when refused.
    fn refuse_untrusted(&mut self, cx: &mut Context<Self>) -> bool {
        if self.trusted() {
            return false;
        }
        self.set_status(conn::UNTRUSTED, Level::Error);
        if self.hosted {
            self.goto = Some("connection");
        }
        cx.notify();
        true
    }

    /// The app trusted the collection: connecting works from now on.
    pub(crate) fn set_trusted(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &mut self.ctx {
            c.trusted = true;
        }
        if self
            .status
            .as_ref()
            .is_some_and(|(m, _)| m == conn::UNTRUSTED)
        {
            self.status = None;
        }
        cx.notify();
    }

    /// "Trust this collection" clicked.
    fn request_trust(&mut self, cx: &mut Context<Self>) {
        cx.emit(DbEvent::TrustRequested);
    }

    /// Why the active connection cannot be used: not in the collection, or not in the
    /// active environment.
    pub(crate) fn conn_problem(&self) -> Option<String> {
        if let Some(name) = self.missing_connection() {
            return Some(model::missing_conn_message(name));
        }
        let name = self.active.as_deref()?;
        let (_, c) = self.conns.iter().find(|(n, _)| n == name)?;
        let env = self.env_name()?;
        (!c.available_in(Some(env))).then(|| model::other_env_message(name, env, &c.environments))
    }

    fn rebuild_tree(&mut self) {
        let conns: Vec<(String, String)> = self
            .visible()
            .map(|(n, c)| (n.clone(), c.kind.clone()))
            .collect();
        self.tree = model::flatten(&conns, &self.expanded, &self.states);
    }

    fn kind_of(&self, name: &str) -> String {
        self.conns
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c.kind.clone())
            .unwrap_or_default()
    }

    fn production(&self) -> bool {
        let env = self.ctx.as_ref().is_some_and(|c| c.production);
        env || self
            .active
            .as_ref()
            .and_then(|n| self.sessions.get(n))
            .is_some_and(|s| s.mark_prod)
    }

    fn allow_writes(&self) -> bool {
        self.active
            .as_ref()
            .and_then(|n| self.sessions.get(n))
            .is_some_and(|s| s.allow_writes)
    }

    // ---- selection & connecting -------------------------------------------------------

    fn select(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.active.as_deref() == Some(name) {
            return;
        }
        if let Some(old) = self.active.clone() {
            let text = self.editor.read(cx).text();
            if let Some(s) = self.sessions.get_mut(&old) {
                s.draft = text;
            }
        }
        self.active = Some(name.to_owned());
        let draft = self
            .sessions
            .get(name)
            .map(|s| s.draft.clone())
            .unwrap_or_default();
        self.editor.update(cx, |e, cx| e.set_text(&draft, cx));
        self.comps.clear();
        self.grid = Grid::default();
        self.status = None;
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_owned());
        }
        self.rebuild_tree();
        cx.notify();
    }

    /// Click on a connection row: select it, expand, connect on first use.
    fn click_connection(&mut self, name: &str, cx: &mut Context<Self>) {
        self.select(name, cx);
        let key = model::conn_key(name);
        self.toggle(&key, cx);
        let connected = self.sessions.get(name).is_some_and(|s| s.db.is_some());
        if self.expanded.contains(&key) && !connected {
            self.connect(name, None, cx);
        }
    }

    /// Open the connection in the background, load its schema, then run `then`.
    fn connect(&mut self, name: &str, then: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else {
            self.set_status(NO_COLLECTION, Level::Error);
            cx.notify();
            return;
        };
        if self.refuse_untrusted(cx) {
            return;
        }
        let Some(config) = self
            .conns
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c.clone())
        else {
            self.set_status(model::missing_conn_message(name), Level::Error);
            cx.notify();
            return;
        };
        let prod = ctx.production || self.sessions.get(name).is_some_and(|s| s.mark_prod);
        let Some(sess) = self.sessions.get_mut(name) else {
            return;
        };
        if sess.connecting {
            if then.is_some() {
                sess.pending = then;
            }
            return;
        }
        sess.connecting = true;
        let (aw, confirmed) = (sess.allow_writes, sess.confirmed.clone());
        self.states.insert(name.to_owned(), SchemaState::Loading);
        self.set_status(format!("Connecting to {name}…"), Level::Info);
        self.rebuild_tree();
        let job = runtime().spawn(async move {
            // Credentials this person has not stored for the environment: ask, do not fail.
            let (c2, cfg2) = (ctx.clone(), config.clone());
            let missing =
                tokio::task::spawn_blocking(move || conn::missing_credentials(&c2, &cfg2))
                    .await
                    .unwrap_or_default();
            if !missing.is_empty() {
                return Err(OpenErr::SignIn(missing));
            }
            let db = conn::open(&ctx, &config, aw, prod, confirmed)
                .await
                .map_err(OpenErr::Db)?;
            let schema = db.schema().await;
            Ok::<_, OpenErr>((Arc::new(db), schema))
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                let mut then = then;
                if let Some(s) = this.sessions.get_mut(&name) {
                    s.connecting = false;
                    then = then.or_else(|| s.pending.take());
                    s.pending = None;
                }
                // Prod or writes toggled while this was opening: the connection carries the
                // old settings, so drop it and open again with the current ones.
                let env_prod = this.ctx.as_ref().is_some_and(|c| c.production);
                let stale = this
                    .sessions
                    .get(&name)
                    .is_some_and(|s| (s.allow_writes, env_prod || s.mark_prod) != (aw, prod));
                if stale {
                    if let Ok(Ok((db, _))) = res {
                        runtime().spawn(async move {
                            let _ = db.close().await;
                        });
                    }
                    this.connect(&name, then, cx);
                    cx.notify();
                    return;
                }
                match res {
                    Ok(Ok((db, schema))) => {
                        if let Some(s) = this.sessions.get_mut(&name) {
                            s.db = Some(db);
                        }
                        match schema {
                            Ok(info) => {
                                this.auto_expand(&name, &info);
                                this.fill_starter(&name, Some(&info), cx);
                                this.states.insert(name.clone(), SchemaState::Ready(info));
                                this.set_status(format!("Connected to {name}"), Level::Ok);
                            }
                            Err(e) => {
                                this.states
                                    .insert(name.clone(), SchemaState::Failed(e.to_string()));
                                this.set_status(
                                    format!("Connected, but the schema failed: {e}"),
                                    Level::Error,
                                );
                            }
                        }
                        this.rebuild_tree();
                        if let Some(stmts) = then {
                            this.launch(stmts, false, cx);
                        }
                    }
                    Ok(Err(OpenErr::SignIn(vars))) => {
                        this.states.remove(&name);
                        // Nothing to load until signed in: no "Loading…" row.
                        this.expanded.remove(&model::conn_key(&name));
                        this.set_status(model::sign_in_title(&name, this.env_name()), Level::Info);
                        this.pending_sign_in = Some((name.clone(), vars, then));
                        if this.hosted {
                            this.goto = Some("connection");
                        }
                        this.rebuild_tree();
                    }
                    Ok(Err(OpenErr::Db(e))) => {
                        this.states
                            .insert(name.clone(), SchemaState::Failed(e.to_string()));
                        let why = model::friendly_error(&this.kind_of(&name), &e.to_string());
                        this.set_status(format!("Cannot connect to {name}: {why}"), Level::Error);
                        this.rebuild_tree();
                    }
                    Err(e) => this.set_status(e.to_string(), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn auto_expand(&mut self, name: &str, info: &rigel_db::SchemaInfo) {
        for sch in &info.schemas {
            if info.schemas.len() <= 3 || matches!(sch.name.as_str(), "main" | "public" | "dbo") {
                self.expanded.insert(model::schema_key(name, &sch.name));
            }
        }
    }

    /// Drop the live connection so the next run reconnects with new settings.
    fn reset_connection(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            return;
        };
        if let Some(db) = self.sessions.get_mut(&name).and_then(|s| s.db.take()) {
            runtime().spawn(async move {
                let _ = db.close().await;
            });
        }
        self.states.remove(&name);
        self.rebuild_tree();
        if self.expanded.contains(&model::conn_key(&name)) {
            self.connect(&name, None, cx);
        }
    }

    fn test_active(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else {
            self.set_status(NO_COLLECTION, Level::Error);
            cx.notify();
            return;
        };
        let Some(name) = self.active.clone() else {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        };
        if self.refuse_untrusted(cx) {
            return;
        }
        let Some(cfg) = self
            .conns
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.clone())
        else {
            self.set_status(format!("{name} is no longer in databases/"), Level::Error);
            cx.notify();
            return;
        };
        self.test_config(ctx, cfg, None, cx);
    }

    /// Connect and ping in the background. `sqlite_create` is the form's "Create the file"
    /// switch: with it on, a missing file is expected rather than an error.
    fn test_config(
        &mut self,
        ctx: DbContext,
        cfg: ConnectionConfig,
        sqlite_create: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.testing {
            return;
        }
        self.testing = true;
        self.set_status("Testing connection…", Level::Info);
        let kind = cfg.kind.clone();
        let job = runtime().spawn(async move {
            if let Some(create) = sqlite_create
                && let Some(path) = cfg.database.clone().filter(|p| sqlite_file_path(p))
                && !tokio::fs::try_exists(&path).await.unwrap_or(false)
            {
                return if create {
                    Ok(None)
                } else {
                    Err(format!(
                        "No file at {path}. Choose an existing file, or turn on \
                         \"Create the file\""
                    ))
                };
            }
            conn::test(&ctx, &cfg)
                .await
                .map(Some)
                .map_err(|e| model::friendly_error(&kind, &e.to_string()))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                this.testing = false;
                match res {
                    Ok(Ok(Some(ms))) => this.set_status(
                        format!("Connection works: connected and answered in {ms} ms"),
                        Level::Ok,
                    ),
                    Ok(Ok(None)) => this.set_status(
                        "The file does not exist yet: Save creates an empty database there",
                        Level::Ok,
                    ),
                    Ok(Err(e)) => this.set_status(format!("Connection failed: {e}"), Level::Error),
                    Err(e) => this.set_status(e.to_string(), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- running ---------------------------------------------------------------------

    /// Statements to run: all of them, the selection when there is one, or
    /// the one under the caret.
    fn statements(&self, all: bool, cx: &Context<Self>) -> Vec<String> {
        let ed = self.editor.read(cx);
        if !all && let Some(sel) = ed.selected_text().filter(|s| !s.trim().is_empty()) {
            return model::split_statements(&sel)
                .into_iter()
                .map(|s| s.text)
                .collect();
        }
        let text = ed.text();
        let stmts = model::split_statements(&text);
        if all {
            return stmts.into_iter().map(|s| s.text).collect();
        }
        model::statement_at(&stmts, ed.caret_byte())
            .map(|s| vec![s.text.clone()])
            .unwrap_or_default()
    }

    /// Run the selection or the statement at the caret (or every statement).
    pub fn run(&mut self, all: bool, cx: &mut Context<Self>) {
        let stmts = self.statements(all, cx);
        self.run_stmts(stmts, false, cx);
    }

    /// Guard and start `stmts`. `confirmed` is true only straight after the typed
    /// production confirmation: it is stored per run, so a confirmation never carries
    /// over to a later run (even one that supersedes the confirmed run mid-flight).
    fn run_stmts(&mut self, stmts: Vec<String>, confirmed: bool, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        };
        if let Some(why) = self.conn_problem() {
            self.set_status(why, Level::Error);
            cx.notify();
            return;
        }
        if self.refuse_untrusted(cx) {
            return;
        }
        if stmts.is_empty() {
            self.set_status("Nothing to run", Level::Info);
            cx.notify();
            return;
        }
        let kind = self.kind_of(&name);
        if let Some(s) = self.sessions.get(&name) {
            s.confirmed.store(confirmed, Ordering::SeqCst);
        }
        match model::guard(
            &stmts,
            &kind,
            self.allow_writes(),
            self.production(),
            confirmed,
        ) {
            Guard::Run => {}
            Guard::Refused(why) => {
                self.set_status(format!("Refused: {why}"), Level::Error);
                cx.notify();
                return;
            }
            Guard::NeedsConfirm { reason } => {
                self.typed.clear();
                self.mode = Mode::Confirm { stmts, reason };
                cx.notify();
                return;
            }
        }
        let connected = self.sessions.get(&name).is_some_and(|s| s.db.is_some());
        if connected {
            self.launch(stmts, false, cx);
        } else {
            self.connect(&name, Some(stmts), cx);
        }
    }

    /// Start streaming. `extend` raises the cap and keeps the loaded rows.
    fn launch(&mut self, stmts: Vec<String>, extend: bool, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            return;
        };
        let Some(db) = self.sessions.get(&name).and_then(|s| s.db.clone()) else {
            return;
        };
        if let Some(j) = self.running.take() {
            j.abort();
        }
        self.run_gen += 1;
        let gen_ = self.run_gen;
        let kind = self.kind_of(&name);
        let max_rows = extend.then(|| self.grid.rows.len() + PAGE);
        if extend {
            self.grid.begin_extend();
        } else {
            self.grid = Grid::default();
            self.last_run = stmts.clone();
        }
        let sql_text = stmts.join(";\n");
        self.set_status("Running…", Level::Info);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let job = runtime().spawn(conn::run_statements(db, kind, stmts, max_rows, tx));
        self.running = Some(job);
        cx.spawn(async move |this, cx| {
            let mut error = None;
            let mut last_ms = 0u64;
            let mut summary = String::new();
            while let Some(msg) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.run_gen != gen_ {
                        return false;
                    }
                    match msg {
                        Msg::Start { index, total } if total > 1 => {
                            this.set_status(format!("Running {}/{total}…", index + 1), Level::Info);
                        }
                        Msg::Start { .. } => {}
                        Msg::Columns(c) => {
                            if !extend {
                                this.grid = Grid::begin(c);
                            }
                        }
                        Msg::Rows(r) => {
                            this.grid.push_batch(r);
                            this.set_status(
                                format!(
                                    "Running… {}",
                                    crate::model::count_noun(this.grid.rows.len(), "row", "rows")
                                ),
                                Level::Info,
                            );
                        }
                        Msg::Done { truncated, ms } => {
                            this.grid.truncated = truncated;
                            this.grid.elapsed_ms = ms;
                            last_ms = ms;
                            summary = crate::model::count_noun(this.grid.rows.len(), "row", "rows");
                        }
                        Msg::Affected { rows, ms } => {
                            this.grid = Grid::default();
                            last_ms = ms;
                            summary = format!(
                                "{} affected",
                                crate::model::count_noun(rows as usize, "row", "rows")
                            );
                        }
                        Msg::Error(e) => error = Some(e),
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if this.run_gen != gen_ {
                    return;
                }
                this.running = None;
                let ok = error.is_none();
                match &error {
                    Some(e) => this.set_status(e.clone(), Level::Error),
                    None => {
                        this.result_rev += 1;
                        this.set_status(format!("{summary} in {last_ms} ms"), Level::Ok)
                    }
                }
                if let Some(sess) = this.active.clone().and_then(|n| this.sessions.get_mut(&n)) {
                    sess.confirmed.store(false, Ordering::SeqCst);
                    if !extend {
                        model::push_history(
                            &mut sess.history,
                            HistoryEntry {
                                sql: sql_text,
                                ok,
                                ms: last_ms,
                            },
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.running.take() else {
            return;
        };
        job.abort();
        self.run_gen += 1;
        if let Some(db) = self
            .active
            .as_ref()
            .and_then(|n| self.sessions.get(n))
            .and_then(|s| s.db.clone())
        {
            runtime().spawn(async move {
                let _ = db.cancel().await;
            });
        }
        if let Some(s) = self.active.clone().and_then(|n| self.sessions.get_mut(&n)) {
            s.confirmed.store(false, Ordering::SeqCst);
        }
        self.set_status(
            format!("Cancelled ({} rows loaded)", self.grid.rows.len()),
            Level::Info,
        );
        cx.notify();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let stmts = self.last_run.clone();
        if stmts.len() == 1 && self.grid.truncated && self.running.is_none() {
            self.launch(stmts, true, cx);
        }
    }

    // ---- completion ---------------------------------------------------------------------

    fn schema_of_active(&self) -> Option<&rigel_db::SchemaInfo> {
        match self.states.get(self.active.as_ref()?) {
            Some(SchemaState::Ready(i)) => Some(i),
            _ => None,
        }
    }

    fn refresh_completions(&mut self, cx: &mut Context<Self>) {
        let (text, caret) = {
            let e = self.editor.read(cx);
            (e.text(), e.caret_byte())
        };
        self.comp_range = model::word_at(&text, caret).0;
        self.comps = model::candidates(&text, caret, self.schema_of_active(), 8);
        cx.notify();
    }

    fn accept(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.comps.get(ix).cloned() else {
            return;
        };
        let range = self.comp_range.clone();
        self.editor.update(cx, |e, cx| {
            e.replace_bytes(range, &c.label, cx);
            e.focus(window);
        });
        self.refresh_completions(cx);
    }

    // ---- actions ---------------------------------------------------------------------------

    fn copy(&mut self, text: Option<String>, what: &str, cx: &mut Context<Self>) {
        if let Some(t) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(t));
            self.set_status(format!("Copied {what}"), Level::Ok);
        } else {
            self.set_status("Select a cell first", Level::Info);
        }
        cx.notify();
    }

    fn use_in_test(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        };
        let sql = self
            .last_run
            .first()
            .cloned()
            .or_else(|| self.statements(false, cx).into_iter().next())
            .unwrap_or_default();
        if sql.is_empty() {
            self.set_status("Write a query first", Level::Info);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(model::test_snippet(&name, &sql)));
            self.set_status(
                "Copied a pm.db.query snippet with an assertion; paste it into a test script",
                Level::Ok,
            );
        }
        cx.notify();
    }

    fn preview(&mut self, key: &str, cx: &mut Context<Self>) {
        // key = t:<conn>/<schema>/<table>
        let Some(rest) = key.strip_prefix("t:") else {
            return;
        };
        let mut it = rest.splitn(3, '/');
        let (Some(conn), Some(schema), Some(table)) = (it.next(), it.next(), it.next()) else {
            return;
        };
        self.select(conn, cx);
        let sql = model::preview_sql(&self.kind_of(conn), schema, table);
        self.editor.update(cx, |e, cx| e.set_text(&sql, cx));
        self.run(true, cx);
    }

    fn toggle_writes(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(&name) {
            s.allow_writes = !s.allow_writes;
            let on = s.allow_writes;
            self.set_status(
                if on {
                    "Writes allowed for this session. Production writes still ask first"
                } else {
                    "Read-only again"
                },
                if on { Level::Info } else { Level::Ok },
            );
        }
        self.reset_connection(cx);
        cx.notify();
    }

    fn toggle_prod(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(&name) {
            s.mark_prod = !s.mark_prod;
        }
        self.reset_connection(cx);
        cx.notify();
    }

    fn confirm_run(&mut self, cx: &mut Context<Self>) {
        let Mode::Confirm { stmts, .. } = std::mem::replace(&mut self.mode, Mode::Main) else {
            return;
        };
        let name = self.active.clone().unwrap_or_default();
        if !model::confirm_matches(&self.typed, &name) {
            self.mode = Mode::Confirm {
                stmts,
                reason: "Type the connection name exactly".into(),
            };
            cx.notify();
            return;
        }
        self.run_stmts(stmts, true, cx);
    }

    // ---- new connection form ------------------------------------------------------------------

    pub(super) fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const ALL: [Field; 11] = [
            Field::Name,
            Field::Host,
            Field::Port,
            Field::Database,
            Field::File,
            Field::User,
            Field::Password,
            Field::Url,
            Field::Region,
            Field::Endpoint,
            Field::Profile,
        ];
        let kind = "postgres";
        let mut inputs = HashMap::new();
        let mut subs = Vec::new();
        for f in ALL {
            // Real defaults are values; examples are hints.
            let value = match f {
                Field::Host => "localhost".to_owned(),
                Field::Port => model::default_port(kind)
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let masked = matches!(f, Field::Password | Field::Url);
            let hint = model::field_hint(kind, f, false);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .masked(masked)
                    .default_value(value)
            });
            // `{{` autocomplete where a value may be a variable (never the password; the
            // URL field is skipped by the popup while it is masked).
            if !matches!(f, Field::Name | Field::File | Field::Password) {
                crate::widgets::var_complete::attach_input(&input, window, cx);
            }
            let sub = cx.subscribe(
                &input,
                move |this: &mut Self, _, ev: &gpui_component::input::InputEvent, cx| {
                    if matches!(ev, gpui_component::input::InputEvent::Change)
                        && let Some(fi) = &mut this.form
                        && fi.error.as_ref().is_some_and(|e| e.field == Some(f))
                    {
                        // Typing in the marked field clears its message.
                        fi.error = None;
                        cx.notify();
                    }
                },
            );
            subs.push(sub);
            inputs.insert(f, input);
        }
        if let Some(name) = inputs.get(&Field::Name) {
            name.update(cx, |i, cx| i.focus(window, cx));
        }
        self.form = Some(FormInputs {
            kind: kind.into(),
            inputs,
            use_url: false,
            existing_secret: false,
            create_file: false,
            error: None,
            pending_file: None,
            envs: Vec::new(),
            per_env: false,
            // Offered in the active environment by default.
            environments: self
                .env_name()
                .map(|e| vec![e.to_owned()])
                .unwrap_or_default(),
            env_rows: Vec::new(),
            edit: None,
            base: None,
            copied_from: None,
            _subs: subs,
        });
        self.copy = None;
        self.mode = Mode::NewConn;
        self.status = None;
        self.load_form_envs(cx);
        cx.notify();
    }

    /// Switch the form to `kind`: the port follows the kind unless the user changed it.
    fn set_form_kind(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fi) = &mut self.form else {
            return;
        };
        let old = std::mem::replace(&mut fi.kind, kind.to_owned());
        fi.error = None;
        if let Some(port) = fi.input(Field::Port).cloned() {
            let cur = port.read(cx).value().to_string();
            let old_default = model::default_port(&old).map(|p| p.to_string());
            if cur.trim().is_empty() || Some(cur.trim().to_owned()) == old_default {
                let text = model::default_port(kind)
                    .map(|p| p.to_string())
                    .unwrap_or_default();
                port.update(cx, |i, cx| i.set_value(text, window, cx));
            }
        }
        self.sync_form_hints(window, cx);
        self.status = None;
        cx.notify();
    }

    /// Placeholders and masking follow the kind and the "existing secret" switch.
    fn sync_form_hints(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fi) = &self.form else {
            return;
        };
        let existing = fi.existing_secret;
        for (f, input) in fi.inputs.clone() {
            let hint = edit::form_hint(fi, f, existing);
            let masked = matches!(f, Field::Password | Field::Url) && !existing;
            input.update(cx, |i, cx| {
                i.set_placeholder(hint, window, cx);
                i.set_masked(masked, window, cx);
            });
        }
    }

    fn toggle_existing_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fi) = &mut self.form {
            fi.existing_secret = !fi.existing_secret;
            fi.error = None;
            // The field now means something else: never reuse a typed password as a name.
            for f in [Field::Password, Field::Url] {
                if let Some(i) = fi.input(f).cloned() {
                    i.update(cx, |i, cx| i.set_value("", window, cx));
                }
            }
        }
        self.sync_form_hints(window, cx);
        cx.notify();
    }

    /// "Choose file…": pick an existing SQLite file.
    fn pick_sqlite_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use this database".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| {
                    this.set_sqlite_file(p.to_string_lossy().into_owned(), false, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// "New file…": choose where a new, empty SQLite file goes (created on Save).
    fn new_sqlite_file(&mut self, cx: &mut Context<Self>) {
        let dir = self
            .ctx
            .as_ref()
            .map(|c| c.root.clone())
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some("app.sqlite"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(p))) = rx.await {
                this.update(cx, |this, cx| {
                    this.set_sqlite_file(p.to_string_lossy().into_owned(), true, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// Put a picked path into the file field (and a name, when none is typed yet).
    fn set_sqlite_file(&mut self, path: String, create: bool, cx: &mut Context<Self>) {
        let Some(fi) = &mut self.form else {
            return;
        };
        fi.create_file = create;
        fi.error = None;
        fi.pending_file = Some(path);
        cx.notify();
    }

    /// Apply a picked file on the next frame (setting an input needs the window).
    fn apply_pending_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fi) = &mut self.form else {
            return;
        };
        let Some(path) = fi.pending_file.take() else {
            return;
        };
        if let Some(i) = fi.input(Field::File).cloned() {
            let p = path.clone();
            i.update(cx, |i, cx| i.set_value(p, window, cx));
        }
        if let Some(n) = fi.input(Field::Name).cloned()
            && n.read(cx).value().trim().is_empty()
            && let Some(stem) = std::path::Path::new(&path).file_stem()
        {
            let stem = stem.to_string_lossy().into_owned();
            n.update(cx, |i, cx| i.set_value(stem, window, cx));
        }
    }

    fn read_form(&self, cx: &Context<Self>) -> Option<Form> {
        let f = self.form.as_ref()?;
        let v = |x: Field| {
            f.input(x)
                .map(|i| i.read(cx).value().to_string())
                .unwrap_or_default()
        };
        Some(Form {
            kind: f.kind.clone(),
            name: v(Field::Name),
            host: v(Field::Host),
            port: v(Field::Port),
            database: v(Field::Database),
            file: v(Field::File),
            user: v(Field::User),
            password: v(Field::Password),
            url: v(Field::Url),
            use_url: f.use_url,
            existing_secret: f.existing_secret,
            region: v(Field::Region),
            endpoint: v(Field::Endpoint),
            profile: v(Field::Profile),
            environments: f.environments.clone(),
            saved_secrets: edit::saved_secrets(f),
        })
    }

    /// Read the collection's environments for the "Different per environment" switch.
    fn load_form_envs(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let job = runtime().spawn_blocking(move || conn::load_envs(&root));
        cx.spawn(async move |this, cx| {
            if let Ok(envs) = job.await {
                this.update(cx, |this, cx| {
                    if let Some(fi) = &mut this.form {
                        fi.envs = envs;
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Turn "Different per environment" on or off. On: one row per environment, prefilled
    /// from the shared fields (or the environment's value of a `{{variable}}` already named).
    fn toggle_per_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fi) = &self.form else {
            return;
        };
        if fi.envs.is_empty() {
            self.set_status(
                "Add an environment first: each environment gets its own host, database and \
                 password",
                Level::Info,
            );
            cx.notify();
            return;
        }
        if fi.per_env {
            if let Some(fi) = &mut self.form {
                fi.per_env = false;
                fi.env_rows.clear();
                fi.error = None;
            }
            cx.notify();
            return;
        }
        let shared: HashMap<Field, String> = fi
            .inputs
            .iter()
            .map(|(f, i)| (*f, i.read(cx).value().to_string()))
            .collect();
        let envs = fi.envs.clone();
        let mut rows = Vec::new();
        for e in &envs {
            let mut inputs = HashMap::new();
            for (f, v) in &shared {
                if *f == Field::Name {
                    continue;
                }
                let secret = matches!(f, Field::Password | Field::Url);
                let value = if secret {
                    String::new()
                } else {
                    model::whole_ref(v)
                        .and_then(|var| e.vars.iter().find(|(k, _)| k == var))
                        .map_or_else(|| v.clone(), |(_, x)| x.clone())
                };
                let hint = edit::form_hint(fi, *f, false);
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(hint)
                        .masked(secret)
                        .default_value(value)
                });
                if !matches!(f, Field::File | Field::Password) {
                    crate::widgets::var_complete::attach_input(&input, window, cx);
                }
                inputs.insert(*f, input);
            }
            rows.push(EnvRow {
                env: e.name.clone(),
                production: e.production,
                inputs,
                test: None,
                testing: false,
            });
        }
        if let Some(fi) = &mut self.form {
            fi.per_env = true;
            fi.env_rows = rows;
            fi.error = None;
        }
        self.status = None;
        cx.notify();
    }

    /// Show a validation problem at its field and in the status line.
    fn form_error(&mut self, e: FormError, kind: &str, existing: bool, cx: &mut Context<Self>) {
        let msg = match e.field {
            Some(f) => format!("{}: {}", model::field_label(kind, f, existing), e.msg),
            None => e.msg.clone(),
        };
        self.set_status(msg, Level::Error);
        if let Some(fi) = &mut self.form {
            fi.error = Some(e);
        }
        cx.notify();
    }

    /// Validate the form into what Save writes. Problems go to the field and the status
    /// line, never nowhere.
    fn form_plan(&mut self, cx: &mut Context<Self>) -> Option<(DbContext, SavePlan)> {
        let Some(ctx) = self.ctx.clone() else {
            self.set_status(NO_COLLECTION, Level::Error);
            cx.notify();
            return None;
        };
        let Some(form) = self.read_form(cx) else {
            self.set_status(
                "The form is closed. Click + New to add a connection",
                Level::Error,
            );
            cx.notify();
            return None;
        };
        let per_env = self.form.as_ref().is_some_and(|f| f.per_env);
        let plan = if per_env {
            let rows = self.read_env_rows(cx);
            let editing = self
                .form
                .as_ref()
                .and_then(|f| f.edit.as_ref())
                .map(|e| e.name.clone());
            let taken: HashSet<String> = self
                .conns
                .iter()
                .filter(|(n, _)| Some(n) != editing.as_ref())
                .flat_map(|(_, c)| model::config_vars(c))
                .collect();
            model::build_env_config(&form, &rows, &taken, &ctx.root).map(|b| SavePlan {
                sqlite_files: if b.config.kind == "sqlite" {
                    b.env_vars
                        .iter()
                        .filter_map(|(env, vars)| {
                            vars.first().map(|(_, v)| (Some(env.clone()), v.clone()))
                        })
                        .collect()
                } else {
                    Vec::new()
                },
                name: b.name,
                config: b.config,
                secrets: b
                    .secrets
                    .into_iter()
                    .map(|(e, n, v)| (Some(e), n, v))
                    .collect(),
                env_vars: b.env_vars,
            })
        } else {
            model::build_config(&form).map(|mut b| {
                if b.config.kind == "sqlite"
                    && let Some(p) = &b.config.database
                {
                    b.config.database = Some(model::sqlite_path(&ctx.root, p));
                }
                SavePlan {
                    sqlite_files: if b.config.kind == "sqlite" {
                        b.config
                            .database
                            .clone()
                            .map(|p| vec![(None, p)])
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                    name: b.name,
                    config: b.config,
                    secrets: b.secrets.into_iter().map(|(n, v)| (None, n, v)).collect(),
                    env_vars: Vec::new(),
                }
            })
        };
        match plan {
            Ok(mut p) => {
                self.carry_saved(&mut p);
                if let Some(fi) = &mut self.form {
                    fi.error = None;
                }
                Some((ctx, p))
            }
            Err(e) => {
                self.form_error(e, &form.kind, form.existing_secret && !per_env, cx);
                None
            }
        }
    }

    fn read_env_rows(&self, cx: &Context<Self>) -> Vec<model::EnvValues> {
        let Some(fi) = &self.form else {
            return Vec::new();
        };
        fi.env_rows
            .iter()
            .map(|r| model::EnvValues {
                env: r.env.clone(),
                values: r
                    .inputs
                    .iter()
                    .map(|(f, i)| (*f, i.read(cx).value().to_string()))
                    .collect(),
            })
            .collect()
    }

    fn form_test(&mut self, cx: &mut Context<Self>) {
        let Some((ctx, mut plan)) = self.form_plan(cx) else {
            return;
        };
        if self.refuse_untrusted(cx) {
            return;
        }
        // A test checks the values; where the connection is offered does not matter.
        plan.config.environments.clear();
        if !plan.env_vars.is_empty() {
            self.test_every_env(ctx, plan, cx);
            return;
        }
        let create = self.form.as_ref().is_some_and(|f| f.create_file);
        let sqlite = (plan.config.kind == "sqlite").then_some(create);
        // Typed secrets are tried from memory; nothing is stored until Save.
        let typed: Vec<(String, String)> =
            plan.secrets.into_iter().map(|(_, n, v)| (n, v)).collect();
        let ctx = conn::with_unsaved_secrets(&ctx, &typed);
        self.test_config(ctx, plan.config, sqlite, cx);
    }

    /// "Test in every environment": connect and ping with each environment's values, off the
    /// UI thread, and mark each row. Nothing beyond a ping runs.
    fn test_every_env(&mut self, ctx: DbContext, plan: SavePlan, cx: &mut Context<Self>) {
        let Some(fi) = &mut self.form else {
            return;
        };
        if fi.env_rows.iter().any(|r| r.testing) {
            return;
        }
        let create = fi.create_file;
        let envs = fi.envs.clone();
        for row in &mut fi.env_rows {
            row.testing = true;
            row.test = None;
        }
        self.set_status("Testing every environment…", Level::Info);
        for (env, values) in plan.env_vars {
            let mut scopes = rigel_script::VariableScopes::default();
            if let Some(e) = envs.iter().find(|e| e.name == env) {
                scopes.environment.extend(e.vars.iter().cloned());
            }
            scopes.environment.extend(values);
            for (e, n, v) in &plan.secrets {
                if e.as_deref() == Some(env.as_str()) {
                    scopes.local.insert(n.clone(), v.clone());
                }
            }
            let ectx = DbContext {
                root: ctx.root.clone(),
                scopes,
                env_name: Some(env.clone()),
                production: false,
                trusted: ctx.trusted,
            };
            let cfg = plan.config.clone();
            // Testing a row checks its values; where the connection is offered does not matter.
            let mut cfg = cfg;
            cfg.environments.clear();
            let file = plan
                .sqlite_files
                .iter()
                .find(|(e, _)| e.as_deref() == Some(env.as_str()))
                .map(|(_, f)| f.clone());
            let job = runtime().spawn(async move {
                if let Some(path) = file.filter(|p| sqlite_file_path(p))
                    && !tokio::fs::try_exists(&path).await.unwrap_or(false)
                {
                    return if create {
                        Ok("file does not exist yet: Save creates it".to_owned())
                    } else {
                        Err(format!("No file at {path}"))
                    };
                }
                let kind = cfg.kind.clone();
                conn::test(&ectx, &cfg)
                    .await
                    .map(|ms| format!("connected in {ms} ms"))
                    .map_err(|e| model::friendly_error(&kind, &e.to_string()))
            });
            cx.spawn(async move |this, cx| {
                let res = job.await.unwrap_or_else(|e| Err(e.to_string()));
                this.update(cx, |this, cx| {
                    let Some(fi) = &mut this.form else {
                        return;
                    };
                    if let Some(r) = fi.env_rows.iter_mut().find(|r| r.env == env) {
                        r.testing = false;
                        r.test = Some(res);
                    }
                    if fi.env_rows.iter().all(|r| !r.testing) {
                        let bad = fi
                            .env_rows
                            .iter()
                            .filter(|r| matches!(r.test, Some(Err(_))))
                            .count();
                        let n = fi.env_rows.len();
                        if bad == 0 {
                            this.set_status(format!("Works in all {n} environments"), Level::Ok);
                        } else {
                            this.set_status(
                                format!("Fails in {bad} of {n} environments: see the table"),
                                Level::Error,
                            );
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn form_save(&mut self, cx: &mut Context<Self>) {
        let Some((ctx, plan)) = self.form_plan(cx) else {
            return;
        };
        let editing = self
            .form
            .as_ref()
            .and_then(|f| f.edit.as_ref())
            .map(|e| e.name.clone());
        if editing.as_deref() != Some(plan.name.as_str())
            && self.conns.iter().any(|(n, _)| *n == plan.name)
        {
            let msg = format!("A connection named {} already exists", plan.name);
            self.set_status(format!("Name: {msg}"), Level::Error);
            if let Some(fi) = &mut self.form {
                fi.error = Some(FormError {
                    field: Some(Field::Name),
                    msg,
                });
            }
            cx.notify();
            return;
        }
        if editing.is_some() {
            // Files only (allowed untrusted); an open session reconnects only when trusted.
            self.edit_save(ctx, plan, cx);
            return;
        }
        let create = self.form.as_ref().is_some_and(|f| f.create_file);
        let root = ctx.root.clone();
        let name = plan.name.clone();
        let has_secret = !plan.secrets.is_empty();
        let envs = plan.env_vars.len();
        self.set_status(format!("Saving {name}…"), Level::Info);
        let job = runtime().spawn_blocking(move || save_plan(&root, plan, create));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(())) => {
                        this.mode = Mode::Main;
                        this.form = None;
                        let mut msg = format!("Saved databases/{name}.toml");
                        if envs > 0 {
                            msg.push_str(&format!(" and its values in {envs} environments"));
                        }
                        if has_secret {
                            msg.push_str(" (secrets are in the OS keychain, not in files)");
                        }
                        msg.push_str(". Connecting…");
                        this.set_status(msg, Level::Ok);
                        this.select_after_reload = Some(name);
                        this.reload(cx);
                        connections_changed(cx);
                    }
                    Ok(Err(e)) => {
                        this.set_status(e.msg.clone(), Level::Error);
                        if let Some(fi) = &mut this.form {
                            fi.error = Some(e);
                        }
                    }
                    Err(e) => this.set_status(e.to_string(), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// After Save: select the new connection, give it a starter query, focus the editor
    /// and connect, so Run works right away (or the status says why it cannot).
    fn open_saved(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.trusted() {
            // Saved (files only); connecting waits until the collection is trusted.
            self.active = Some(name.to_owned());
            self.rebuild_tree();
            self.set_status(
                format!("Saved databases/{name}.toml. {}", conn::UNTRUSTED),
                Level::Info,
            );
            return;
        }
        if self.hosted {
            // The SQL belongs to the item: only the connection changes. The tab shows its
            // Query sub-tab (the starter SQL waits there) with the editor focused.
            self.active = Some(name.to_owned());
            self.grid = Grid::default();
            self.fill_starter(name, None, cx);
            self.goto = Some("query");
            self.focus_editor = true;
            self.connect(name, None, cx);
            return;
        }
        self.select(name, cx);
        self.fill_starter(name, None, cx);
        self.expanded.insert(model::conn_key(name));
        self.rebuild_tree();
        self.focus_editor = true;
        self.connect(name, None, cx);
    }

    /// Put a starter query in an empty editor for `name` (when it is the active connection).
    fn fill_starter(
        &mut self,
        name: &str,
        schema: Option<&rigel_db::SchemaInfo>,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() != Some(name) || !self.editor.read(cx).text().trim().is_empty() {
            return;
        }
        let sql = model::starter_query(&self.kind_of(name), schema);
        if !sql.is_empty() {
            self.editor.update(cx, |e, cx| e.set_text(&sql, cx));
        }
    }

    // ---- rendering --------------------------------------------------------------------------------

    pub(super) fn btn(
        id: &'static str,
        text: &str,
        tip: &str,
        primary: bool,
        p: Palette,
    ) -> gpui::Stateful<gpui::Div> {
        if !primary {
            return icon_btn(id, text.to_owned(), tip.to_owned(), p)
                .px(s(10.))
                .border_color(p.c(p.border));
        }
        crate::ui::id_div(id)
            .flex()
            .items_center()
            .justify_center()
            .h(s(24.))
            .px(s(10.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .text_size(s(font::S))
            .bg(p.c(p.accent))
            .text_color(p.c(p.on_accent))
            .font_weight(FontWeight::SEMIBOLD)
            .hover(move |st| st.bg(p.c(p.accent_hi)))
            .tab_index(0)
            .tooltip(crate::ui::tip(tip.to_owned()))
            .child(text.to_owned())
    }

    fn top_bar(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let prod = self.production();
        let writes = self.allow_writes();
        let has = self.active.is_some();
        let mut bar = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .h(s(38.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border));
        bar = bar.child(
            div()
                .text_size(s(font::M))
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    self.active
                        .clone()
                        .unwrap_or_else(|| "No connection".into()),
                ),
        );
        if let Some(env) = self.ctx.as_ref().and_then(|c| c.env_name.clone()) {
            bar = bar.child(pill(env, if prod { p.c(p.err) } else { p.c(p.info) }));
        }
        if prod {
            bar = bar.child(pill("PRODUCTION", p.c(p.err)));
        }
        bar = bar
            .child(div().flex_1())
            .child(
                Self::btn(
                    "db-test",
                    if self.testing { "Testing…" } else { "Test" },
                    if has {
                        "Connect and ping"
                    } else {
                        "Select a connection first"
                    },
                    false,
                    p,
                )
                .when(!has, |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, _, cx| t.test_active(cx))),
            )
            .child(
                Self::btn(
                    "db-prod",
                    if prod { "Unmark prod" } else { "Mark prod" },
                    "Treat this connection as production: writes need a typed confirmation",
                    false,
                    p,
                )
                .when(!has, |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, _, cx| t.toggle_prod(cx))),
            )
            .child(
                Self::btn(
                    "db-writes",
                    if writes {
                        "Writes allowed"
                    } else {
                        "Read-only"
                    },
                    "Allow statements that write, for this session only",
                    false,
                    p,
                )
                .text_color(if writes { p.c(p.warn) } else { p.c(p.ok) })
                .when(!has, |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, _, cx| t.toggle_writes(cx))),
            );
        bar.into_any_element()
    }

    fn tree_view(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let n = self.tree.len();
        let list = uniform_list(
            "db-tree",
            n,
            cx.processor(move |this: &mut Self, range: Range<usize>, _w, cx| {
                let p = pal(cx);
                range
                    .filter_map(|ix| this.tree.get(ix).cloned().map(|r| (ix, r)))
                    .map(|(ix, r)| this.tree_row(ix, r, p, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.tree_scroll.clone())
        .flex_1();
        let body: AnyElement = if self.conns.is_empty() {
            empty_state(
                "No connections",
                "Add one with New connection, or put a file in databases/ in the collection.",
                p,
            )
            .into_any_element()
        } else {
            list.into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .w(s(268.))
            .flex_none()
            .border_r_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(s(12.))
                    .h(s(30.))
                    .flex_none()
                    .child(label("Connections", p))
                    .child(
                        icon_btn("db-new", "+ New", "Add a connection", p)
                            .on_click(cx.listener(|t, _, w, cx| t.open_form(w, cx))),
                    ),
            )
            .child(body)
            .children((self.hidden_count() > 0).then(|| {
                div()
                    .id("db-hidden")
                    .flex_none()
                    .px(s(12.))
                    .py(s(8.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(model::hidden_hint(self.hidden_count(), self.env_name()))
            }))
            .into_any_element()
    }

    fn tree_row(&self, ix: usize, r: TreeRow, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let active = r.kind == RowKind::Connection && self.active.as_deref() == Some(&r.label);
        let key = r.key.clone();
        let (kind, name) = (r.kind, r.label.clone());
        let chevron = match (r.expandable, r.expanded) {
            (false, _) => " ",
            (true, true) => "▾",
            (true, false) => "▸",
        };
        let color = match r.kind {
            RowKind::Note => p.c(p.faint),
            RowKind::Column | RowKind::Index => p.c(p.muted),
            _ => p.c(p.text),
        };
        let sel = r.label.clone();
        let mut row = div()
            .id(("db-tree-row", ix))
            .debug_selector(move || format!("db-tree-{sel}"))
            .flex()
            .items_center()
            .gap(s(5.))
            .h(s(TREE_H))
            .pl(s(8. + r.depth as f32 * 14.))
            .pr(s(8.))
            .cursor_pointer()
            .text_size(s(font::S))
            .text_color(color)
            .when(active, |d| d.bg(p.c(p.raised)))
            .hover(move |st| st.bg(p.c(p.raised)))
            .child(
                div()
                    .w(s(10.))
                    .flex_none()
                    .text_color(p.c(p.faint))
                    .child(chevron),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(s(150.))
                    .overflow_hidden()
                    .when(r.kind == RowKind::Connection, |d| {
                        d.font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(r.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(r.detail.clone()),
            );
        if r.kind == RowKind::Connection {
            let n = name.clone();
            row = row.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |t, e: &gpui::MouseDownEvent, _, cx| {
                    t.open_conn_menu(e.position, &n, cx)
                }),
            );
        }
        if r.kind == RowKind::Table {
            let k2 = key.clone();
            row = row.child(
                div()
                    .id(("db-preview", ix))
                    .flex_none()
                    .px(s(5.))
                    .rounded(s(radius::S))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.accent))
                    .hover(move |st| st.bg(p.c(p.border)))
                    .tooltip(crate::ui::tip("Preview the first 100 rows"))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.preview(&k2, cx);
                    }))
                    .child("SELECT"),
            );
        }
        row.on_click(cx.listener(move |this, _, _, cx| match kind {
            RowKind::Connection => this.click_connection(&name, cx),
            RowKind::Schema | RowKind::Table => this.toggle(&key, cx),
            _ => {}
        }))
        .into_any_element()
    }

    fn editor_pane(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let has = self.active.is_some();
        let (run_tip, all_tip) = if has {
            (
                "Run the selection, or the statement at the cursor (Cmd+Enter). Connects first \
                 when needed",
                "Run every statement in order (Cmd+Shift+Enter)",
            )
        } else {
            ("Select a connection first", "Select a connection first")
        };
        let toolbar = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(12.))
            .h(s(34.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                Self::btn("db-run", "Run", run_tip, true, p)
                    .when(!has, |d| d.opacity(0.45).cursor_default())
                    .on_click(cx.listener(|t, _, _, cx| t.run(false, cx))),
            )
            .child(
                Self::btn("db-run-all", "Run all", all_tip, false, p)
                    .when(!has, |d| d.opacity(0.45).cursor_default())
                    .on_click(cx.listener(|t, _, _, cx| t.run(true, cx))),
            )
            .when(running, |d| {
                d.child(
                    Self::btn("db-cancel", "Cancel", "Stop the running query", false, p)
                        .text_color(p.c(p.err))
                        .on_click(cx.listener(|t, _, _, cx| t.cancel(cx))),
                )
            })
            .child(div().flex_1())
            .child(
                Self::btn(
                    "db-history",
                    "History",
                    "Queries run on this connection",
                    false,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| {
                    t.mode = if matches!(t.mode, Mode::History) {
                        Mode::Main
                    } else {
                        Mode::History
                    };
                    cx.notify();
                })),
            )
            .child(
                Self::btn(
                    "db-use",
                    "Use in test",
                    "Copy a pm.db.query snippet with an assertion",
                    false,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.use_in_test(cx))),
            );
        let mut chips = div()
            .flex()
            .items_center()
            .gap(s(4.))
            .px(s(12.))
            .h(s(26.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .overflow_hidden();
        if self.comps.is_empty() {
            chips = chips.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("Completion: type a keyword, table or alias.column"),
            );
        }
        for (ix, c) in self.comps.iter().enumerate() {
            let tag = match c.kind {
                CompKind::Keyword => ("kw", p.c(p.violet)),
                CompKind::Table => ("tbl", p.c(p.info)),
                CompKind::Column => ("col", p.c(p.ok)),
            };
            chips = chips.child(
                div()
                    .id(("db-comp", ix))
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .px(s(6.))
                    .h(s(20.))
                    .rounded(s(radius::S))
                    .cursor_pointer()
                    .bg(p.c(p.raised))
                    .text_size(s(font::S))
                    .hover(move |st| st.bg(p.c(p.border)))
                    .tooltip(crate::ui::tip(c.detail.clone()))
                    .on_click(cx.listener(move |t, _, w, cx| t.accept(ix, w, cx)))
                    .child(div().text_size(s(font::XS)).text_color(tag.1).child(tag.0))
                    .child(c.label.clone()),
            );
        }
        let hosted = self.hosted;
        div()
            .flex()
            .flex_col()
            .when(!hosted, |d| d.h(s(210.)).flex_none())
            .when(hosted, |d| d.flex_1().min_h_0())
            .border_b_1()
            .border_color(p.c(p.border))
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .debug_selector(|| "db-editor".into())
                    .child(self.editor.clone()),
            )
            .child(chips)
            .into_any_element()
    }

    fn grid_view(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let g = &self.grid;
        if g.columns.is_empty() {
            let (t, sub) = match &self.status {
                // A form message is not a query result.
                Some((m, Level::Error)) if !matches!(self.mode, Mode::NewConn) => {
                    ("Query failed", m.as_str())
                }
                _ if self.active.is_none() && self.hosted => (
                    "Pick a connection",
                    "Choose or add one in the Connection tab, then write SQL and press Run.",
                ),
                _ if self.active.is_none() => (
                    "Pick a connection",
                    "Choose one on the left, then write SQL and press Run.",
                ),
                _ => (
                    "No results yet",
                    "Run a query. Rows stream in as they arrive.",
                ),
            };
            return empty_state(t, sub, p).into_any_element();
        }
        let total_w = g.total_width();
        let widths = g.widths.clone();
        let mut header = div().flex().h(s(ROW_H + 2.)).flex_none().bg(p.c(p.chrome));
        header = header.child(
            div()
                .w(s(40.))
                .flex_none()
                .border_b_1()
                .border_color(p.c(p.border)),
        );
        for (ci, col) in g.columns.iter().enumerate() {
            header = header.child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .w(s(widths[ci]))
                    .flex_none()
                    .px(s(8.))
                    .border_b_1()
                    .border_r_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::S))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(col.name.clone()),
                    )
                    .child(
                        div()
                            .id(("db-col-resize", ci))
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .w(s(6.))
                            .cursor_col_resize()
                            .hover(move |st| st.bg(p.c(p.accent).opacity(0.5)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |t, ev: &gpui::MouseDownEvent, _, cx| {
                                    let w = t.grid.widths.get(ci).copied().unwrap_or(100.0);
                                    t.resizing = Some((ci, f32::from(ev.position.x), w));
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }
        let n = g.rows.len();
        let list = uniform_list(
            "db-grid",
            n,
            cx.processor(move |this: &mut Self, range: Range<usize>, _w, cx| {
                let p = pal(cx);
                range.map(|r| this.grid_row(r, p, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.grid_scroll.clone())
        .flex_1()
        .min_h_0();
        div()
            .id("db-grid-scroll")
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h_full()
                    .w(s(total_w))
                    .child(header)
                    .child(list),
            )
            .on_mouse_move(cx.listener(|t, ev: &MouseMoveEvent, _, cx| {
                if let Some((c, x0, w0)) = t.resizing {
                    let scale = crate::theme::ui_scale().max(0.1);
                    let w = w0 + (f32::from(ev.position.x) - x0) / scale;
                    t.grid.set_width(c, w);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|t, _: &MouseUpEvent, _, cx| {
                    if t.resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }

    fn grid_row(&self, r: usize, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let g = &self.grid;
        let sel = g.selected;
        let mut row = div()
            .id(("db-row", r))
            .flex()
            .h(s(ROW_H))
            .flex_none()
            .when(r % 2 == 1, |d| d.bg(p.c(p.panel).opacity(0.5)))
            .when(sel.is_some_and(|(sr, _)| sr == r), |d| d.bg(p.c(p.raised)))
            .child(
                div()
                    .w(s(40.))
                    .flex_none()
                    .pr(s(6.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child((r + 1).to_string()),
            );
        for c in 0..g.columns.len() {
            let v = &g.rows[r][c];
            let is_null = matches!(v, DbValue::Null);
            let numeric = matches!(
                v,
                DbValue::Int(_) | DbValue::UInt(_) | DbValue::Float(_) | DbValue::Decimal(_)
            );
            let text = if is_null {
                "NULL".to_owned()
            } else {
                g.cell_label(r, c).unwrap_or_default()
            };
            let on = sel == Some((r, c));
            row = row.child(
                div()
                    .id(("db-cell", r * 4096 + c))
                    .flex()
                    .items_center()
                    .when(numeric, |d| d.justify_end())
                    .w(s(g.widths[c]))
                    .flex_none()
                    .px(s(8.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .border_r_1()
                    .border_color(p.c(p.border).opacity(0.5))
                    .text_size(s(font::S))
                    .font_family(font::MONO)
                    .when(is_null, |d| d.italic().text_color(p.c(p.faint)))
                    .when(!is_null, |d| {
                        d.text_color(if numeric { p.c(p.tok_num) } else { p.c(p.text) })
                    })
                    .when(on, |d| d.bg(p.c(p.selection).opacity(0.5)))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.grid.selected = Some((r, c));
                        cx.notify();
                    }))
                    .child(text),
            );
        }
        row.into_any_element()
    }

    fn footer(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let g = &self.grid;
        let sel = g.selected;
        let (msg, lvl) = self
            .status
            .clone()
            .unwrap_or_else(|| ("Ready".into(), Level::Info));
        let color = match lvl {
            Level::Info => p.c(p.muted),
            Level::Ok => p.c(p.ok),
            Level::Error => p.c(p.err),
        };
        let counts = if g.columns.is_empty() {
            String::new()
        } else {
            format!(
                "{}{} · {} ms",
                crate::model::count_noun(g.rows.len(), "row", "rows"),
                if g.truncated { "+" } else { "" },
                g.elapsed_ms
            )
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(12.))
            .h(s(34.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(s(font::S))
                    .text_color(color)
                    .child(msg),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(counts),
            );
        if g.truncated && self.running.is_none() {
            bar = bar.child(
                Self::btn(
                    "db-more",
                    "Load more",
                    "Fetch up to 10,000 more rows",
                    true,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.load_more(cx))),
            );
        }
        if !g.columns.is_empty() {
            bar = bar
                .child(
                    icon_btn("db-copy-cell", "Cell", "Copy the selected cell", p).on_click(
                        cx.listener(move |t, _, _, cx| {
                            let v = t.grid.selected.and_then(|(r, c)| t.grid.cell_text(r, c));
                            t.copy(v, "cell", cx);
                        }),
                    ),
                )
                .child(
                    icon_btn(
                        "db-copy-row",
                        "Row",
                        "Copy the selected row (tab separated)",
                        p,
                    )
                    .on_click(cx.listener(move |t, _, _, cx| {
                        let v = t.grid.selected.and_then(|(r, _)| t.grid.row_text(r));
                        t.copy(v, "row", cx);
                    })),
                )
                .child(
                    icon_btn(
                        "db-copy-row-json",
                        "Row JSON",
                        "Copy the selected row as JSON",
                        p,
                    )
                    .on_click(cx.listener(move |t, _, _, cx| {
                        let v = t.grid.selected.and_then(|(r, _)| t.grid.row_as_json(r));
                        t.copy(v, "row as JSON", cx);
                    })),
                )
                .child(
                    icon_btn("db-copy-csv", "CSV", "Copy all loaded rows as CSV", p).on_click(
                        cx.listener(|t, _, _, cx| {
                            let v = Some(t.grid.to_csv());
                            t.copy(v, "rows as CSV", cx);
                        }),
                    ),
                )
                .child(
                    icon_btn("db-copy-json", "JSON", "Copy all loaded rows as JSON", p).on_click(
                        cx.listener(|t, _, _, cx| {
                            let v = Some(t.grid.to_json());
                            t.copy(v, "rows as JSON", cx);
                        }),
                    ),
                );
        }
        let _ = sel;
        bar.into_any_element()
    }

    fn history_panel(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let list = self
            .active
            .as_ref()
            .and_then(|n| self.sessions.get(n))
            .map(|s| s.history.clone())
            .unwrap_or_default();
        let mut col = div()
            .id("db-history-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if list.is_empty() {
            col = col.child(empty_state(
                "No history yet",
                "Queries you run appear here.",
                p,
            ));
        }
        for (ix, h) in list.into_iter().enumerate() {
            let sql = h.sql.clone();
            col = col.child(
                div()
                    .id(("db-hist", ix))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(12.))
                    .py(s(5.))
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        let sql = sql.clone();
                        t.editor.update(cx, |e, cx| e.set_text(&sql, cx));
                        t.mode = Mode::Main;
                        t.goto = Some("query");
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(s(8.))
                            .h(s(8.))
                            .flex_none()
                            .rounded_full()
                            .bg(if h.ok { p.c(p.ok) } else { p.c(p.err) }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(s(font::S))
                            .font_family(font::MONO)
                            .child(h.sql.replace('\n', " ")),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("{} ms", h.ms)),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(s(12.))
                    .h(s(30.))
                    .flex_none()
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(label("History (click to load into the editor)", p))
                    .child(
                        icon_btn("db-hist-close", "Close", "Back to results", p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.mode = Mode::Main;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(col)
            .into_any_element()
    }

    pub(super) fn form_panel(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(f) = &self.form else {
            return div().into_any_element();
        };
        let kind = f.kind.clone();
        let use_url = f.use_url && model::offers_url(&kind);
        let existing = f.existing_secret;
        let err = f.error.clone();
        let chip = |id: (&'static str, usize), text: &str, on: bool| {
            crate::ui::id_div(id)
                .px(s(10.))
                .h(s(24.))
                .flex()
                .items_center()
                .rounded(s(12.))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .tab_index(0)
                .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                .bg(if on {
                    p.c(p.accent).opacity(0.12)
                } else {
                    gpui::transparent_black()
                })
                .text_color(if on { p.c(p.accent) } else { p.c(p.muted) })
                .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
                .hover(move |st| st.border_color(p.c(p.accent)))
                .child(text.to_owned())
        };
        let mut kinds = div().flex().flex_wrap().gap(s(4.));
        for (k, lbl, _) in model::KINDS {
            let k = *k;
            kinds = kinds.child(
                chip(("db-kind", kinds_ix(k)), lbl, kind == k)
                    .on_click(cx.listener(move |t, _, w, cx| t.set_form_kind(k, w, cx))),
            );
        }
        let row = |label: &str, body: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(s(10.))
                .child(
                    div()
                        .w(s(130.))
                        .flex_none()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(label.to_owned()),
                )
                .child(body)
        };
        let mut col =
            div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .max_w(px(if f.per_env { 1100. } else { 640. }));
        col = col.child(row("Kind", kinds.into_any_element()));
        if model::offers_url(&kind) {
            let modes = div()
                .flex()
                .gap(s(4.))
                .child(
                    chip(("db-conn-mode", 0), "Host and port", !use_url).on_click(cx.listener(
                        |t, _, _, cx| {
                            if let Some(fi) = &mut t.form {
                                fi.use_url = false;
                                fi.error = None;
                            }
                            cx.notify();
                        },
                    )),
                )
                .child(
                    chip(("db-conn-mode", 1), "Connection URL", use_url).on_click(cx.listener(
                        |t, _, _, cx| {
                            if let Some(fi) = &mut t.form {
                                fi.use_url = true;
                                fi.error = None;
                            }
                            cx.notify();
                        },
                    )),
                );
            col = col.child(row("Connect with", modes.into_any_element()));
        }
        let per_env = f.per_env;
        for field in model::fields_for(&kind, use_url) {
            if per_env && field != Field::Name {
                continue;
            }
            let Some(input) = f.input(field) else {
                continue;
            };
            let bad = err.as_ref().is_some_and(|e| e.field == Some(field));
            let mut body = div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(s(6.))
                .child(
                    crate::ui::field_box(p)
                        .debug_selector(move || format!("db-field-{field:?}"))
                        .when(bad, |d| d.border_color(p.c(p.err)))
                        .child(Input::new(input).appearance(false).bordered(false)),
                );
            if field == Field::File {
                body = body
                    .child(
                        Self::btn(
                            "db-file-pick",
                            "Choose file…",
                            "Pick an existing SQLite file",
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.pick_sqlite_file(cx))),
                    )
                    .child(
                        Self::btn(
                            "db-file-new",
                            "New file…",
                            "Choose where to create a new, empty SQLite file",
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.new_sqlite_file(cx))),
                    );
            }
            col = col.child(row(
                model::field_label(&kind, field, existing),
                body.into_any_element(),
            ));
            if let Some(e) = err.as_ref().filter(|_| bad) {
                col = col.child(
                    div()
                        .id("db-field-error")
                        .pl(s(140.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(e.msg.clone()),
                );
            }
            if field == Field::File {
                let on = f.create_file;
                col =
                    col.child(
                        div()
                            .pl(s(140.))
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(crate::ui::switch("db-create-file", on, p).on_click(
                                cx.listener(|t, _, _, cx| {
                                    if let Some(fi) = &mut t.form {
                                        fi.create_file = !fi.create_file;
                                        fi.error = None;
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child("Create the file if it does not exist"),
                            ),
                    );
            }
            if matches!(field, Field::Password | Field::Url) {
                col = col.child(
                    div()
                        .pl(s(140.))
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            crate::ui::switch(("db-existing-secret", field as usize), existing, p)
                                .on_click(
                                    cx.listener(|t, _, w, cx| t.toggle_existing_secret(w, cx)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child("Advanced: use an existing secret variable"),
                        ),
                );
            }
            if field == Field::Name {
                col = col.child(row("Environments", self.env_chips(f, p, cx)));
                col = col.child(self.per_env_switch(f, p, cx));
            }
        }
        if per_env {
            col = col.child(self.env_table(f, p));
            if kind == "sqlite" {
                let on = f.create_file;
                col =
                    col.child(
                        div()
                            .pl(s(140.))
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(crate::ui::switch("db-create-file", on, p).on_click(
                                cx.listener(|t, _, _, cx| {
                                    if let Some(fi) = &mut t.form {
                                        fi.create_file = !fi.create_file;
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child("Create missing files"),
                            ),
                    );
            }
        }
        let note = match kind.as_str() {
            _ if per_env => {
                "Each setting becomes a {{variable}} saved in every environment's file; \
                 passwords go to the OS keychain per environment. The connection follows the \
                 environment picked in the title bar."
            }
            "sqlite" => {
                "The file opens read-only until you allow writes. A relative path is taken \
                 from the collection folder."
            }
            "dynamodb" => {
                "Credentials come from the AWS profile, or from AWS_ACCESS_KEY_ID / \
                 AWS_SECRET_ACCESS_KEY. Leave Endpoint empty for AWS itself."
            }
            _ if existing => {
                "The file stores only the variable name. Set its value as a secret variable of \
                 the environment (or RIGEL_SECRET_<NAME> in CI)."
            }
            _ => {
                "User names, passwords and URLs are saved in the OS keychain; \
                 databases/<name>.toml only names them, so it is safe to commit. Host and port \
                 may use {{variables}}."
            }
        };
        col = col.child(
            div()
                .pl(s(140.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(note),
        );
        let testing = self.testing || f.env_rows.iter().any(|r| r.testing);
        let test_btn = div()
            .id("db-form-test")
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(24.))
            .px(s(10.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .text_size(s(font::S))
            .tab_index(0)
            .when(!testing, |d| {
                d.cursor_pointer().hover(move |st| st.bg(p.c(p.raised)))
            })
            .when(testing, |d| d.opacity(0.8))
            .tooltip(crate::ui::tip(if per_env {
                "Connect and ping with each environment's values, without saving"
            } else {
                "Connect and ping without saving"
            }))
            .when(testing, |d| d.child(spinner(p.c(p.muted))))
            .child(match (testing, per_env) {
                (true, _) => "Testing…",
                (false, true) => "Test in every environment",
                (false, false) => "Test connection",
            })
            .on_click(cx.listener(|t, _, _, cx| t.form_test(cx)));
        col = col.child(
            div()
                .pl(s(140.))
                .pt(s(4.))
                .flex()
                .gap(s(8.))
                .child(
                    Self::btn(
                        "db-form-save",
                        "Save",
                        "Write databases/<name>.toml and connect",
                        true,
                        p,
                    )
                    .on_click(cx.listener(|t, _, _, cx| t.form_save(cx))),
                )
                .child(test_btn)
                .child(
                    Self::btn("db-form-cancel", "Cancel", "Discard", false, p).on_click(
                        cx.listener(|t, _, _, cx| {
                            t.mode = Mode::Main;
                            t.form = None;
                            t.status = None;
                            cx.notify();
                        }),
                    ),
                ),
        );
        // The content keeps its natural height and the outer box scrolls: in a short
        // pane (a database tab's top half) rows must scroll, never squash.
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(14.))
            .p(s(16.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(match &f.edit {
                                Some(e) => format!("Edit connection {}", e.name),
                                None => "New connection".to_owned(),
                            }),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(match &f.edit {
                                Some(e) => format!(
                                    "Changes databases/{}.toml. Credentials left empty keep their \
                                 saved values; renaming updates every request that uses it.",
                                    e.name
                                ),
                                None => "Saved as databases/<name>.toml in the collection. \
                                     Read-only until you allow writes."
                                    .to_owned(),
                            }),
                    ),
            )
            .when(f.edit.is_none(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .child(
                            Self::btn(
                                "db-copy-from",
                                "Copy from another collection…",
                                "Start from a connection of a recent collection (credentials \
                                 are never copied)",
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| t.open_copy_picker(cx))),
                        )
                        .children(f.copied_from.as_ref().map(|c| {
                            div()
                                .id("db-copied-from")
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(format!("Copied from {c}"))
                        })),
                )
                .children(self.copy_picker_el(p, cx))
            })
            .child(col);
        div()
            .id("db-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body)
            .into_any_element()
    }

    /// The "Different per environment" switch; disabled (with a reason) without environments.
    fn per_env_switch(&self, f: &FormInputs, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let none = f.envs.is_empty();
        let tip = if none {
            "Add an environment first".to_owned()
        } else {
            format!(
                "Use other host, database and password in each environment: {}",
                f.envs
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        div()
            .id("db-per-env-row")
            .pl(s(140.))
            .flex()
            .items_center()
            .gap(s(8.))
            .tooltip(crate::ui::tip(tip))
            .when(none, |d| d.opacity(0.5))
            .child(
                crate::ui::switch("db-per-env", f.per_env, p)
                    .when(none, |d| d.cursor_default())
                    .on_click(cx.listener(|t, _, w, cx| t.toggle_per_env(w, cx))),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Different per environment"),
            )
            .into_any_element()
    }

    /// One row per environment: its values, a production badge, and the last test result.
    fn env_table(&self, f: &FormInputs, p: Palette) -> AnyElement {
        let fields = model::env_fields(&f.kind, f.use_url && model::offers_url(&f.kind));
        let cell_w = |field: Field| match field {
            Field::Port => 80.0,
            Field::Database if f.kind == "redis" => 80.0,
            _ => 0.0,
        };
        let cell = |field: Field, d: gpui::Div| {
            let w = cell_w(field);
            // A wrapper, so a fixed width is not undone by the box's own flex basis.
            let wrap = div().flex().min_w_0().child(d);
            if w > 0.0 {
                wrap.w(s(w)).flex_none()
            } else {
                wrap.flex_1()
            }
        };
        let mut header = div().flex().items_center().gap(s(6.)).h(s(22.)).child(
            div()
                .w(s(150.))
                .flex_none()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child("ENVIRONMENT"),
        );
        for &field in &fields {
            header = header.child(cell(
                field,
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(model::field_label(&f.kind, field, false).to_uppercase()),
            ));
        }
        let mut table = div()
            .id("db-env-table")
            .flex()
            .flex_col()
            .gap(s(4.))
            .p(s(10.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .child(header);
        for row in &f.env_rows {
            let mut line = div().flex().items_center().gap(s(6.)).child(
                div()
                    .w(s(150.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .overflow_hidden()
                    .child(
                        div()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(row.env.clone()),
                    )
                    .when(row.production, |d| d.child(pill("PROD", p.c(p.err)))),
            );
            for &field in &fields {
                if let Some(input) = row.inputs.get(&field) {
                    line = line.child(cell(
                        field,
                        crate::ui::field_box(p)
                            .h(s(28.))
                            .px(s(6.))
                            .text_size(s(font::S))
                            .child(Input::new(input).appearance(false).bordered(false)),
                    ));
                }
            }
            table = table.child(line);
            let result: Option<AnyElement> = if row.testing {
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .child(spinner(p.c(p.muted)))
                        .child("Testing…")
                        .text_color(p.c(p.muted))
                        .into_any_element(),
                )
            } else {
                row.test.as_ref().map(|r| match r {
                    Ok(m) => div()
                        .text_color(p.c(p.ok))
                        .child(format!("✓ {m}"))
                        .into_any_element(),
                    Err(e) => div()
                        .text_color(p.c(p.err))
                        .child(format!("✗ {e}"))
                        .into_any_element(),
                })
            };
            if let Some(r) = result {
                table = table.child(div().pl(s(156.)).text_size(s(font::S)).child(r));
            }
        }
        if let Some(e) = f
            .error
            .as_ref()
            .filter(|e| e.field.is_some_and(|x| x != Field::Name))
        {
            table = table.child(
                div()
                    .id("db-field-error")
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.msg.clone()),
            );
        }
        table.into_any_element()
    }

    fn confirm_overlay(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Mode::Confirm { stmts, reason } = &self.mode else {
            return None;
        };
        let name = self.active.clone().unwrap_or_default();
        let ok = model::confirm_matches(&self.typed, &name);
        let preview: String = stmts.join(";\n").chars().take(400).collect();
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.c(p.bg).opacity(0.8))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(10.))
                        .w(px(520.))
                        .p(s(18.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.err))
                        .child(
                            div()
                                .text_size(s(font::L))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(p.err))
                                .child("Write to a production database"),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(format!("{reason}. This changes real data on {name}.")),
                        )
                        .child(
                            div()
                                .p(s(8.))
                                .rounded(s(radius::S))
                                .bg(p.c(p.bg))
                                .text_size(s(font::S))
                                .font_family(font::MONO)
                                .child(preview),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .child(format!("Type {name} to confirm")),
                        )
                        .child(
                            div()
                                .debug_selector(|| "db-confirm-input".into())
                                .rounded(s(radius::S))
                                .border_1()
                                .border_color(p.c(p.border))
                                .px(s(6.))
                                .child(Input::new(&self.confirm).appearance(false).bordered(false)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(s(8.))
                                .child(
                                    Self::btn(
                                        "db-confirm-run",
                                        "Run write",
                                        "Send the statement",
                                        ok,
                                        p,
                                    )
                                    .when(!ok, |d| d.opacity(0.45))
                                    .on_click(cx.listener(|t, _, _, cx| t.confirm_run(cx))),
                                )
                                .child(
                                    Self::btn(
                                        "db-confirm-cancel",
                                        "Cancel",
                                        "Do not run",
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |t, _, _, cx| {
                                            t.mode = Mode::Main;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// Screenshot-only (`--demo`): a second throwaway collection with connections, for the
/// "Copy from another collection…" picker.
fn demo_other_collection(demo_root: &std::path::Path) -> std::path::PathBuf {
    let dir = demo_root.with_file_name(format!(
        "{}-shop",
        demo_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let _ = std::fs::create_dir_all(dir.join("environments"));
    let _ = std::fs::write(dir.join("rigel.toml"), "name = \"Shop API\"\nformat = 1\n");
    let _ = std::fs::write(
        dir.join("environments/local.toml"),
        "name = \"local\"\n\n[[variables]]\nkey = \"orders_db_host\"\nvalue = \"127.0.0.1\"\n",
    );
    for (name, text) in [
        (
            "orders",
            "kind = \"postgres\"\nhost = \"{{orders_db_host}}\"\nport = 5432\n\
             database = \"shop\"\nuser_var = \"DB_ORDERS_USER\"\n\
             password_var = \"DB_ORDERS_PASSWORD\"\nenvironments = [\"local\"]\n",
        ),
        (
            "analytics",
            "kind = \"mysql\"\nhost = \"analytics.internal\"\nport = 3306\n",
        ),
        (
            "cache",
            "kind = \"redis\"\nhost = \"localhost\"\nport = 6379\n",
        ),
    ] {
        let _ = rigel_db::save_connection(
            &dir,
            name,
            &ConnectionConfig::from_toml(text)
                .unwrap_or_else(|_| ConnectionConfig::new("postgres")),
        );
    }
    dir
}

/// A turning "loading" icon.
fn spinner(color: gpui::Hsla) -> impl IntoElement {
    use gpui::AnimationExt as _;
    crate::ui::icon("loader-circle", 13.0, color).with_animation(
        "db-spin",
        gpui::Animation::new(std::time::Duration::from_millis(900)).repeat(),
        |svg, delta| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta))),
    )
}

fn kinds_ix(k: &str) -> usize {
    model::KINDS
        .iter()
        .position(|(x, _, _)| *x == k)
        .unwrap_or(0)
}

impl Render for DatabaseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.demo_tick(window, cx);
        self.apply_pending_file(window, cx);
        self.apply_pending_sign_in(window, cx);
        if std::mem::take(&mut self.focus_editor) {
            self.editor.read(cx).focus(window);
        }
        let p = pal(cx);
        let right: AnyElement = match self.mode {
            Mode::NewConn => self.form_panel(p, cx),
            Mode::History => self.history_panel(p, cx),
            _ => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .children(self.trust_callout(p, cx))
                .children(self.sign_in_panel(p, cx))
                .child(self.editor_pane(p, cx))
                .child(self.grid_view(p, cx))
                .into_any_element(),
        };
        let footer = (!matches!(self.mode, Mode::NewConn)).then(|| self.footer(p, cx));
        let status_only = matches!(self.mode, Mode::NewConn).then(|| self.form_status(p));
        div()
            .id("database-view")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .text_color(p.c(p.text))
            .capture_key_down(cx.listener(|t, ev: &gpui::KeyDownEvent, _, cx| {
                let k = &ev.keystroke;
                if k.key == "enter" && k.modifiers.secondary() {
                    t.run(k.modifiers.shift, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.top_bar(p, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.tree_view(p, cx))
                    .child(div().flex().flex_col().flex_1().min_w_0().child(right)),
            )
            .children(footer)
            .children(status_only)
            .children(self.confirm_overlay(p, cx))
            .children(self.dialog_el(p, cx))
            .children(self.conn_menu_el(p, cx))
    }
}

impl DatabaseView {
    /// The status line under the New connection form.
    fn form_status(&self, p: Palette) -> AnyElement {
        let (m, l) = self.status.clone().unwrap_or_else(|| {
            (
                "Fill in the connection, then Test connection or Save".into(),
                Level::Info,
            )
        });
        div()
            .id("db-form-status")
            .px(s(16.))
            .min_h(s(30.))
            .py(s(6.))
            .flex()
            .items_center()
            .gap(s(6.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .bg(match l {
                Level::Error => p.c(p.err).opacity(0.08),
                _ => p.c(p.chrome),
            })
            .text_size(s(font::S))
            .text_color(match l {
                Level::Error => p.c(p.err),
                Level::Ok => p.c(p.ok),
                Level::Info => p.c(p.muted),
            })
            .when(self.testing, |d| d.child(spinner(p.c(p.muted))))
            .child(div().flex_1().min_w_0().child(m))
            .into_any_element()
    }

    /// Screenshot runs only: `RIGEL_DB_DEMO=<results|confirm|refused|form|history>` drives the
    /// window into that state once the connections are listed (optional `RIGEL_DB_DEMO_SQL`).
    fn demo_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((scenario, step)) = self.demo.clone() else {
            return;
        };
        // Only in `--demo` (its throwaway collection): never against a real one.
        if !self
            .ctx
            .as_ref()
            .is_some_and(|c| conn::is_demo_root(&c.root))
        {
            return;
        }
        let form_kind = std::env::var("RIGEL_DB_DEMO_KIND").unwrap_or_else(|_| "postgres".into());
        match step {
            // Screenshot-only: connections tagged with other environments (envs-list), or
            // one whose credentials this computer has not stored yet (sign-in).
            0 if (scenario == "envs-list" || scenario == "sign-in") && self.loaded => {
                self.demo = Some((scenario.clone(), 1));
                let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
                    return;
                };
                let file = self
                    .conns
                    .first()
                    .and_then(|c| c.1.database.clone())
                    .unwrap_or_default();
                let lite = |envs: &[&str], creds: bool| {
                    let mut c = ConnectionConfig::new("sqlite");
                    c.database = Some(file.clone());
                    c.environments = envs.iter().map(|e| (*e).to_owned()).collect();
                    if creds {
                        c.user_var = Some("DB_ORDERS_USER".into());
                        c.password_var = Some("DB_ORDERS_PASSWORD".into());
                    }
                    c
                };
                let env = self.env_name().unwrap_or("local").to_owned();
                if scenario == "envs-list" {
                    let _ =
                        rigel_db::save_connection(&root, "orders", &lite(&[env.as_str()], false));
                    let _ = rigel_db::save_connection(
                        &root,
                        "orders-staging",
                        &lite(&["staging"], false),
                    );
                    let _ = rigel_db::save_connection(
                        &root,
                        "orders-prod",
                        &lite(&["production"], false),
                    );
                } else {
                    let _ = rigel_db::save_connection(&root, "orders", &lite(&[], true));
                    self.select_after_reload = Some("orders".into());
                }
                self.reload(cx);
            }
            1 if scenario == "sign-in" && self.active.as_deref() == Some("orders") => {
                self.demo = Some((scenario.clone(), 2));
                self.editor.update(cx, |e, cx| {
                    e.set_text("SELECT * FROM users ORDER BY id", cx)
                });
                self.run(true, cx);
            }
            0 if scenario.starts_with("form-envs") && !self.conns.is_empty() => {
                self.demo = Some((scenario.clone(), 1));
                // Screenshot-only: give the throwaway demo collection a production environment.
                if let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) {
                    let env = rigel_model::Environment {
                        name: "production".into(),
                        color: Some("red".into()),
                        variables: Vec::new(),
                    };
                    let _ = rigel_model::fs::save_environment(&root, &env);
                }
                let file = self
                    .conns
                    .first()
                    .and_then(|c| c.1.database.clone())
                    .unwrap_or_default();
                cx.defer_in(window, move |this, window, cx| {
                    this.open_form(window, cx);
                    this.set_form_kind(&form_kind, window, cx);
                    if let Some(f) = &this.form {
                        for (field, v) in [
                            (Field::Name, "orders"),
                            (Field::File, file.as_str()),
                            (Field::Database, "shop"),
                            (Field::User, "app"),
                        ] {
                            if let Some(i) = f.input(field) {
                                let v = v.to_owned();
                                i.update(cx, |i, cx| i.set_value(v, window, cx));
                            }
                        }
                    }
                });
            }
            1 if scenario.starts_with("form-envs")
                && self.form.as_ref().is_some_and(|f| f.envs.len() >= 3) =>
            {
                self.demo = Some((scenario.clone(), 2));
                cx.defer_in(window, move |this, window, cx| {
                    this.toggle_per_env(window, cx);
                    let set = |this: &Self,
                               env: &str,
                               f: Field,
                               v: &str,
                               w: &mut Window,
                               cx: &mut Context<Self>| {
                        if let Some(i) = this
                            .form
                            .as_ref()
                            .and_then(|fi| fi.env_rows.iter().find(|r| r.env == env))
                            .and_then(|r| r.inputs.get(&f))
                        {
                            let v = v.to_owned();
                            i.update(cx, |i, cx| i.set_value(v, w, cx));
                        }
                    };
                    set(
                        this,
                        "staging",
                        Field::Host,
                        "db.staging.internal",
                        window,
                        cx,
                    );
                    set(
                        this,
                        "production",
                        Field::Host,
                        "db.prod.internal",
                        window,
                        cx,
                    );
                    set(this, "production", Field::User, "app_ro", window, cx);
                    set(this, "staging", Field::File, "staging.sqlite", window, cx);
                    for env in ["local", "staging", "production"] {
                        set(this, env, Field::Password, "demo-password", window, cx);
                    }
                    if scenario == "form-envs-test" {
                        cx.defer_in(window, |this, _, cx| this.form_test(cx));
                    }
                });
            }
            0 if self.ctx.is_some()
                && scenario.starts_with("form")
                && scenario != "form-saved"
                && !scenario.starts_with("form-envs") =>
            {
                self.demo = Some((scenario.clone(), 1));
                // Outside render, the way a click opens it.
                cx.defer_in(window, move |this, window, cx| {
                    this.open_form(window, cx);
                    this.set_form_kind(&form_kind, window, cx);
                    if scenario == "form-error" {
                        if let Some(i) = this.form.as_ref().and_then(|f| f.input(Field::Name)) {
                            i.update(cx, |i, cx| i.set_value("orders db/2", window, cx));
                        }
                        // After the input's Change event, as when a user types then saves.
                        cx.defer_in(window, |this, _, cx| this.form_save(cx));
                    }
                });
            }
            0 if scenario == "form-saved" && !self.conns.is_empty() => {
                // Add a second connection to the demo SQLite file, then run its starter query.
                self.demo = Some((scenario.clone(), 1));
                let file = self.conns[0].1.database.clone().unwrap_or_default();
                cx.defer_in(window, move |this, window, cx| {
                    this.open_form(window, cx);
                    this.set_form_kind("sqlite", window, cx);
                    if let Some(f) = &this.form {
                        for (field, v) in [(Field::Name, "orders"), (Field::File, file.as_str())] {
                            if let Some(i) = f.input(field) {
                                let v = v.to_owned();
                                i.update(cx, |i, cx| i.set_value(v, window, cx));
                            }
                        }
                    }
                    this.form_save(cx);
                });
            }
            1 if scenario == "form-saved"
                && self.active.as_deref() == Some("orders")
                && self.sessions.get("orders").is_some_and(|s| s.db.is_some())
                && self.running.is_none() =>
            {
                self.demo = Some((scenario, 2));
                self.run(true, cx);
            }
            // Screenshot-only: Edit / Duplicate / Delete, the rename confirmation, the copy
            // picker and `{{` autocomplete in the form (nothing is saved).
            0 if !self.conns.is_empty()
                && matches!(
                    scenario.as_str(),
                    "conn-menu" | "edit" | "delete-ask" | "rename-ask" | "copy" | "autocomplete"
                ) =>
            {
                self.demo = Some((scenario.clone(), 1));
                let name = self.conns[0].0.clone();
                let root = self.ctx.as_ref().map(|c| c.root.clone());
                cx.defer_in(window, move |this, window, cx| match scenario.as_str() {
                    "conn-menu" => {
                        this.open_conn_menu(gpui::point(px(150.), px(150.)), &name, cx);
                    }
                    "edit" | "rename-ask" => this.open_edit(&name, window, cx),
                    "delete-ask" => this.ask_delete(&name, cx),
                    "copy" => {
                        if let Some(root) = root {
                            let other = demo_other_collection(&root);
                            copy::set_recent(cx, &[root, other]);
                        }
                        this.open_form(window, cx);
                        this.open_copy_picker(cx);
                    }
                    _ => {
                        this.open_form(window, cx);
                        if let Some(i) = this.form.as_ref().and_then(|f| f.input(Field::Host)) {
                            i.update(cx, |i, cx| {
                                i.set_value("", window, cx);
                                i.focus(window, cx);
                            });
                        }
                    }
                });
            }
            1 if scenario == "rename-ask"
                && self.form.as_ref().is_some_and(|f| f.edit.is_some()) =>
            {
                self.demo = Some((scenario.clone(), 2));
                cx.defer_in(window, |this, window, cx| {
                    if let Some(i) = this.form.as_ref().and_then(|f| f.input(Field::Name)) {
                        i.update(cx, |i, cx| i.set_value("orders-main", window, cx));
                    }
                    cx.defer_in(window, |this, _, cx| this.form_save(cx));
                });
            }
            0 if !self.conns.is_empty() && !scenario.starts_with("form") => {
                let name = self.conns[0].0.clone();
                self.demo = Some((scenario.clone(), 1));
                self.click_connection(&name, cx);
                let sql = std::env::var("RIGEL_DB_DEMO_SQL")
                    .unwrap_or_else(|_| "SELECT * FROM users ORDER BY id".to_owned());
                if let Some(s) = self.sessions.get_mut(&name)
                    && (scenario == "confirm" || scenario == "write")
                {
                    s.allow_writes = true;
                    s.mark_prod = scenario == "confirm";
                }
                self.editor.update(cx, |e, cx| e.set_text(&sql, cx));
                self.refresh_completions(cx);
                self.run(true, cx);
            }
            1 if scenario == "history" && self.running.is_none() && !self.grid.rows.is_empty() => {
                self.demo = Some((scenario, 2));
                self.mode = Mode::History;
                cx.notify();
            }
            _ => {}
        }
    }
}

impl DatabaseView {
    /// Build the sign-in prompt asked for by a connect (inputs need the window).
    fn apply_pending_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((conn, vars, then)) = self.pending_sign_in.take() else {
            return;
        };
        let cfg = self
            .conns
            .iter()
            .find(|(n, _)| *n == conn)
            .map(|(_, c)| c.clone());
        let fields = vars
            .into_iter()
            .map(|var| {
                let (label, masked) = match &cfg {
                    Some(c) if c.user_var.as_deref() == Some(var.as_str()) => ("User", false),
                    Some(c) if c.url_var.as_deref() == Some(var.as_str()) => {
                        ("Connection URL", true)
                    }
                    _ => ("Password", true),
                };
                let input = cx.new(|cx| InputState::new(window, cx).masked(masked));
                (var, label, input)
            })
            .collect::<Vec<_>>();
        if let Some((_, _, first)) = fields.first() {
            first.update(cx, |i, cx| i.focus(window, cx));
        }
        self.sign_in = Some(SignIn {
            conn,
            env: self.env_name().map(str::to_owned),
            fields,
            then,
        });
        cx.notify();
    }

    /// Save the typed credentials to the keychain (this collection, this environment) and
    /// connect.
    fn sign_in_save(&mut self, cx: &mut Context<Self>) {
        let Some(si) = &self.sign_in else {
            return;
        };
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let mut secrets = Vec::new();
        for (var, label, input) in &si.fields {
            let raw = input.read(cx).value().to_string();
            let v = if *label == "User" {
                raw.trim().to_owned()
            } else {
                raw
            };
            if v.is_empty() {
                self.set_status(format!("{label} is required"), Level::Error);
                cx.notify();
                return;
            }
            secrets.push((si.env.clone(), var.clone(), v));
        }
        let (name, then) = (si.conn.clone(), si.then.clone());
        let job = runtime().spawn_blocking(move || conn::store_secrets(&root, &secrets));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(())) => {
                        this.sign_in = None;
                        this.set_status(format!("Signed in to {name}. Connecting…"), Level::Ok);
                        this.connect(&name, then, cx);
                    }
                    Ok(Err(e)) => this.set_status(e, Level::Error),
                    Err(e) => this.set_status(e.to_string(), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "Sign in to <conn> (<env>)": one input per missing credential.
    fn sign_in_panel(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let si = self.sign_in.as_ref()?;
        let mut col = div()
            .id("db-sign-in")
            .flex()
            .flex_col()
            .gap(s(8.))
            .m(s(12.))
            .p(s(14.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.accent).opacity(0.6))
            .bg(p.c(p.panel))
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(model::sign_in_title(&si.conn, si.env.as_deref())),
            )
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "Your credentials are saved in this computer's keychain for this \
                         collection and environment. They are never written to the collection.",
            ));
        for (_, label, input) in &si.fields {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(
                        div()
                            .w(s(110.))
                            .flex_none()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(*label),
                    )
                    .child(
                        crate::ui::field_box(p)
                            .max_w(px(360.))
                            .child(Input::new(input).appearance(false).bordered(false)),
                    ),
            );
        }
        col = col.child(
            div()
                .pl(s(120.))
                .flex()
                .gap(s(8.))
                .child(
                    Self::btn(
                        "db-sign-in-save",
                        "Save and connect",
                        "Store in the keychain and connect",
                        true,
                        p,
                    )
                    .on_click(cx.listener(|t, _, _, cx| t.sign_in_save(cx))),
                )
                .child(
                    Self::btn("db-sign-in-cancel", "Cancel", "Do not connect", false, p).on_click(
                        cx.listener(|t, _, _, cx| {
                            t.sign_in = None;
                            t.status = None;
                            cx.notify();
                        }),
                    ),
                ),
        );
        Some(col.into_any_element())
    }

    /// "This collection isn't trusted" with the app's Trust button.
    fn trust_callout(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.ctx.is_none() || self.trusted() {
            return None;
        }
        Some(
            div()
                .id("db-untrusted")
                .flex()
                .items_center()
                .gap(s(10.))
                .m(s(12.))
                .p(s(12.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.warn).opacity(0.6))
                .bg(p.c(p.warn).opacity(0.08))
                .child(crate::ui::icon("shield-alert", 16.0, p.c(p.warn)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(s(font::S))
                        .child(conn::UNTRUSTED),
                )
                .child(
                    Self::btn(
                        "db-trust",
                        crate::trust::TRUST_BUTTON,
                        "Trust this collection: scripts run and databases connect",
                        true,
                        p,
                    )
                    .on_click(cx.listener(|t, _, _, cx| t.request_trust(cx))),
                )
                .into_any_element(),
        )
    }

    /// The form's "Environments" chips: All, or the environments the connection exists in.
    fn env_chips(&self, f: &FormInputs, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let chip = |id: (&'static str, usize), text: String, on: bool| {
            div()
                .id(id)
                .px(s(10.))
                .h(s(24.))
                .flex()
                .items_center()
                .gap(s(6.))
                .rounded(s(12.))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .tab_index(0)
                .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                .bg(if on {
                    p.c(p.accent).opacity(0.12)
                } else {
                    gpui::transparent_black()
                })
                .text_color(if on { p.c(p.accent) } else { p.c(p.muted) })
                .hover(move |st| st.border_color(p.c(p.accent)))
                .child(text)
        };
        let mut row = div().flex().flex_wrap().items_center().gap(s(4.)).child(
            chip(("db-env-chip", 0), "All".into(), f.environments.is_empty())
                .tooltip(crate::ui::tip("Offered in every environment"))
                .on_click(cx.listener(|t, _, _, cx| t.toggle_form_env(None, cx))),
        );
        for (i, e) in f.envs.iter().enumerate() {
            let on = f.environments.contains(&e.name);
            let name = e.name.clone();
            let mut c = chip(("db-env-chip", i + 1), e.name.clone(), on);
            if e.production {
                c = c.child(pill("PROD", p.c(p.err)));
            }
            row = row.child(
                c.on_click(cx.listener(move |t, _, _, cx| t.toggle_form_env(Some(&name), cx))),
            );
        }
        if f.envs.is_empty() {
            row = row.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("No environments yet: offered everywhere"),
            );
        }
        row.into_any_element()
    }

    /// Tag the connection with `env` (or, for `None`, offer it everywhere).
    fn toggle_form_env(&mut self, env: Option<&str>, cx: &mut Context<Self>) {
        let Some(fi) = &mut self.form else {
            return;
        };
        match env {
            None => fi.environments.clear(),
            Some(e) => {
                if let Some(i) = fi.environments.iter().position(|x| x == e) {
                    fi.environments.remove(i);
                } else {
                    fi.environments.push(e.to_owned());
                    // Keep the collection's order.
                    let order: Vec<&str> = fi.envs.iter().map(|x| x.name.as_str()).collect();
                    fi.environments
                        .sort_by_key(|x| order.iter().position(|o| o == x).unwrap_or(usize::MAX));
                }
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod e2e_hooks;
#[cfg(test)]
mod tests_edit;
#[cfg(test)]
mod tests_env;
#[cfg(test)]
mod tests_form;
#[cfg(test)]
mod tests_reuse;
#[cfg(test)]
mod tests_view;
