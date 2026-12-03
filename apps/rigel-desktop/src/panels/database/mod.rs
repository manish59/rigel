//! Database window: test databases from the app.
//!
//! A connection tree (from the collection's `databases/*.toml`) with a lazy
//! schema browser, a SQL editor with completion from the loaded schema, a
//! virtualized results grid, and the same safety rules as the CLI and
//! `pm.db`: read-only by default, a per-session "Allow writes" switch, a typed
//! confirmation for production writes. All I/O runs on the shared tokio
//! runtime; this file only draws and applies messages.

pub mod conn;
pub mod model;
mod tab;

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
    CompKind, Completion, Form, Grid, Guard, HistoryEntry, RowKind, SchemaState, TreeRow,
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

struct FormInputs {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    database: Entity<InputState>,
    user: Entity<InputState>,
    password_var: Entity<InputState>,
    url_var: Entity<InputState>,
    kind: String,
}

/// The Database window.
pub struct DatabaseView {
    ctx: Option<DbContext>,
    conns: Vec<(String, ConnectionConfig)>,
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
    confirm: Entity<InputState>,
    typed: String,
    demo: Option<(String, u8)>,
    /// Shown in an editor tab (the SQL belongs to the item, not the connection).
    hosted: bool,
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
        Self {
            ctx: None,
            conns: Vec::new(),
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
            confirm,
            typed: String::new(),
            demo: std::env::var("RIGEL_DB_DEMO").ok().map(|s| (s, 0)),
            hosted: false,
            _subs: vec![sub, sub2],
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
        let job = runtime().spawn_blocking(move || rigel_db::list_connections(&root));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(list)) => this.conns = list,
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
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_status(&mut self, text: impl Into<String>, level: Level) {
        self.status = Some((text.into(), level));
    }

