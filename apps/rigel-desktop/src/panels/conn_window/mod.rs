//! Connections (ADR 0038): the one place to see, add, edit and test every connection of the
//! open project. They live in the left sidebar, grouped by what a test uses them for
//! (Databases, Messaging, Storage, Logs & traces, Browser). Each row shows whether its last
//! test passed; Test connects, pings and closes. New and Edit open a small dialog (the
//! kind picker, then the existing form of that kind). Databases open their own form in the
//! Database window.
//!
//! A connection belongs to the project and has one set of values; what differs per
//! environment is written as `{{variables}}` and resolved from the active environment.
//! Switching the environment tests every connection again.
//!
//! Listing and tests run on the shared runtime, never on the UI thread. At most
//! [`MAX_PARALLEL`] tests run at once; each is bounded by [`probe::TEST_TIMEOUT`]. The
//! sidebar never asks for or stores credentials: a missing one says to sign in from the
//! project.

mod compose;
mod edit;
pub mod groups;
pub mod list;
pub mod probe;
mod sidebar;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};

/// A connection: its folder and name (unique in the project).
type Key = (list::Folder, String);
use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, SharedString, Window, div};
use gpui_component::input::InputState;
use rigel_script::{VarMap, VariableScopes};

use crate::exec::runtime;
use crate::theme::{font, pal, s};
use edit::{FileEdit, Forms};
use groups::Group;
use list::Grid;
use probe::{Outcome, Target};

/// Tests running at once (Test all queues the rest).
pub const MAX_PARALLEL: usize = 4;

/// What the sidebar knows about the open project.
#[derive(Clone)]
pub struct Here {
    /// Collection root.
    pub root: PathBuf,
    /// Active environment.
    pub env: Option<String>,
    /// Variables of the active environment (as the app resolves them).
    pub scopes: VariableScopes,
    /// The collection is fully trusted.
    pub trusted: bool,
}

/// Asks the app to do something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnWindowEvent {
    /// Show (`true`) or close (`false`) the New / Edit connection dialog.
    Editor(bool),
    /// Open the Database window; `new`: on its New connection form, for that kind.
    Database {
        /// Open the New connection form on this kind.
        new: Option<&'static str>,
        /// Open this connection for editing.
        edit: Option<String>,
    },
}

