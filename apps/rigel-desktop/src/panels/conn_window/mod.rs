//! Connections window (ADR 0027): the one place to see, add, edit and test every connection
//! of the open collection. Rows are grouped by what a test uses them for (Databases,
//! Messaging, Storage, Logs & traces, Browser); columns are its environments (the active one
//! first); each cell says whether the connection is set up there and has its own Test
//! (connect, ping, close). Test all fills the active environment's column; Test every
//! environment fills them all. New connection offers the kinds; each opens its existing
//! form (databases: the Database window's; the others: the shared connection editor, or the
//! browser settings file).
//!
//! Listing and tests run on the shared runtime, never on the UI thread. At most
//! [`MAX_PARALLEL`] tests run at once; each is bounded by [`probe::TEST_TIMEOUT`]. The
//! window never asks for or stores credentials: a missing one says to sign in from the
//! collection. Other collections are not listed (copy a connection from one with "Copy from
//! another collection…" in the New connection form).

mod edit;
pub mod groups;
pub mod list;
pub mod probe;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, FontWeight, SharedString, Window, div};
use gpui_component::input::InputState;
use rigel_model::connection::Availability;
use rigel_script::{VarMap, VariableScopes};

use crate::exec::runtime;
use crate::theme::{font, pal, s};
use crate::ui::{BtnKind, BtnSize, badge, button};
use edit::{FileEdit, Forms};
use groups::Group;
use list::{Folder, Grid};
use probe::{Outcome, Target};

/// Tests running at once (Test all queues the rest).
pub const MAX_PARALLEL: usize = 4;

/// Width of the connection column.
const NAME_W: f32 = 210.;

/// Shown in a cell whose connection has no values for that environment.
pub const NOT_SET_UP: &str = "— not set up";

/// What the window knows about the open collection.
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
    /// Open this collection (the ordinary open path, which handles unsaved drafts).
    #[expect(
        dead_code,
        reason = "the grid lists the open project only (ADR 0027); the app still handles it"
    )]
    Open(PathBuf),
    /// Open the Database window; `new`: on its New connection form.
    Database {
        /// Open the New connection form.
        new: bool,
        /// Open this connection for editing.
        edit: Option<String>,
    },
}