    fn rebuild_tree(&mut self) {
        let conns: Vec<(String, String)> = self
            .conns
            .iter()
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
        let Some(ctx) = self.ctx.clone() else { return };
        let Some(config) = self
            .conns
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c.clone())
        else {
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
            let db = conn::open(&ctx, &config, aw, prod, confirmed).await?;
            let schema = db.schema().await;
            Ok::<_, rigel_db::DbError>((Arc::new(db), schema))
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
                match res {
                    Ok(Ok((db, schema))) => {
                        if let Some(s) = this.sessions.get_mut(&name) {
                            s.db = Some(db);
                        }
                        match schema {
                            Ok(info) => {
                                this.auto_expand(&name, &info);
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
                    Ok(Err(e)) => {
                        this.states
                            .insert(name.clone(), SchemaState::Failed(e.to_string()));
                        this.set_status(format!("Cannot connect: {e}"), Level::Error);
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
        let (Some(ctx), Some(name)) = (self.ctx.clone(), self.active.clone()) else {
            self.set_status("Select a connection first", Level::Info);
            return;
        };
        let Some(cfg) = self
            .conns
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.clone())
        else {
            return;
        };
        self.test_config(ctx, cfg, cx);
    }

    fn test_config(&mut self, ctx: DbContext, cfg: ConnectionConfig, cx: &mut Context<Self>) {
        self.set_status("Testing connection…", Level::Info);
        let job = runtime().spawn(async move { conn::test(&ctx, &cfg).await });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(ms)) => this.set_status(format!("Connection works ({ms} ms)"), Level::Ok),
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
        self.run_stmts(stmts, cx);
    }

    fn run_stmts(&mut self, stmts: Vec<String>, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        };
        if stmts.is_empty() {
            self.set_status("Nothing to run", Level::Info);
            cx.notify();
            return;
        }
        let kind = self.kind_of(&name);
        let confirmed = self
            .sessions
            .get(&name)
            .is_some_and(|s| s.confirmed.load(Ordering::SeqCst));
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
        if let Some(s) = self.sessions.get(&name) {
            s.confirmed.store(true, Ordering::SeqCst);
        }
        self.run_stmts(stmts, cx);
    }

    // ---- new connection form ------------------------------------------------------------------

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mk = |ph: &str, window: &mut Window, cx: &mut Context<Self>| {
            let ph = ph.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        self.form = Some(FormInputs {
            name: mk("my-database", window, cx),
            host: mk("localhost or {{db_host}}", window, cx),
            port: mk("5432", window, cx),
            database: mk("database name, or the file for SQLite", window, cx),
            user: mk("user (optional)", window, cx),
            password_var: mk("DB_PASSWORD (name of a secret variable)", window, cx),
            url_var: mk("DB_URL (optional, instead of host)", window, cx),
            kind: "postgres".into(),
        });
        self.mode = Mode::NewConn;
        cx.notify();
    }

    fn read_form(&self, cx: &Context<Self>) -> Option<Form> {
        let f = self.form.as_ref()?;
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        Some(Form {
            kind: f.kind.clone(),
            name: v(&f.name),
            host: v(&f.host),
            port: v(&f.port),
            database: v(&f.database),
            user: v(&f.user),
            password_var: v(&f.password_var),
            url_var: v(&f.url_var),
        })
    }

    fn form_test(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.read_form(cx) else {
            return;
        };
        match (model::build_config(&form), self.ctx.clone()) {
            (Ok((_, cfg)), Some(ctx)) => self.test_config(ctx, cfg, cx),
            (Err(e), _) => {
                self.set_status(e, Level::Error);
                cx.notify();
            }
            _ => {}
        }
    }

    fn form_save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.read_form(cx) else {
            return;
        };
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let (name, cfg) = match model::build_config(&form) {
            Ok(x) => x,
            Err(e) => {
                self.set_status(e, Level::Error);
                cx.notify();
                return;
            }
        };
        if self.conns.iter().any(|(n, _)| *n == name) {
            self.set_status(
                format!("A connection named {name} already exists"),
                Level::Error,
            );
            cx.notify();
            return;
        }
        let n2 = name.clone();
        let job = runtime().spawn_blocking(move || rigel_db::save_connection(&root, &n2, &cfg));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(_)) => {
                        this.mode = Mode::Main;
                        this.form = None;
                        this.set_status(format!("Saved databases/{name}.toml"), Level::Ok);
                        this.reload(cx);
                    }
                    Ok(Err(e)) => this.set_status(e.to_string(), Level::Error),
                    Err(e) => this.set_status(e.to_string(), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- rendering --------------------------------------------------------------------------------

    fn btn(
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
        div()
            .id(id)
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
                Self::btn("db-test", "Test", "Connect and ping", false, p)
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
        let mut row = div()
            .id(("db-tree-row", ix))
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
                Self::btn(
                    "db-run",
                    "Run",
                    "Run the selection, or the statement at the cursor (Cmd+Enter)",
                    true,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.run(false, cx))),
            )
            .child(
                Self::btn(
                    "db-run-all",
                    "Run all",
                    "Run every statement in order",
                    false,
                    p,
                )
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
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
            .child(chips)
            .into_any_element()
    }

    fn grid_view(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let g = &self.grid;
        if g.columns.is_empty() {
            let (t, sub) = match &self.status {
                Some((m, Level::Error)) => ("Query failed", m.as_str()),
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

    fn form_panel(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(f) = &self.form else {
            return div().into_any_element();
        };
        let field = |name: &str, input: &Entity<InputState>| {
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
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .rounded(s(radius::S))
                        .border_1()
                        .border_color(p.c(p.border))
                        .px(s(6.))
                        .child(Input::new(input).appearance(false).bordered(false)),
                )
        };
        let mut kinds = div().flex().flex_wrap().gap(s(4.));
        for (k, lbl, port) in model::KINDS {
            let on = f.kind == *k;
            let (k, port) = (*k, *port);
            kinds = kinds.child(
                div()
                    .id(("db-kind", kinds_ix(k)))
                    .px(s(10.))
                    .h(s(24.))
                    .flex()
                    .items_center()
                    .rounded(s(12.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .border_1()
                    .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                    .text_color(if on { p.c(p.accent) } else { p.c(p.muted) })
                    .on_click(cx.listener(move |t, _, w, cx| {
                        if let Some(fi) = &mut t.form {
                            fi.kind = k.to_owned();
                            let port_in = fi.port.clone();
                            let text = port.map(|p| p.to_string()).unwrap_or_default();
                            port_in.update(cx, |i, cx| i.set_value(text, w, cx));
                        }
                        cx.notify();
                    }))
                    .child(*lbl),
            );
        }
        let sqlite = f.kind == "sqlite";
        div()
            .id("db-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(s(10.))
            .p(s(16.))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("New connection"),
            )
            .child(kinds)
            .child(field("Name", &f.name))
            .when(!sqlite, |d| {
                d.child(field("Host", &f.host))
                    .child(field("Port", &f.port))
            })
            .child(field(
                if sqlite { "File path" } else { "Database" },
                &f.database,
            ))
            .when(!sqlite, |d| {
                d.child(field("User", &f.user))
                    .child(field("Password secret", &f.password_var))
                    .child(field("URL secret", &f.url_var))
            })
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .max_w(px(560.))
                    .child(
                        "Secrets are saved as references only. Put the value in a secret \
                         variable of the environment (or the keychain); the file stores just \
                         its name. Host and port may use {{variables}}.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    .child(
                        Self::btn(
                            "db-form-save",
                            "Save",
                            "Write databases/<name>.toml",
                            true,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.form_save(cx))),
                    )
                    .child(
                        Self::btn(
                            "db-form-test",
                            "Test connection",
                            "Connect without saving",
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.form_test(cx))),
                    )
                    .child(
                        Self::btn("db-form-cancel", "Cancel", "Discard", false, p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.mode = Mode::Main;
                                t.form = None;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .into_any_element()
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

fn kinds_ix(k: &str) -> usize {
    model::KINDS
        .iter()
        .position(|(x, _, _)| *x == k)
        .unwrap_or(0)
}

impl Render for DatabaseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.demo_tick(window, cx);
        let p = pal(cx);
        let right: AnyElement = match self.mode {
            Mode::NewConn => self.form_panel(p, cx),
            Mode::History => self.history_panel(p, cx),
            _ => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.editor_pane(p, cx))
                .child(self.grid_view(p, cx))
                .into_any_element(),
        };
        let footer = (!matches!(self.mode, Mode::NewConn)).then(|| self.footer(p, cx));
        let status_only = matches!(self.mode, Mode::NewConn).then(|| {
            let (m, l) = self.status.clone().unwrap_or_default_status();
            div()
                .px(s(16.))
                .h(s(30.))
                .flex()
                .items_center()
                .flex_none()
                .border_t_1()
                .border_color(p.c(p.border))
                .text_size(s(font::S))
                .text_color(match l {
                    Level::Error => p.c(p.err),
                    Level::Ok => p.c(p.ok),
                    Level::Info => p.c(p.muted),
                })
                .child(m)
        });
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
    }
}

impl DatabaseView {
    /// Screenshot runs only: `RIGEL_DB_DEMO=<results|confirm|refused|form|history>` drives the
    /// window into that state once the connections are listed (optional `RIGEL_DB_DEMO_SQL`).
    fn demo_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((scenario, step)) = self.demo.clone() else {
            return;
        };
        match step {
            0 if !self.conns.is_empty() => {
                let name = self.conns[0].0.clone();
                self.demo = Some((scenario.clone(), 1));
                if scenario == "form" {
                    self.open_form(window, cx);
                    return;
                }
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

trait DefaultStatus {
    fn unwrap_or_default_status(self) -> (String, Level);
}

impl DefaultStatus for Option<(String, Level)> {
    fn unwrap_or_default_status(self) -> (String, Level) {
        self.unwrap_or_else(|| (String::new(), Level::Info))
    }
}

#[cfg(test)]
mod e2e_hooks;
#[cfg(test)]
mod tests_view;