/// The connections of the open project: the sidebar list, tests and the New / Edit dialog.
pub struct ConnWindow {
    here: Option<Here>,
    run_values: VarMap,
    loading: bool,
    grid: Grid,
    /// Results by connection (not by row: the list may be read again while a test runs).
    results: HashMap<Key, Outcome>,
    queue: VecDeque<Key>,
    running: usize,
    /// Running tests, so a reload can cancel them.
    tasks: HashMap<Key, tokio::task::AbortHandle>,
    /// The tests of the last automatic run are still going (environment switch).
    auto: bool,
    /// Bumped by every reload: results of an older list are dropped.
    generation: u64,
    /// Test every connection as soon as the list is read.
    test_after_load: bool,
    /// Groups folded shut in the sidebar.
    collapsed: HashSet<Group>,
    /// The collection has a `browser.toml`.
    browser: bool,
    /// The messaging, storage and logs & traces forms (the shared connection editor).
    forms: Forms,
    /// The raw file being edited (browser settings, or a storage / logs file).
    file: Option<FileEdit>,
    /// Text of the raw file.
    file_text: Entity<InputState>,
    /// Name of a new raw storage / logs file.
    file_name: Entity<InputState>,
    /// Bumped whenever the file editor is opened, closed or the project changes: a read or
    /// write that finishes under an older number is dropped.
    file_gen: u64,
    /// The Import from Docker Compose screen.
    compose: Option<compose::ComposeUi>,
    /// The New connection picker is shown.
    picking: bool,
    /// The picker's tab.
    pick_tab: Group,
    /// Status line (saved, deleted).
    note: Option<(bool, String)>,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<ConnWindowEvent> for ConnWindow {}

impl ConnWindow {
    /// An empty list.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (forms, mut subs) = Forms::new(window, cx);
        // A connection saved anywhere (the Database window, a tab): list again.
        subs.push(
            cx.observe_global::<crate::panels::database::ConnectionsChanged>(|this, cx| {
                if this.here.is_some() {
                    this.reload(cx);
                }
            }),
        );
        let file_text = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("The connection file")
        });
        let file_name = cx.new(|cx| InputState::new(window, cx).placeholder("orders-files"));
        Self {
            browser: false,
            forms,
            file: None,
            file_text,
            file_name,
            file_gen: 0,
            compose: None,
            picking: false,
            pick_tab: Group::Databases,
            note: None,
            _subs: subs,
            here: None,
            run_values: VarMap::default(),
            loading: false,
            grid: Grid::default(),
            results: HashMap::new(),
            queue: VecDeque::new(),
            running: 0,
            tasks: HashMap::new(),
            auto: false,
            generation: 0,
            test_after_load: false,
            collapsed: HashSet::new(),
        }
    }

    /// Point at the open project (`here`) and read its connections. With `test`, every
    /// connection is tested as soon as the list is read (the environment changed).
    pub fn open(
        &mut self,
        here: Option<Here>,
        run_values: VarMap,
        test: bool,
        cx: &mut Context<Self>,
    ) {
        let same_project = self
            .here
            .as_ref()
            .zip(here.as_ref())
            .is_some_and(|(a, b)| a.root == b.root);
        // Nothing of the previous project stays open (a raw file, a form, a note).
        if !same_project {
            self.reset_editing(cx);
            self.collapsed.clear();
        }
        // A refresh that is not itself a switch (trust) keeps a switch's tests pending.
        let test = test || (same_project && (self.test_after_load || (self.auto && self.busy())));
        self.forms.set_scope(here.as_ref(), cx);
        self.here = here;
        self.run_values = run_values;
        self.test_after_load = test;
        self.reload(cx);
    }

    /// Read the list again (off the UI thread); earlier results are cleared.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.results.clear();
        self.queue.clear();
        self.running = 0;
        self.auto = false;
        for (_, t) in self.tasks.drain() {
            t.abort();
        }
        let Some(h) = self.here.clone() else {
            self.loading = false;
            self.grid = Grid::default();
            self.browser = false;
            cx.notify();
            return;
        };
        let job = runtime().spawn_blocking(move || {
            let browser = crate::panels::coll_settings::integrations::list(&h.root)
                .iter()
                .any(|i| i.kind == rigel_integrations::config::FileKind::Browser);
            (list::load(&h.root, h.trusted, h.env.as_deref()), browser)
        });
        cx.spawn(async move |this, cx| {
            let (grid, browser) = job.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.loading = false;
                    this.grid = grid;
                    this.browser = browser;
                    if std::mem::take(&mut this.test_after_load) {
                        this.auto = true;
                        this.test_all(cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The key of row `ri`.
    fn key(&self, ri: usize) -> Option<Key> {
        self.grid.rows.get(ri).map(|r| (r.folder, r.name.clone()))
    }

    /// Whether row `ri` can be tested: readable file, offered in the active environment and
    /// a kind with a test. Never while the list is being read (the rows are the old ones).
    fn can_test(&self, ri: usize) -> bool {
        !self.loading
            && self.grid.rows.get(ri).is_some_and(|r| {
                r.problem.is_none() && r.offered && list::testable(r.folder, &r.kind)
            })
    }

    /// Test one connection (queued behind running tests when [`MAX_PARALLEL`] are busy).
    pub fn test(&mut self, ri: usize, cx: &mut Context<Self>) {
        let Some(key) = self.key(ri) else { return };
        if !self.can_test(ri) || matches!(self.results.get(&key), Some(Outcome::Running)) {
            return;
        }
        self.results.insert(key.clone(), Outcome::Running);
        self.queue.push_back(key);
        self.pump(cx);
        cx.notify();
    }

    /// Test every connection.
    pub fn test_all(&mut self, cx: &mut Context<Self>) {
        for ri in 0..self.grid.rows.len() {
            self.test(ri, cx);
        }
    }

    /// Test every connection of `group`.
    pub fn test_group(&mut self, group: Group, cx: &mut Context<Self>) {
        for ri in 0..self.grid.rows.len() {
            if Group::of(self.grid.rows[ri].folder) == group {
                self.test(ri, cx);
            }
        }
    }

    /// Any test is running or queued.
    pub fn busy(&self) -> bool {
        self.running > 0 || !self.queue.is_empty()
    }

    /// Any test of `group` is running or queued.
    pub fn group_busy(&self, group: Group) -> bool {
        self.grid.rows.iter().any(|r| {
            Group::of(r.folder) == group
                && matches!(
                    self.results.get(&(r.folder, r.name.clone())),
                    Some(Outcome::Running)
                )
        })
    }

    fn target(&self, key: &Key) -> Option<Target> {
        let row = self
            .grid
            .rows
            .iter()
            .find(|r| r.folder == key.0 && r.name == key.1)?;
        let here = self.here.as_ref()?;
        Some(Target {
            root: self.grid.root.clone(),
            folder: row.folder,
            name: row.name.clone(),
            kind: row.kind.clone(),
            env: here.env.clone(),
            trusted: self.grid.trusted,
            // Read fresh on the blocking pool: the environment may have been edited since the
            // list was read.
            scopes: None,
            run_values: self.run_values.clone(),
        })
    }

    /// Start queued tests while fewer than [`MAX_PARALLEL`] run.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < MAX_PARALLEL {
            let Some(key) = self.queue.pop_front() else {
                return;
            };
            let Some(t) = self.target(&key) else {
                self.results.remove(&key);
                continue;
            };
            self.running += 1;
            let generation = self.generation;
            let job = runtime().spawn(probe::run(t));
            self.tasks.insert(key.clone(), job.abort_handle());
            cx.spawn(async move |this, cx| {
                let out = job.await.unwrap_or_else(|e| Outcome::Failed(e.to_string()));
                this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.running = this.running.saturating_sub(1);
                    this.tasks.remove(&key);
                    this.results.insert(key, out);
                    if !this.busy() {
                        this.auto = false;
                    }
                    this.pump(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }
}

/// Read access for tests and the `--qa` driver.
impl ConnWindow {
    /// The list shown.
    #[cfg(test)]
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// Still reading the list.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// The result of row `ri`, if tested.
    pub fn outcome(&self, ri: usize) -> Option<&Outcome> {
        self.results.get(&self.key(ri)?)
    }

    /// Forget the project (it was closed): nothing is listed and every test stops.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.test_after_load = false;
        self.reset_editing(cx);
        self.forms.set_scope(None, cx);
        self.here = None;
        self.reload(cx);
    }

    /// Row index of connection `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.grid.rows.iter().position(|r| r.name == name)
    }

    /// Whether `group` is folded shut.
    pub fn is_collapsed(&self, group: Group) -> bool {
        self.collapsed.contains(&group)
    }
}

impl Render for ConnWindow {
    /// The New / Edit connection dialog.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let form = self.forms.open_form(cx);
        let content: gpui::AnyElement = if self.here.is_none() {
            crate::ui::empty_state(
                "Open a project first",
                "Connections belong to a project: open one to add and test its connections.",
                p,
            )
            .py(s(60.))
            .into_any_element()
        } else if let Some(f) = form {
            div().p(s(14.)).child(f).into_any_element()
        } else if let Some(f) = &self.file {
            self.file_el(f, cx).into_any_element()
        } else if self.compose.is_some() {
            self.compose_el(cx).into_any_element()
        } else {
            self.picker_el(cx).into_any_element()
        };
        let notes = div()
            .flex()
            .flex_col()
            .gap(s(4.))
            .px(s(14.))
            .when(self.forms.open_form(cx).is_none(), |d| {
                d.children(
                    [&self.forms.msg, &self.forms.storage, &self.forms.obs].map(|f| f.clone()),
                )
            })
            .children(self.note.clone().map(|(ok, n)| {
                crate::qa::idiv("conn-note")
                    .pt(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(if ok { p.muted } else { p.err }))
                    .child(SharedString::from(n))
            }));
        let col = div().flex().flex_col().child(notes).child(content);
        let body = crate::ui::vscroll("conn-window-scroll", window, cx, col).into_any_element();
        div()
            .flex()
            .flex_col()
            .size_full()
            .text_color(p.c(p.text))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