/// The Connections window.
pub struct ConnWindow {
    here: Option<Here>,
    run_values: VarMap,
    loading: bool,
    grid: Grid,
    /// Results by (row, column).
    results: HashMap<(usize, usize), Outcome>,
    queue: VecDeque<(usize, usize)>,
    running: usize,
    /// Bumped by every reload: results of an older list are dropped.
    generation: u64,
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
    /// The New connection kind picker is shown.
    picking: bool,
    /// The group whose example was just copied.
    copied: Option<Group>,
    /// Status line (saved, deleted).
    note: Option<(bool, String)>,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<ConnWindowEvent> for ConnWindow {}

impl ConnWindow {
    /// An empty window.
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
            picking: false,
            copied: None,
            note: None,
            _subs: subs,
            here: None,
            run_values: VarMap::default(),
            loading: false,
            grid: Grid::default(),
            results: HashMap::new(),
            queue: VecDeque::new(),
            running: 0,
            generation: 0,
        }
    }

    /// Show the connections of `here` (re-read every time the window opens). `_others`
    /// (recent collections) are no longer listed (ADR 0027).
    pub fn open(
        &mut self,
        here: Option<Here>,
        _others: Vec<PathBuf>,
        run_values: VarMap,
        cx: &mut Context<Self>,
    ) {
        // Nothing of the previous project stays open (a raw file, a form, a note).
        self.reset_editing(cx);
        self.forms.set_scope(here.as_ref(), cx);
        self.here = here;
        self.run_values = run_values;
        self.reload(cx);
    }

    /// Read the grid again (off the UI thread); earlier results are cleared.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.results.clear();
        self.queue.clear();
        self.running = 0;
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
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Whether cell (`ri`, `ci`) can be tested: readable file, testable kind, set up there.
    fn can_test(&self, ri: usize, ci: usize) -> bool {
        self.grid.rows.get(ri).is_some_and(|r| {
            r.problem.is_none()
                && list::testable(r.folder, &r.kind)
                && r.cells
                    .get(ci)
                    .is_some_and(|c| c.availability == Availability::Ready)
        })
    }

    /// Test one cell (queued behind running tests when [`MAX_PARALLEL`] are busy).
    pub fn test(&mut self, ri: usize, ci: usize, cx: &mut Context<Self>) {
        if !self.can_test(ri, ci) || matches!(self.results.get(&(ri, ci)), Some(Outcome::Running)) {
            return;
        }
        self.results.insert((ri, ci), Outcome::Running);
        self.queue.push_back((ri, ci));
        self.pump(cx);
        cx.notify();
    }

    /// Test every connection in the active environment's column.
    pub fn test_all(&mut self, cx: &mut Context<Self>) {
        for ri in 0..self.grid.rows.len() {
            self.test(ri, 0, cx);
        }
    }

    /// Test every cell.
    pub fn test_every_env(&mut self, cx: &mut Context<Self>) {
        for ci in 0..self.grid.envs.len() {
            for ri in 0..self.grid.rows.len() {
                self.test(ri, ci, cx);
            }
        }
    }

    /// Any test is running or queued.
    pub fn busy(&self) -> bool {
        self.running > 0 || !self.queue.is_empty()
    }

    fn target(&self, ri: usize, ci: usize) -> Option<Target> {
        let row = self.grid.rows.get(ri)?;
        let env = self.grid.envs.get(ci)?.name.clone();
        // The app's own variables when the test uses the active environment.
        let scopes = self
            .here
            .as_ref()
            .filter(|h| h.env == env)
            .map(|h| h.scopes.clone());
        Some(Target {
            root: self.grid.root.clone(),
            folder: row.folder,
            name: row.name.clone(),
            kind: row.kind.clone(),
            env,
            trusted: self.grid.trusted,
            scopes,
            run_values: self.run_values.clone(),
        })
    }

    /// Start queued tests while fewer than [`MAX_PARALLEL`] run.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < MAX_PARALLEL {
            let Some((ri, ci)) = self.queue.pop_front() else {
                return;
            };
            let Some(t) = self.target(ri, ci) else {
                self.results.remove(&(ri, ci));
                continue;
            };
            self.running += 1;
            let generation = self.generation;
            let job = runtime().spawn(probe::run(t));
            cx.spawn(async move |this, cx| {
                let out = job.await.unwrap_or_else(|e| Outcome::Failed(e.to_string()));
                this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.running = this.running.saturating_sub(1);
                    this.results.insert((ri, ci), out);
                    this.pump(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn summary(&self) -> String {
        let n = self.grid.rows.len();
        let e = self.grid.envs.iter().filter(|e| e.name.is_some()).count();
        let ok = self
            .results
            .values()
            .filter(|o| matches!(o, Outcome::Ok(_)))
            .count();
        let bad = self
            .results
            .values()
            .filter(|o| matches!(o, Outcome::Failed(_) | Outcome::SignIn(_)))
            .count();
        let mut t = format!(
            "{n} connection{} · {e} environment{}",
            if n == 1 { "" } else { "s" },
            if e == 1 { "" } else { "s" }
        );
        if ok + bad > 0 {
            t.push_str(&format!(" · {ok} connected, {bad} failed"));
        }
        t
    }

    /// The short text of a cell and its tooltip.
    fn cell_text(o: &Outcome) -> (String, String) {
        match o {
            Outcome::Running => ("Testing…".into(), String::new()),
            Outcome::Ok(m) => {
                let short = m
                    .strip_prefix("Connected in ")
                    .or_else(|| m.strip_prefix("Reached in "))
                    .unwrap_or(m);
                (format!("✓ {short}"), m.clone())
            }
            Outcome::Failed(e) => (format!("✗ {e}"), e.clone()),
            Outcome::SignIn(v) => (
                "🔒 Sign in".into(),
                format!("{} ({})", probe::SIGN_IN, v.join(", ")),
            ),
            Outcome::Restricted => ("Restricted".into(), probe::RESTRICTED.into()),
            Outcome::NotAvailable => ("—".into(), probe::NOT_AVAILABLE.into()),
        }
    }

    fn header_el(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut row = div()
            .flex()
            .items_end()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .w(s(NAME_W))
                    .flex_none()
                    .px(s(10.))
                    .py(s(6.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("CONNECTION"),
            );
        for (ci, e) in self.grid.envs.iter().enumerate() {
            let color = if e.production { p.err } else { p.text };
            let name = e
                .name
                .clone()
                .unwrap_or_else(|| "No environment".to_owned());
            row = row.child(
                crate::qa::idiv(SharedString::from(format!("conn-env-{ci}")))
                    .flex_1()
                    .min_w(s(130.))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .px(s(10.))
                    .py(s(6.))
                    .when(e.production, |d| d.bg(p.c(p.err).opacity(0.06)))
                    .when(e.production, |d| {
                        d.child(div().size(s(6.)).rounded_full().bg(p.c(p.err)))
                    })
                    .child(
                        div()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(color))
                            .child(name),
                    )
                    .when(ci == 0 && e.name.is_some(), |d| {
                        d.child(badge("Active", p.c(p.accent)))
                    })
                    .when(e.production, |d| {
                        d.child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.err))
                                .child("production"),
                        )
                    }),
            );
        }
        row
    }

    fn row_el(&self, ri: usize, first: bool, row: &list::Row, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let family = match row.folder {
            Folder::Databases => "Database",
            Folder::Service(rigel_model::connection::Family::Messaging) => "Messaging",
            Folder::Service(rigel_model::connection::Family::Storage) => "Storage",
            Folder::Service(rigel_model::connection::Family::Observability) => "Logs & traces",
        };
        let name_col = div()
            .w(s(NAME_W))
            .flex_none()
            .flex()
            .flex_col()
            .gap(s(3.))
            .px(s(10.))
            .py(s(7.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(row.name.clone()),
                    )
                    .child(badge(list::kind_label(&row.kind), p.c(p.info)))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(family),
                    )
                    .child(div().flex_1())
                    .children(self.edit_button(ri, row, cx)),
            )
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(p.c(p.muted))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(if row.endpoint.is_empty() {
                        "—".to_owned()
                    } else {
                        row.endpoint.clone()
                    }),
            );
        let mut line = div()
            .flex()
            .when(!first, |d| d.border_t_1().border_color(p.c(p.hairline)))
            .child(name_col);
        if let Some(e) = &row.problem {
            return line.child(
                div()
                    .flex_1()
                    .px(s(10.))
                    .py(s(7.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.err))
                    .child(format!("✗ Cannot read the file: {e}")),
            );
        }
        for (ci, cell) in row.cells.iter().enumerate() {
            let prod = self.grid.envs.get(ci).is_some_and(|e| e.production);
            line = line.child(self.cell_el(ri, ci, row, cell, prod, cx));
        }
        line
    }

    fn cell_el(
        &self,
        ri: usize,
        ci: usize,
        row: &list::Row,
        cell: &list::Cell,
        prod: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = pal(cx);
        let id = format!("conn-cell-{ri}-{ci}");
        let base = crate::qa::idiv(SharedString::from(id))
            .flex_1()
            .min_w(s(130.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(s(4.))
            .px(s(10.))
            .py(s(7.))
            .when(prod, |d| d.bg(p.c(p.err).opacity(0.04)));
        if cell.availability != Availability::Ready {
            let env = self
                .grid
                .envs
                .get(ci)
                .and_then(|e| e.name.clone())
                .unwrap_or_default();
            return base
                .tooltip(crate::ui::tip(format!(
                    "{} has no values for {env}: add them in its editor ({env} tab)",
                    row.name
                )))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(NOT_SET_UP),
                )
                .into_any_element();
        }
        if !list::testable(row.folder, &row.kind) {
            return base
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(probe::NOT_AVAILABLE),
                )
                .into_any_element();
        }
        let outcome = self.results.get(&(ri, ci));
        let running = matches!(outcome, Some(Outcome::Running));
        let (text, tip) = outcome.map(Self::cell_text).unwrap_or_default();
        let color = match outcome {
            Some(Outcome::Ok(_)) => p.ok,
            Some(Outcome::Failed(_)) => p.err,
            Some(Outcome::SignIn(_) | Outcome::Restricted) => p.warn,
            _ => p.muted,
        };
        base.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    button(
                        SharedString::from(format!("conn-test-{ri}-{ci}")),
                        if running { "Testing" } else { "Test" },
                        Some("plug"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        running,
                        p,
                    )
                    .on_click(cx.listener(move |t, _, _, cx| t.test(ri, ci, cx))),
                )
                .when(!text.is_empty() && !running, |d| {
                    d.child(
                        crate::qa::idiv(SharedString::from(format!("conn-result-{ri}-{ci}")))
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(s(font::XS))
                            .text_color(p.c(color))
                            .when(!tip.is_empty(), |d| d.tooltip(crate::ui::tip(tip)))
                            .child(text),
                    )
                }),
        )
        .when(!cell.endpoint.is_empty(), |d| {
            d.child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(cell.endpoint.clone()),
            )
        })
        .into_any_element()
    }
}

