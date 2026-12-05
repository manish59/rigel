//! Connections window: every saved connection of the open collection and the recent ones,
//! grouped by collection, with Test (connect, ping, close) per row and Test all.
//!
//! Listing and tests run on the shared runtime, never on the UI thread. At most
//! [`MAX_PARALLEL`] tests run at once; each is bounded by [`probe::TEST_TIMEOUT`]. The
//! window never asks for or stores credentials: a missing one says to open the collection.

pub mod list;
pub mod probe;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, EventEmitter, FontWeight, Window, div};
use rigel_script::{VarMap, VariableScopes};

use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button};
use list::{Folder, Group};
use probe::{Outcome, Target};

/// Tests running at once (Test all queues the rest).
pub const MAX_PARALLEL: usize = 4;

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
    Open(PathBuf),
}

/// The Connections window.
pub struct ConnWindow {
    here: Option<Here>,
    others: Vec<PathBuf>,
    globals: VarMap,
    loading: bool,
    groups: Vec<Group>,
    results: HashMap<(usize, usize), Outcome>,
    queue: VecDeque<(usize, usize)>,
    running: usize,
    /// Bumped by every reload: results of an older list are dropped.
    generation: u64,
}

impl EventEmitter<ConnWindowEvent> for ConnWindow {}

impl ConnWindow {
    /// An empty window.
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            here: None,
            others: Vec::new(),
            globals: VarMap::default(),
            loading: false,
            groups: Vec::new(),
            results: HashMap::new(),
            queue: VecDeque::new(),
            running: 0,
            generation: 0,
        }
    }

    /// Show the connections of `here` and `others` (re-read every time the window opens).
    pub fn open(
        &mut self,
        here: Option<Here>,
        others: Vec<PathBuf>,
        globals: VarMap,
        cx: &mut Context<Self>,
    ) {
        self.here = here;
        self.others = others;
        self.globals = globals;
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
        let current = self.here.as_ref().map(|h| (h.root.clone(), h.trusted));
        let others = self.others.clone();
        let job = runtime().spawn_blocking(move || {
            list::load(
                current.as_ref().map(|(r, t)| (r.as_path(), *t)),
                &others,
                &|root| {
                    crate::trust::WorkspaceTrust::open(root).level() == rigel_engine::Trust::Full
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let groups = job.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.loading = false;
                    this.groups = groups;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Test one row (queued behind running tests when [`MAX_PARALLEL`] are busy).
    pub fn test(&mut self, gi: usize, ri: usize, cx: &mut Context<Self>) {
        let Some(row) = self.groups.get(gi).and_then(|g| g.rows.get(ri)) else {
            return;
        };
        if matches!(self.results.get(&(gi, ri)), Some(Outcome::Running)) {
            return;
        }
        if let Some(p) = &row.problem {
            self.results.insert(
                (gi, ri),
                Outcome::Failed(format!("Cannot read the file: {p}")),
            );
            cx.notify();
            return;
        }
        self.results.insert((gi, ri), Outcome::Running);
        self.queue.push_back((gi, ri));
        self.pump(cx);
        cx.notify();
    }

    /// Test every row.
    pub fn test_all(&mut self, cx: &mut Context<Self>) {
        let all: Vec<(usize, usize)> = self
            .groups
            .iter()
            .enumerate()
            .flat_map(|(gi, g)| (0..g.rows.len()).map(move |ri| (gi, ri)))
            .collect();
        for (gi, ri) in all {
            self.test(gi, ri, cx);
        }
    }

    /// Any test is running or queued.
    pub fn busy(&self) -> bool {
        self.running > 0 || !self.queue.is_empty()
    }

    fn target(&self, gi: usize, ri: usize) -> Option<Target> {
        let g = self.groups.get(gi)?;
        let row = g.rows.get(ri)?;
        let active = if g.current {
            self.here.as_ref().and_then(|h| h.env.as_deref())
        } else {
            None
        };
        let env = list::test_env(&row.environments, active);
        // The app's own variables when the test uses the open collection's active environment.
        let scopes = self
            .here
            .as_ref()
            .filter(|h| g.current && h.env == env)
            .map(|h| h.scopes.clone());
        Some(Target {
            root: g.root.clone(),
            folder: row.folder,
            name: row.name.clone(),
            kind: row.kind.clone(),
            env,
            trusted: g.trusted,
            scopes,
            globals: self.globals.clone(),
        })
    }

    /// Start queued tests while fewer than [`MAX_PARALLEL`] run.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < MAX_PARALLEL {
            let Some((gi, ri)) = self.queue.pop_front() else {
                return;
            };
            let Some(t) = self.target(gi, ri) else {
                self.results.remove(&(gi, ri));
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
                    this.results.insert((gi, ri), out);
                    this.pump(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn summary(&self) -> String {
        let n: usize = self.groups.iter().map(|g| g.rows.len()).sum();
        let c = self.groups.iter().filter(|g| !g.rows.is_empty()).count();
        let ok = self
            .results
            .values()
            .filter(|o| matches!(o, Outcome::Ok(_)))
            .count();
        let bad = self
            .results
            .values()
            .filter(|o| matches!(o, Outcome::Failed(_)))
            .count();
        let mut t = format!(
            "{n} connection{} in {c} collection{}",
            if n == 1 { "" } else { "s" },
            if c == 1 { "" } else { "s" }
        );
        if ok + bad > 0 {
            t.push_str(&format!(" · {ok} connected, {bad} failed"));
        }
        t
    }

    fn group_el(&self, gi: usize, g: &Group, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut head = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(4.))
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(g.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(g.root.display().to_string()),
            );
        if g.current {
            head = head.child(badge("Open", p.c(p.accent)));
        }
        if !g.trusted {
            head = head.child(badge("Restricted", p.c(p.warn)));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel));
        if g.rows.is_empty() {
            card = card.child(
                div()
                    .p(s(10.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("No saved connections in this collection yet."),
            );
        }
        for (ri, row) in g.rows.iter().enumerate() {
            card = card.child(self.row_el(gi, ri, g, row, cx));
        }
        div().flex().flex_col().gap(s(6.)).child(head).child(card)
    }

    fn row_el(
        &self,
        gi: usize,
        ri: usize,
        g: &Group,
        row: &list::Row,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = pal(cx);
        let outcome = self.results.get(&(gi, ri));
        let running = matches!(outcome, Some(Outcome::Running));
        let active = if g.current {
            self.here.as_ref().and_then(|h| h.env.as_deref())
        } else {
            None
        };
        let env = list::test_env(&row.environments, active);
        let family = match row.folder {
            Folder::Databases => "Database",
            Folder::Service(rigel_model::connection::Family::Messaging) => "Messaging",
            Folder::Service(rigel_model::connection::Family::Storage) => "Storage",
            Folder::Service(rigel_model::connection::Family::Observability) => "Observability",
        };
        let (line, color) = match (outcome, &row.problem) {
            (Some(o), _) => (
                o.text(),
                match o {
                    Outcome::Ok(_) => p.ok,
                    Outcome::Failed(_) => p.err,
                    Outcome::SignIn(_) | Outcome::Restricted => p.warn,
                    _ => p.muted,
                },
            ),
            (None, Some(e)) => (format!("✗ Cannot read the file: {e}"), p.err),
            (None, None) if !list::testable(row.folder, &row.kind) => {
                (probe::NOT_AVAILABLE.to_owned(), p.faint)
            }
            (None, None) => (String::new(), p.muted),
        };
        let mut info = div()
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
            );
        if let Some(e) = &env {
            info = info.child(badge(e.clone(), p.c(p.violet)));
        }
        let can_test = row.problem.is_none() && list::testable(row.folder, &row.kind);
        let mut actions = div().flex().flex_none().items_center().gap(s(6.));
        if can_test {
            actions = actions.child(
                button(
                    ("conn-test", gi * 10_000 + ri),
                    if running { "Testing" } else { "Test" },
                    Some("plug"),
                    BtnKind::Secondary,
                    BtnSize::Sm,
                    running,
                    p,
                )
                .on_click(cx.listener(move |t, _, _, cx| t.test(gi, ri, cx))),
            );
        }
        if !g.current {
            let root = g.root.clone();
            actions = actions.child(
                button(
                    ("conn-open", gi * 10_000 + ri),
                    "Open collection",
                    Some("folder-open"),
                    BtnKind::Ghost,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ConnWindowEvent::Open(root.clone()));
                })),
            );
        }
        div()
            .flex()
            .items_center()
            .gap(s(12.))
            .px(s(10.))
            .py(s(7.))
            .when(ri > 0, |d| d.border_t_1().border_color(p.c(p.hairline)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(3.))
                    .child(info)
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
                    )
                    .when(!line.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(color))
                                .child(line),
                        )
                    }),
            )
            .child(actions)
    }
}

/// Read access for tests.
#[cfg(test)]
impl ConnWindow {
    /// The listed groups.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The summary line of the bar.
    pub fn e2e_summary(&self) -> String {
        self.summary()
    }

    /// Still reading the list.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// The result of row `ri` of group `gi`, if tested.
    pub fn outcome(&self, gi: usize, ri: usize) -> Option<&Outcome> {
        self.results.get(&(gi, ri))
    }

    /// Group and row index of connection `name` in the collection named `collection`.
    pub fn find(&self, collection: &str, name: &str) -> Option<(usize, usize)> {
        self.groups.iter().enumerate().find_map(|(gi, g)| {
            (g.name == collection)
                .then(|| g.rows.iter().position(|r| r.name == name))
                .flatten()
                .map(|ri| (gi, ri))
        })
    }
}

impl Render for ConnWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let any = self.groups.iter().any(|g| !g.rows.is_empty());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .px(s(14.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(if self.loading {
                        "Reading your collections…".to_owned()
                    } else {
                        self.summary()
                    }),
            )
            .child(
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
            .child(
                button(
                    "conn-test-all",
                    "Test all",
                    Some("play"),
                    BtnKind::Primary,
                    BtnSize::Sm,
                    self.busy(),
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.test_all(cx))),
            );
        let body = if !self.loading && !any {
            crate::ui::empty_state_i(
                "database",
                "No saved connections",
                "Connections you save in the Database window or a protocol tab, in this \
                 collection or a recent one, are listed here.",
                None,
                p,
            )
            .into_any_element()
        } else {
            let mut col = div().flex().flex_col().gap(s(16.)).p(s(14.)).child(
                div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                    "Test connects, pings and closes; nothing is read or written. \
                             Credentials come from your keychain for each collection and \
                             environment.",
                ),
            );
            for (gi, g) in self.groups.iter().enumerate() {
                col = col.child(self.group_el(gi, g, cx));
            }
            crate::ui::vscroll("conn-window-scroll", window, cx, col).into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .text_color(p.c(p.text))
            .child(bar)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