/// Read access for tests and the `--qa` driver.
impl ConnWindow {
    /// The grid shown.
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// The summary line of the bar.
    pub fn summary_text(&self) -> String {
        self.summary()
    }

    /// Still reading the grid.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// The result of cell (`ri`, `ci`), if tested.
    pub fn outcome(&self, ri: usize, ci: usize) -> Option<&Outcome> {
        self.results.get(&(ri, ci))
    }

    /// Row index of connection `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.grid.rows.iter().position(|r| r.name == name)
    }

    /// Column index of environment `env`.
    pub fn env_col(&self, env: &str) -> Option<usize> {
        self.grid
            .envs
            .iter()
            .position(|e| e.name.as_deref() == Some(env))
    }
}

impl Render for ConnWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let any = !self.grid.rows.is_empty();
        // Nothing saved: the kind picker is the whole page, so New connection, Refresh and
        // the test buttons have nothing to do.
        let picker_is_page = !self.loading && !any && !self.browser;
        // Header actions only once there is something to act on: never flashed while the
        // first read of the project is still running.
        let actions = any || self.browser;
        let active = self
            .grid
            .envs
            .first()
            .and_then(|e| e.name.clone())
            .unwrap_or_else(|| "the active environment".into());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .flex_wrap()
            .px(s(14.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w(s(120.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(if self.loading {
                        "Reading the project…".to_owned()
                    } else {
                        self.summary()
                    }),
            )
            .when(actions, |d| {
                d.child(
                    button(
                        "conn-new",
                        "New connection",
                        Some("plus"),
                        BtnKind::Primary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "Add a database, messaging, storage, logs & traces or browser connection",
                    ))
                    .on_click(cx.listener(|t, _, _, cx| t.show_picker(cx))),
                )
            })
            .when(actions, |d| {
                d.child(
                    button(
                        "conn-refresh",
                        "Refresh",
                        Some("refresh-cw"),
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|t, _, _, cx| t.reload(cx))),
                )
            })
            .when(any, |d| {
                d.child(
                    button(
                        "conn-test-every",
                        "Test every environment",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "Test each connection in every environment it is set up for",
                    ))
                    .on_click(cx.listener(|t, _, _, cx| t.test_every_env(cx))),
                )
            })
            .when(any, |d| {
                d.child(
                    button(
                        "conn-test-all",
                        "Test all",
                        Some("play"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        self.busy(),
                        p,
                    )
                    .tooltip(crate::ui::tip(format!("Test every connection in {active}")))
                    .on_click(cx.listener(|t, _, _, cx| t.test_all(cx))),
                )
            });
        // A form being filled, then a file being edited, then the kind picker (also when
        // there is nothing yet), else the grouped grid.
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
        } else if self.picking || picker_is_page {
            let cancel = self.picking && (any || self.browser);
            self.picker_el(cancel, cx).into_any_element()
        } else {
            let mut head = div().flex().items_center().gap(s(8.)).px(s(4.)).child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.grid.name.clone()),
            );
            if !self.grid.trusted {
                head = head.child(badge("Restricted", p.c(p.warn)));
            }
            div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .p(s(14.))
                .child(head)
                .child(div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                    "Test connects, pings and closes; nothing is read or written. \
                         Credentials come from your keychain for this project and each \
                         environment.",
                ))
                // Narrow window: the grid scrolls sideways instead of cutting columns off.
                .child(
                    div()
                        .id("conn-grid-x")
                        .min_w_0()
                        .overflow_x_scroll()
                        .child(self.groups_el(cx)),
                )
                .into_any_element()
        };
        // Saved / deleted notes of the forms (no form open) and of the file editor.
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
                    .child(n)
            }));
        let col = div().flex().flex_col().child(notes).child(content);
        let body = crate::ui::vscroll("conn-window-scroll", window, cx, col).into_any_element();
        div()
            .flex()
            .flex_col()
            .size_full()
            .text_color(p.c(p.text))
            .child(bar)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
