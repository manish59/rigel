//! The environment editor sheet (ADR 0030): one grid, a row per variable and a column per
//! environment. Keys are kept in step across environments (add, rename, delete apply to
//! all), empty values are red, Duplicate offers keys only / keys and values / empty.
//! Thin view over `grid.rs`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Stateful, Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::env::{CopyMode, RenamePlan};
use rigel_model::{Environment, Variable};

use super::bulk;
use super::color::{self, EnvColor};
use super::diff::{self, DiffKind};
use super::grid::{self, DuplicatePlan};
use super::ops;
use super::secrets::{self, SecretStore};
use super::usage::{self, Usage};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{label, pill};

/// Everything the editor starts from.
pub struct EnvSnapshot {
    /// Collection root.
    pub root: PathBuf,
    /// Environments.
    pub envs: Vec<Environment>,
    /// Chosen colors by environment name.
    pub colors: HashMap<String, EnvColor>,
    /// Active environment index.
    pub active: Option<usize>,
    /// The environments are a project's (the selection cannot be cleared).
    pub in_project: bool,
    /// Collection roots whose requests a key rename rewrites.
    pub collections: Vec<PathBuf>,
}

/// What a successful save hands back to the app.
pub struct Saved {
    /// Environments (secret values still filled in memory).
    pub envs: Vec<Environment>,
    /// Colors by environment name.
    pub colors: HashMap<String, EnvColor>,
    /// Active environment after renames and deletes.
    pub active: Option<usize>,
}

/// Events for the host.
pub enum EnvEvent {
    /// Saved to disk.
    Saved(Box<Saved>),
    /// Close the sheet.
    Close,
    /// Open a request (collection-relative path) in a tab.
    Open(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Grid,
    Bulk,
    Diff(usize),
}

struct Entry {
    env: Environment,
    /// Name and variables as loaded (None for a new environment).
    orig: Option<Environment>,
    /// For a *keys only* copy: the source, whose values show as hints.
    hints: Option<Environment>,
}

struct Cell {
    input: Entity<InputState>,
}

struct KeyRow {
    key: String,
    enabled: bool,
    /// `enabled` as loaded: only a change is written to every environment.
    loaded_enabled: bool,
    secret: bool,
    multi: bool,
    choices: Entity<InputState>,
    edit_choices: bool,
    cells: Vec<Cell>,
    _subs: Vec<Subscription>,
}

/// Parse the comma separated choices box.
fn parse_choices(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in text.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        if !out.iter().any(|o| o == c) {
            out.push(c.to_owned());
        }
    }
    out
}

/// The value after clicking `choice`: it replaces the value, or for a multi
/// variable toggles it in the comma separated selection (kept in choice order).
pub fn toggle_choice(value: &str, choice: &str, multi: bool, all: &[String]) -> String {
    if !multi {
        return choice.to_owned();
    }
    let mut picked: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    match picked.iter().position(|v| *v == choice) {
        Some(i) => {
            picked.remove(i);
        }
        None => picked.push(choice),
    }
    let mut ordered: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|c| picked.contains(c))
        .collect();
    ordered.extend(picked.iter().filter(|p| !all.iter().any(|c| c == **p)));
    ordered.join(",")
}

enum UsageState {
    Loading,
    Done(Vec<Usage>),
    Failed(String),
}

/// The Duplicate dialog.
struct DupDialog {
    source: usize,
    name: Entity<InputState>,
    mode: CopyMode,
    production: bool,
    /// The user changed the production tick (the name no longer drives it).
    touched: bool,
    _sub: Subscription,
}

/// A key rename waiting for its preview to be confirmed.
struct KeyRename {
    old: String,
    input: Entity<InputState>,
    /// The request files that change (`None` while scanning).
    plan: Option<Result<RenamePlan, String>>,
    _sub: Subscription,
}

/// The editor view.
pub struct EnvEditor {
    root: PathBuf,
    scope: String,
    store: Arc<dyn SecretStore>,
    entries: Vec<Entry>,
    deleted: Vec<Environment>,
    colors: HashMap<String, EnvColor>,
    active: Option<usize>,
    in_project: bool,
    collections: Vec<PathBuf>,
    /// Selected environment column (toolbar actions apply to it).
    sel: usize,
    mode: Mode,
    rows: Vec<KeyRow>,
    new_key: Entity<InputState>,
    bulk_input: Entity<InputState>,
    rename_input: Option<Entity<InputState>>,
    key_rename: Option<KeyRename>,
    /// Request rewrites to do when the environments are saved.
    pending_renames: Vec<RenamePlan>,
    dup: Option<DupDialog>,
    confirm_delete: bool,
    usages: Option<(String, UsageState)>,
    message: Option<(String, bool)>,
    dirty: bool,
    saving: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<EnvEvent> for EnvEditor {}

impl EnvEditor {
    /// Build from a snapshot; the active environment is pre-selected.
    pub fn new(snap: EnvSnapshot, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (store, scope) = secrets::store_for(&snap.root);
        let mut colors = snap.colors;
        let entries: Vec<Entry> = snap
            .envs
            .into_iter()
            .map(|mut e| {
                secrets::fill_secrets(&*store, &scope, Some(&e.name), &mut e.variables);
                // The colour saved in the file, unless one was chosen this session.
                if let Some(c) = e.color.as_deref().and_then(EnvColor::parse) {
                    colors.entry(e.name.clone()).or_insert(c);
                }
                Entry {
                    orig: Some(e.clone()),
                    env: e,
                    hints: None,
                }
            })
            .collect();
        let bulk_input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("name: value")
        });
        let sub = cx.subscribe(&bulk_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.dirty = true;
                cx.notify();
            }
        });
        let new_key = cx.new(|cx| InputState::new(window, cx).placeholder("new_variable"));
        let sub2 = cx.subscribe_in(
            &new_key,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.add_key(window, cx);
                }
            },
        );
        let sel = snap.active.unwrap_or(0);
        let mut this = Self {
            root: snap.root,
            scope,
            store,
            entries,
            deleted: Vec::new(),
            colors,
            active: snap.active,
            in_project: snap.in_project,
            collections: snap.collections,
            sel,
            mode: Mode::Grid,
            rows: Vec::new(),
            new_key,
            bulk_input,
            rename_input: None,
            key_rename: None,
            pending_renames: Vec::new(),
            dup: None,
            confirm_delete: false,
            usages: None,
            message: None,
            dirty: false,
            saving: false,
            _subs: vec![sub, sub2],
        };
        this.load_rows(window, cx);
        this
    }

    // ---- model access --------------------------------------------------------

    fn envs(&self) -> Vec<Environment> {
        self.entries.iter().map(|e| e.env.clone()).collect()
    }

    fn set_envs(&mut self, envs: Vec<Environment>) {
        for (e, new) in self.entries.iter_mut().zip(envs) {
            e.env = new;
        }
    }

    fn sel_name(&self) -> Option<&str> {
        self.entries.get(self.sel).map(|e| e.env.name.as_str())
    }

    /// Pull the visible editor (grid or bulk text) into the model.
    fn collect(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Grid => {
                for (ri, row) in self.rows.iter().enumerate() {
                    let choices = parse_choices(&row.choices.read(cx).value());
                    for (ei, cell) in row.cells.iter().enumerate() {
                        let Some(entry) = self.entries.get_mut(ei) else {
                            continue;
                        };
                        let value = cell.input.read(cx).value().to_string();
                        let vars = &mut entry.env.variables;
                        match vars.iter_mut().find(|v| v.key == row.key) {
                            Some(v) => {
                                v.value = value;
                                v.secret = row.secret;
                                v.multi = row.multi;
                                v.choices = choices.clone();
                                if row.enabled != row.loaded_enabled {
                                    v.enabled = row.enabled;
                                }
                            }
                            None => {
                                // A key this environment lacks: added when given a value.
                                if value.is_empty() {
                                    continue;
                                }
                                let at = ri.min(vars.len());
                                vars.insert(
                                    at,
                                    Variable {
                                        key: row.key.clone(),
                                        value,
                                        secret: row.secret,
                                        enabled: row.enabled,
                                        choices: choices.clone(),
                                        multi: row.multi,
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                    }
                }
            }
            Mode::Bulk => {
                let Some(entry) = self.entries.get_mut(self.sel) else {
                    return;
                };
                let old = entry.env.variables.clone();
                let new = bulk::from_bulk(&self.bulk_input.read(cx).value(), &old);
                if new != old {
                    entry.env.variables = new;
                    // Keys typed here exist everywhere (empty in the others).
                    let mut envs = self.envs();
                    grid::sync_keys(&mut envs);
                    self.set_envs(envs);
                }
            }
            Mode::Diff(_) => {}
        }
    }

    fn load_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let envs = self.envs();
        let keys = grid::keys(&envs);
        self.rows = keys
            .iter()
            .map(|k| self.make_row(&envs, k, window, cx))
            .collect();
        cx.notify();
    }

    fn make_row(
        &self,
        envs: &[Environment],
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> KeyRow {
        let props = grid::key_props(envs, key);
        let mk = |inp: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe(inp, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.dirty = true;
                    cx.notify();
                }
            })
        };
        let mut subs = Vec::new();
        let cells: Vec<Cell> = self
            .entries
            .iter()
            .map(|entry| {
                let value = entry
                    .env
                    .variables
                    .iter()
                    .find(|v| v.key == key)
                    .map(|v| v.value.clone())
                    .unwrap_or_default();
                let hint = grid::hint(entry.hints.as_ref(), key);
                let secret = props.secret;
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(hint.unwrap_or_default())
                        .masked(secret)
                });
                input.update(cx, |s, cx| s.set_value(value, window, cx));
                crate::widgets::var_complete::attach_input(&input, window, cx);
                subs.push(mk(&input, cx));
                Cell { input }
            })
            .collect();
        let choices = cx.new(|cx| InputState::new(window, cx).placeholder("dev, staging, prod"));
        choices.update(cx, |s, cx| {
            s.set_value(props.choices.join(", "), window, cx)
        });
        subs.push(mk(&choices, cx));
        KeyRow {
            key: key.to_owned(),
            enabled: props.enabled,
            loaded_enabled: props.enabled,
            secret: props.secret,
            multi: props.multi,
            choices,
            edit_choices: false,
            cells,
            _subs: subs,
        }
    }

    /// Re-read the model into the grid after a structural change.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Grid;
        self.load_rows(window, cx);
    }

    // ---- keys ------------------------------------------------------------------

    fn add_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_key.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.collect(cx);
        let mut envs = self.envs();
        match grid::add_key(&mut envs, &name, false) {
            Ok(()) => {
                self.set_envs(envs);
                self.dirty = true;
                self.message = None;
                self.new_key
                    .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                self.refresh(window, cx);
                self.focus_cell(&name, window, cx);
            }
            Err(e) => {
                self.message = Some((e, true));
                cx.notify();
            }
        }
    }

    fn focus_cell(&self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let col = self.active.unwrap_or(self.sel);
        if let Some(cell) = self
            .rows
            .iter()
            .find(|r| r.key == key)
            .and_then(|r| r.cells.get(col).or(r.cells.first()))
        {
            cell.input.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    /// Add a variable named `name` to every environment (unless it exists) and focus its
    /// value in the active environment: the autocomplete's "Create variable" flow.
    pub fn add_named_row(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Grid {
            self.collect(cx);
            self.refresh(window, cx);
        }
        if !self.rows.iter().any(|r| r.key == name) {
            self.collect(cx);
            let mut envs = self.envs();
            if grid::add_key(&mut envs, name, false).is_ok() {
                self.set_envs(envs);
                self.dirty = true;
                self.refresh(window, cx);
            }
        }
        self.focus_cell(name, window, cx);
        cx.notify();
    }

    fn delete_key(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.rows.get(ix).map(|r| r.key.clone()) else {
            return;
        };
        self.collect(cx);
        let mut envs = self.envs();
        grid::delete_key(&mut envs, &key);
        self.set_envs(envs);
        self.dirty = true;
        self.refresh(window, cx);
    }

    fn toggle_secret(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.secret = !r.secret;
            let on = r.secret;
            for c in &r.cells {
                c.input.update(cx, |s, cx| s.set_masked(on, window, cx));
            }
            self.dirty = true;
            cx.notify();
        }
    }

    fn toggle_enabled(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.dirty = true;
            cx.notify();
        }
    }

    fn toggle_choices_editor(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.edit_choices = !r.edit_choices;
            cx.notify();
        }
    }

    fn toggle_multi(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.multi = !r.multi;
            self.dirty = true;
            cx.notify();
        }
    }

    /// Click on a choice chip: set (or toggle) the selected environment's value.
    fn pick_choice(
        &mut self,
        ix: usize,
        choice: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.rows.get(ix) else {
            return;
        };
        let Some(cell) = r.cells.get(self.sel) else {
            return;
        };
        let all = parse_choices(&r.choices.read(cx).value());
        let now = toggle_choice(&cell.input.read(cx).value(), choice, r.multi, &all);
        cell.input.update(cx, |s, cx| s.set_value(now, window, cx));
        self.dirty = true;
        cx.notify();
    }

    fn start_key_rename(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.rows.get(ix).map(|r| r.key.clone()) else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(old.clone(), window, cx);
            s.focus(window, cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.preview_key_rename(cx);
            }
        });
        self.key_rename = Some(KeyRename {
            old,
            input,
            plan: None,
            _sub: sub,
        });
        cx.notify();
    }

    /// Scan the project's requests for `{{old}}` (off the UI thread) to show what the
    /// rename rewrites before it happens.
    fn preview_key_rename(&mut self, cx: &mut Context<Self>) {
        let Some(kr) = &mut self.key_rename else {
            return;
        };
        let new = kr.input.read(cx).value().trim().to_owned();
        let old = kr.old.clone();
        if new == old {
            self.key_rename = None;
            cx.notify();
            return;
        }
        if self.rows.iter().any(|r| r.key == new) {
            self.message = Some((format!("`{new}` already exists"), true));
            cx.notify();
            return;
        }
        kr.plan = None;
        let roots = self.collections.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime()
                .spawn_blocking(move || {
                    rigel_model::env::plan_request_rename(&roots, &old, &new)
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                if let Some(kr) = &mut this.key_rename {
                    kr.plan = Some(res);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn apply_key_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kr) = self.key_rename.take() else {
            return;
        };
        let Some(Ok(plan)) = kr.plan else {
            self.key_rename = Some(kr);
            return;
        };
        self.collect(cx);
        let mut envs = self.envs();
        match grid::rename_key(&mut envs, &plan.old, &plan.new) {
            Ok(()) => {
                self.set_envs(envs);
                if !plan.files.is_empty() {
                    self.pending_renames.push(plan);
                }
                self.dirty = true;
                self.message = None;
                self.refresh(window, cx);
            }
            Err(e) => {
                self.message = Some((e, true));
                cx.notify();
            }
        }
    }

    // ---- environments -------------------------------------------------------

    fn env_names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.env.name.as_str()).collect()
    }

    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Bulk {
            self.collect(cx);
            self.refresh(window, cx);
        }
        self.sel = ix;
        self.rename_input = None;
        self.confirm_delete = false;
        cx.notify();
    }

    fn new_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = ops::unique_name(&self.env_names(), "New environment");
        self.collect(cx);
        // Same keys as the others, empty.
        let mut env = Environment {
            name,
            ..Default::default()
        };
        let envs = self.envs();
        for k in grid::keys(&envs) {
            let props = grid::key_props(&envs, &k);
            env.variables.push(Variable {
                key: k,
                secret: props.secret,
                choices: props.choices,
                multi: props.multi,
                enabled: true,
                ..Default::default()
            });
        }
        self.entries.push(Entry {
            env,
            orig: None,
            hints: None,
        });
        self.dirty = true;
        self.sel = self.entries.len() - 1;
        if self.active.is_none() && self.in_project {
            self.active = Some(self.sel);
        }
        self.refresh(window, cx);
        self.start_rename(window, cx);
    }

    fn open_duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(src) = self.entries.get(self.sel) else {
            return;
        };
        let name = ops::unique_name(&self.env_names(), &format!("{} copy", src.env.name));
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(name.clone(), window, cx);
            s.focus(window, cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, inp, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change)
                && let Some(d) = &mut this.dup
                && !d.touched
            {
                d.production = grid::looks_production(&inp.read(cx).value());
                cx.notify();
            }
        });
        self.dup = Some(DupDialog {
            source: self.sel,
            name: input,
            mode: CopyMode::KeysOnly,
            production: grid::looks_production(&name),
            touched: false,
            _sub: sub,
        });
        cx.notify();
    }

    fn confirm_duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dup else { return };
        let plan = DuplicatePlan {
            source: d.source,
            name: d.name.read(cx).value().to_string(),
            mode: d.mode,
            production: d.production,
        };
        self.collect(cx);
        let mut envs = self.envs();
        match grid::duplicate(&mut envs, &plan) {
            Ok(ix) => {
                let copy = envs.swap_remove(ix);
                if plan.production {
                    self.colors.insert(copy.name.clone(), EnvColor::Red);
                }
                let hints = (plan.mode == CopyMode::KeysOnly)
                    .then(|| self.entries.get(plan.source).map(|e| e.env.clone()))
                    .flatten();
                self.entries.push(Entry {
                    env: copy,
                    orig: None,
                    hints,
                });
                self.dup = None;
                self.dirty = true;
                self.message = None;
                self.sel = self.entries.len() - 1;
                self.refresh(window, cx);
            }
            Err(e) => {
                self.message = Some((e, true));
                cx.notify();
            }
        }
    }

    fn delete_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let i = self.sel;
        if i >= self.entries.len() {
            return;
        }
        if self.in_project && self.entries.len() == 1 {
            self.message = Some(("A project always keeps one environment".into(), true));
            cx.notify();
            return;
        }
        if !self.confirm_delete {
            self.confirm_delete = true;
            cx.notify();
            return;
        }
        self.collect(cx);
        let gone = self.entries.remove(i);
        if let Some(o) = gone.orig {
            self.deleted.push(o);
        }
        self.colors.remove(&gone.env.name);
        self.active = match self.active {
            Some(a) if a == i => None,
            Some(a) if a > i => Some(a - 1),
            other => other,
        };
        if self.in_project && self.active.is_none() {
            let envs = self.envs();
            self.active = grid::pick_selected(&envs, None);
        }
        self.dirty = true;
        self.confirm_delete = false;
        self.sel = self.sel.min(self.entries.len().saturating_sub(1));
        self.refresh(window, cx);
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.sel_name().map(str::to_owned) else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.focus(window, cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_rename(cx);
            }
        });
        self._subs.push(sub);
        self.rename_input = Some(input);
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.rename_input.clone() else {
            return;
        };
        let i = self.sel;
        let Some(cur) = self.entries.get(i).map(|e| e.env.name.clone()) else {
            return;
        };
        let new = input.read(cx).value().to_string();
        let others: Vec<&str> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, e)| e.env.name.as_str())
            .collect();
        match ops::check_name(&others, None, &new) {
            Ok(n) => {
                if n != cur {
                    if let Some(c) = self.colors.remove(&cur) {
                        self.colors.insert(n.clone(), c);
                    }
                    self.entries[i].env.name = n;
                    self.dirty = true;
                }
                self.rename_input = None;
                self.message = None;
            }
            Err(e) => self.message = Some((e, true)),
        }
        cx.notify();
    }

    fn set_active(&mut self, cx: &mut Context<Self>) {
        let i = self.sel;
        self.active = if self.active == Some(i) && !self.in_project {
            None
        } else {
            Some(i)
        };
        self.dirty = true;
        cx.notify();
    }

    fn set_color(&mut self, c: Option<EnvColor>, cx: &mut Context<Self>) {
        let i = self.sel;
        let Some(entry) = self.entries.get_mut(i) else {
            return;
        };
        let name = entry.env.name.clone();
        match c {
            Some(c) => {
                self.colors.insert(name, c);
                entry.env.color = Some(c.name().to_owned());
            }
            None => {
                self.colors.remove(&name);
                entry.env.color = None;
            }
        }
        self.dirty = true;
        cx.notify();
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        if self.mode == Mode::Bulk {
            self.refresh(window, cx);
        } else if let Some(e) = self.entries.get(self.sel) {
            let text = bulk::to_bulk(&e.env.variables);
            self.bulk_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
            self.mode = Mode::Bulk;
        }
        cx.notify();
    }

    fn show_diff(&mut self, other: usize, cx: &mut Context<Self>) {
        self.collect(cx);
        self.mode = Mode::Diff(other);
        cx.notify();
    }

    fn find_usages(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(name) = self.rows.get(ix).map(|r| r.key.clone()) else {
            return;
        };
        self.usages = Some((name.clone(), UsageState::Loading));
        cx.notify();
        let root = self.root.clone();
        let n2 = name.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime()
                .spawn_blocking(move || {
                    rigel_model::fs::load_collection(&root)
                        .map(|c| usage::find_usages(&c, &n2))
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                if this.usages.as_ref().map(|u| u.0.as_str()) == Some(name.as_str()) {
                    this.usages = Some((
                        name,
                        match res {
                            Ok(u) => UsageState::Done(u),
                            Err(e) => UsageState::Failed(e),
                        },
                    ));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if self.rename_input.is_some() {
            self.commit_rename(cx);
            if self.rename_input.is_some() {
                return;
            }
        }
        self.collect(cx);
        self.saving = true;
        self.message = None;
        cx.notify();
        let root = self.root.clone();
        let scope = self.scope.clone();
        let store = self.store.clone();
        let entries: Vec<(Environment, Option<Environment>)> = self
            .entries
            .iter()
            .map(|e| (e.env.clone(), e.orig.clone()))
            .collect();
        let deleted = self.deleted.clone();
        let renames = std::mem::take(&mut self.pending_renames);
        let renames2 = renames.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime()
                .spawn_blocking(move || -> anyhow::Result<usize> {
                    let st: &dyn SecretStore = &*store;
                    for d in &deleted {
                        ops::delete_env(&root, st, &scope, d)?;
                    }
                    for (env, orig) in &entries {
                        match orig {
                            Some(o) if o.name != env.name => {
                                ops::rename_env(&root, st, &scope, &o.name, env)?
                            }
                            Some(o) => ops::save_env(&root, st, &scope, env, &o.variables)?,
                            None => ops::save_env(&root, st, &scope, env, &[])?,
                        }
                    }
                    let mut files = 0;
                    for plan in &renames2 {
                        files += plan.apply()?;
                    }
                    Ok(files)
                })
                .await
                .unwrap_or_else(|e| Err(e.into()));
            this.update(cx, |this, cx| {
                this.saving = false;
                match res {
                    Ok(files) => {
                        this.dirty = false;
                        this.deleted.clear();
                        for e in &mut this.entries {
                            e.orig = Some(e.env.clone());
                        }
                        this.message = Some((
                            if files > 0 {
                                format!(
                                    "Saved; {files} request file{} updated",
                                    if files == 1 { "" } else { "s" }
                                )
                            } else {
                                "Saved".into()
                            },
                            false,
                        ));
                        cx.emit(EnvEvent::Saved(Box::new(Saved {
                            envs: this.entries.iter().map(|e| e.env.clone()).collect(),
                            colors: this.colors.clone(),
                            active: this.active,
                        })));
                    }
                    Err(e) => {
                        // Not applied: try again on the next save.
                        this.pending_renames = renames;
                        this.message = Some((format!("Save failed: {e}"), true));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The red cells: values of enabled keys that an environment leaves empty.
    fn empty_cells(&self, cx: &gpui::App) -> usize {
        self.rows
            .iter()
            .filter(|r| r.enabled)
            .flat_map(|r| r.cells.iter())
            .filter(|c| c.input.read(cx).value().is_empty())
            .count()
    }

    /// Names, values and secret flags of the grid as edited (tests).
    #[cfg(test)]
    pub fn model(&mut self, cx: &mut Context<Self>) -> Vec<Environment> {
        self.collect(cx);
        self.envs()
    }
}

// ---- rendering ---------------------------------------------------------------

fn btn(
    id: impl Into<gpui::ElementId>,
    text: &str,
    primary: bool,
    p: Palette,
) -> Stateful<gpui::Div> {
    crate::qa::idiv(id)
        .flex()
        .flex_none()
        .items_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(if primary {
            p.c(p.accent)
        } else {
            p.c(p.border)
        })
        .text_size(s(font::S))
        .text_color(if primary {
            p.c(p.on_accent)
        } else {
            p.c(p.muted)
        })
        .when(primary, |d| d.bg(p.c(p.accent)))
        .cursor_pointer()
        .hover(move |h| {
            if primary {
                h.bg(p.c(p.accent_hi))
            } else {
                h.bg(p.c(p.raised)).text_color(p.c(p.text))
            }
        })
        .focus(move |st| st.border_color(p.c(p.text)))
        .tab_index(0)
        .child(text.to_owned())
}

/// Width of the variable-name column and of each environment column.
const KEY_W: f32 = 230.;
const COL_W: f32 = 200.;

fn input_box(input: &Entity<InputState>, p: Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .h(s(28.))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .font_family(font::MONO)
        .text_size(s(font::S + 0.5))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

impl EnvEditor {
    fn env_color(&self, i: usize, p: Palette) -> Option<gpui::Hsla> {
        let e = self.entries.get(i)?;
        color::effective(&e.env.name, self.colors.get(&e.env.name).copied()).map(|c| c.hsla(p))
    }

    fn toolbar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let title: AnyElement = match &self.rename_input {
            Some(inp) => input_box(inp, p)
                .w(s(220.))
                .border_color(p.c(p.accent))
                .into_any_element(),
            None => div()
                .text_size(s(font::L))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(self.sel_name().unwrap_or("No environment").to_owned())
                .into_any_element(),
        };
        let cur_color = self.sel_name().and_then(|n| self.colors.get(n).copied());
        let has_env = !self.entries.is_empty();
        let swatches = has_env.then(|| {
            div().flex().items_center().gap(s(5.)).children(
                EnvColor::ALL.into_iter().enumerate().map(|(i, c)| {
                    let on = cur_color == Some(c);
                    crate::qa::idiv(("env-color", i))
                        .size(s(14.))
                        .rounded_full()
                        .bg(c.hsla(p))
                        .cursor_pointer()
                        .border_2()
                        .border_color(if on { p.c(p.text) } else { p.c(p.chrome) })
                        .tooltip(crate::ui::tip(if c == EnvColor::Red {
                            "Red: production (confirms before Send)".to_owned()
                        } else {
                            format!("Color: {}", c.name())
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_color(if on { None } else { Some(c) }, cx)
                        }))
                }),
            )
        });
        let prod = self
            .sel_name()
            .is_some_and(|n| color::needs_confirm(n, self.colors.get(n).copied()));
        let is_active = self.active == Some(self.sel);
        div()
            .flex()
            .items_center()
            .gap(s(8.))
            .min_h(s(48.))
            .px(s(14.))
            .py(s(6.))
            .flex_wrap()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(title)
            .when(prod, |d| {
                d.child(pill("production: confirms before Send", p.c(p.err)))
            })
            .child(div().flex_1())
            .children(swatches)
            .when(has_env, |d| {
                d.when(!(is_active && self.in_project), |d| {
                    d.child(
                        btn(
                            "env-active",
                            if is_active { "Deactivate" } else { "Use" },
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.set_active(cx))),
                    )
                })
                .child(
                    btn("env-rename", "Rename", false, p)
                        .on_click(cx.listener(|this, _, w, cx| this.start_rename(w, cx))),
                )
                .child(
                    btn("env-dup", "Duplicate…", false, p)
                        .on_click(cx.listener(|this, _, w, cx| this.open_duplicate(w, cx))),
                )
                .child(
                    btn(
                        "env-del",
                        if self.confirm_delete {
                            "Confirm delete"
                        } else {
                            "Delete"
                        },
                        false,
                        p,
                    )
                    .when(self.confirm_delete, |d| {
                        d.border_color(p.c(p.err)).text_color(p.c(p.err))
                    })
                    .on_click(cx.listener(|this, _, w, cx| this.delete_env(w, cx))),
                )
                .child(
                    btn(
                        "env-bulk",
                        if self.mode == Mode::Bulk {
                            "Grid"
                        } else {
                            "Bulk edit"
                        },
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.toggle_bulk(w, cx))),
                )
                .when(self.entries.len() > 1, |d| {
                    let other = if self.sel == 0 { 1 } else { 0 };
                    d.child(match self.mode {
                        Mode::Diff(_) => btn("env-diff-off", "Back to grid", false, p)
                            .on_click(cx.listener(|this, _, w, cx| this.refresh(w, cx))),
                        _ => btn("env-diff", "Compare…", false, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.show_diff(other, cx))),
                    })
                })
            })
            .child(
                btn("env-new", "+ Environment", false, p)
                    .on_click(cx.listener(|this, _, w, cx| this.new_env(w, cx))),
            )
    }

    fn header_row(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = self.entries.iter().enumerate().map(|(i, e)| {
            let on = i == self.sel;
            let dot = self.env_color(i, p);
            let active = self.active == Some(i);
            crate::qa::idiv(("env-col", i))
                .flex()
                .items_center()
                .gap(s(6.))
                .w(s(COL_W))
                .flex_none()
                .h(s(30.))
                .px(s(8.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::S))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                .border_b_2()
                .border_color(if on { p.c(p.accent) } else { p.c(p.chrome) })
                .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .tooltip(crate::ui::tip(if active {
                    "Selected in the title bar".to_owned()
                } else {
                    format!("Select {} to rename, duplicate or colour it", e.env.name)
                }))
                .on_click(cx.listener(move |this, _, w, cx| this.select(i, w, cx)))
                .child(
                    div()
                        .size(s(8.))
                        .flex_none()
                        .rounded_full()
                        .when_some(dot, |d, c| d.bg(c)),
                )
                .child(div().truncate().child(e.env.name.clone()))
                .when(active, |d| {
                    d.child(crate::ui::icon("check", 12.0, p.c(p.accent)))
                })
        });
        div()
            .flex()
            .items_center()
            .gap(s(6.))
            .child(
                div()
                    .w(s(KEY_W))
                    .flex_none()
                    .pl(s(28.))
                    .child(label("Variable", p)),
            )
            .children(cols)
    }

    fn grid(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let header = self.header_row(p, cx).into_any_element();
        let rows: Vec<gpui::Div> = self.rows.iter().enumerate().map(|(i, r)| {
            let on = r.enabled;
            let secret = r.secret;
            let choices = parse_choices(&r.choices.read(cx).value());
            let has_choices = !choices.is_empty();
            let editing = r.edit_choices;
            let renaming = self.key_rename.as_ref().filter(|k| k.old == r.key);
            let key_cell: AnyElement = match renaming {
                Some(k) => input_box(&k.input, p)
                    .flex_1()
                    .border_color(p.c(p.accent))
                    .into_any_element(),
                None => crate::qa::idiv(("var-key", i))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(font::MONO)
                    .text_size(s(font::S + 0.5))
                    .text_color(p.c(p.tok_key))
                    .when(!on, |d| d.opacity(0.55))
                    .tooltip(crate::ui::tip("Double-click to rename everywhere"))
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, w, cx| {
                        if e.click_count() == 2 {
                            this.start_key_rename(i, w, cx);
                        }
                    }))
                    .child(r.key.clone())
                    .into_any_element(),
            };
            let cells = r.cells.iter().enumerate().map(|(ei, c)| {
                let empty = c.input.read(cx).value().is_empty();
                // Red when the variable is on and this environment gives it no value.
                let missing = empty && on;
                input_box(&c.input, p)
                    .w(s(COL_W))
                    .flex_none()
                    .when(missing, |d| {
                        d.border_color(p.c(p.err).opacity(0.75))
                            .bg(p.c(p.err).opacity(0.06))
                    })
                    .when(ei == self.sel, |d| d.when(!missing, |d| d.border_color(p.c(p.faint))))
                    .when(!on, |d| d.opacity(0.55))
            });
            let main = div()
                .flex()
                .items_center()
                .gap(s(6.))
                .h(s(34.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(4.))
                        .w(s(KEY_W))
                        .flex_none()
                        .child(
                            crate::qa::idiv(("var-on", i))
                                .size(s(16.))
                                .flex_none()
                                .rounded(s(4.))
                                .border_1()
                                .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                                .when(on, |d| d.bg(p.c(p.accent)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(s(10.))
                                .text_color(p.c(p.on_accent))
                                .tab_index(0)
                                .focus(move |st| st.border_color(p.c(p.text)))
                                .tooltip(crate::ui::tip("On in every environment"))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.toggle_enabled(i, cx)),
                                )
                                .child(if on { "✓" } else { "" }),
                        )
                        .child(key_cell)
                        .child(
                            crate::ui::icon_btn(
                                ("var-secret", i),
                                "@lock",
                                "Secret: masked, kept in the keychain, never written to a file",
                                p,
                            )
                            .when(secret, |d| d.text_color(p.c(p.warn)).border_color(p.c(p.warn)))
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.toggle_secret(i, w, cx)),
                            ),
                        ),
                )
                .children(cells)
                .child(
                    crate::ui::icon_btn(("var-rename", i), "@pencil", "Rename in every environment and request", p)
                        .on_click(cx.listener(move |this, _, w, cx| this.start_key_rename(i, w, cx))),
                )
                .child(
                    crate::ui::icon_btn(("var-choices", i), "@list-tree", "Allowed values", p)
                        .when(has_choices, |d| d.text_color(p.c(p.accent)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_choices_editor(i, cx)),
                        ),
                )
                .child(
                    crate::ui::icon_btn(("var-used", i), "@search", "Where it is used", p)
                        .on_click(cx.listener(move |this, _, _, cx| this.find_usages(i, cx))),
                )
                .child(
                    crate::ui::icon_btn(("var-del", i), "✕", "Delete from every environment", p)
                        .on_click(cx.listener(move |this, _, w, cx| this.delete_key(i, w, cx))),
                );
            let picked: Vec<String> = r
                .cells
                .get(self.sel)
                .map(|c| {
                    c.input
                        .read(cx)
                        .value()
                        .split(',')
                        .map(|v| v.trim().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            let chips: Vec<AnyElement> = choices
                .iter()
                .enumerate()
                .map(|(ci, c)| {
                    let sel = picked.iter().any(|v| v == c);
                    let value = c.clone();
                    crate::qa::idiv(("var-choice", i * 1000 + ci))
                        .h(s(22.))
                        .px(s(8.))
                        .flex()
                        .items_center()
                        .rounded(s(11.))
                        .border_1()
                        .border_color(if sel { p.c(p.accent) } else { p.c(p.border) })
                        .when(sel, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
                        .font_family(font::MONO)
                        .text_size(s(font::XS))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.pick_choice(i, &value, w, cx)
                        }))
                        .child(c.clone())
                        .into_any_element()
                })
                .collect();
            let multi = r.multi;
            div()
                .flex()
                .flex_col()
                .child(main)
                .when(editing, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .h(s(34.))
                            .pl(s(24.))
                            .child(input_box(&r.choices, p).w(s(KEY_W + COL_W)))
                            .child(
                                btn(("var-multi", i), "Multi", false, p)
                                    .when(multi, |d| {
                                        d.border_color(p.c(p.accent)).text_color(p.c(p.accent))
                                    })
                                    .tooltip(crate::ui::tip(
                                        "Select several values; running with a matrix runs once per value",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_multi(i, cx)
                                    })),
                            ),
                    )
                })
                .when(has_choices, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(s(6.))
                            .pl(s(24.))
                            .pb(s(4.))
                            .children(chips),
                    )
                })
        }).collect();
        let empty = self.rows.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(s(4.))
            .child(header)
            .child(crate::qa::idiv("var-rows").flex().flex_col().children(rows))
            .when(empty, |d| {
                d.child(
                    div()
                        .py(s(10.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("No variables yet. Add one: it is created in every environment."),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .pt(s(4.))
                    .child(input_box(&self.new_key, p).w(s(KEY_W)))
                    .child(
                        btn("var-add", "+ Add variable", false, p)
                            .on_click(cx.listener(|this, _, w, cx| this.add_key(w, cx))),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("Added to every environment, empty"),
                    ),
            )
            .into_any_element()
    }

    fn diff_view(&self, other: usize, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let me = self.sel;
        let (Some(a), Some(b)) = (self.entries.get(me), self.entries.get(other)) else {
            return div().into_any_element();
        };
        let rows = diff::diff_envs(&a.env.variables, &b.env.variables);
        let sum = diff::summarize(&rows);
        let chips = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != me)
            .map(|(i, e)| {
                btn(("diff-pick", i), &e.env.name, i == other, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_diff(i, cx)))
            });
        let line = |k: DiffKind| match k {
            DiffKind::Added => (p.ok, "+"),
            DiffKind::Removed => (p.err, "−"),
            DiffKind::Changed => (p.warn, "~"),
            DiffKind::Same => (p.faint, " "),
        };
        let body = rows.into_iter().map(|r| {
            let (c, mark) = line(r.kind);
            let dim = r.kind == DiffKind::Same;
            div()
                .flex()
                .gap(s(10.))
                .py(s(3.))
                .font_family(font::MONO)
                .text_size(s(font::S))
                .when(dim, |d| d.opacity(0.6))
                .child(div().w(s(14.)).text_color(p.c(c)).child(mark))
                .child(
                    div()
                        .w(s(160.))
                        .truncate()
                        .text_color(p.c(p.tok_key))
                        .child(r.key),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(r.left.unwrap_or_else(|| "—".into())),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(r.right.unwrap_or_else(|| "—".into())),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!("{} vs", a.env.name)),
                    )
                    .children(chips)
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!(
                                "{} added, {} removed, {} changed",
                                sum.added, sum.removed, sum.changed
                            )),
                    ),
            )
            .child(div().flex().children(body.collect::<Vec<_>>()).flex_col())
            .into_any_element()
    }

    fn usages_pane(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (name, st) = self.usages.as_ref()?;
        let body: AnyElement = match st {
            UsageState::Loading => div().child("Scanning collection…").into_any_element(),
            UsageState::Failed(e) => div()
                .text_color(p.c(p.err))
                .child(e.clone())
                .into_any_element(),
            UsageState::Done(u) if u.is_empty() => {
                div().child("Not used anywhere").into_any_element()
            }
            UsageState::Done(u) => div()
                .flex()
                .flex_col()
                .children(u.iter().enumerate().map(|(i, x)| {
                    let path = x.path.clone();
                    let open = x.is_request;
                    crate::qa::idiv(("usage", i))
                        .flex()
                        .gap(s(10.))
                        .h(s(24.))
                        .items_center()
                        .px(s(6.))
                        .rounded(s(4.))
                        .when(open, |d| {
                            d.cursor_pointer().hover(move |h| h.bg(p.c(p.raised)))
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if open {
                                cx.emit(EnvEvent::Open(path.clone()));
                            }
                        }))
                        .child(div().w(s(170.)).truncate().child(x.owner.clone()))
                        .child(
                            div()
                                .w(s(110.))
                                .text_color(p.c(p.faint))
                                .child(x.field.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .font_family(font::MONO)
                                .text_color(p.c(p.muted))
                                .child(x.snippet.clone()),
                        )
                }))
                .into_any_element(),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(4.))
                .max_h(s(180.))
                .p(s(12.))
                .border_t_1()
                .border_color(p.c(p.border))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(label(&format!("Used by {{{{{name}}}}}"), p))
                .child(
                    crate::qa::idiv("usage-list")
                        .overflow_y_scroll()
                        .min_h_0()
                        .child(body),
                )
                .into_any_element(),
        )
    }

    /// The rename preview: which request files change.
    fn rename_pane(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kr = self.key_rename.as_ref()?;
        let new = kr.input.read(cx).value().trim().to_owned();
        let (text, files, ready): (String, Vec<String>, bool) = match &kr.plan {
            None => (
                format!(
                    "Rename `{}` to `{new}`: press Enter to see which requests change.",
                    kr.old
                ),
                Vec::new(),
                false,
            ),
            Some(Err(e)) => (e.clone(), Vec::new(), false),
            Some(Ok(plan)) if plan.files.is_empty() => (
                format!(
                    "Rename `{}` to `{}` in every environment. No request uses it.",
                    plan.old, plan.new
                ),
                Vec::new(),
                true,
            ),
            Some(Ok(plan)) => (
                format!(
                    "Rename `{}` to `{}` in every environment and rewrite {} request file{} when you save:",
                    plan.old,
                    plan.new,
                    plan.files.len(),
                    if plan.files.len() == 1 { "" } else { "s" }
                ),
                plan.files
                    .iter()
                    .map(|f| {
                        self.collections
                            .iter()
                            .find_map(|r| f.strip_prefix(r.parent().unwrap_or(r)).ok())
                            .unwrap_or(f)
                            .display()
                            .to_string()
                    })
                    .collect(),
                true,
            ),
        };
        Some(
            crate::qa::idiv("key-rename")
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(12.))
                .border_t_1()
                .border_color(p.c(p.border))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(div().text_color(p.c(p.text)).child(text))
                .children(files.into_iter().take(12).map(|f| {
                    div()
                        .font_family(font::MONO)
                        .text_color(p.c(p.muted))
                        .child(f)
                }))
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(
                            btn("key-rename-cancel", "Cancel", false, p).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.key_rename = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(if ready {
                            btn("key-rename-ok", "Rename", true, p)
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.apply_key_rename(w, cx)),
                                )
                                .into_any_element()
                        } else {
                            btn("key-rename-preview", "Preview", false, p)
                                .on_click(cx.listener(|this, _, _, cx| this.preview_key_rename(cx)))
                                .into_any_element()
                        }),
                )
                .into_any_element(),
        )
    }

    /// The Duplicate dialog.
    fn dup_pane(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.dup.as_ref()?;
        let src = self
            .entries
            .get(d.source)
            .map(|e| e.env.name.clone())
            .unwrap_or_default();
        let mode = |id: &'static str, m: CopyMode, title: &'static str, note: &'static str| {
            let on = d.mode == m;
            crate::qa::idiv(id)
                .flex()
                .items_start()
                .gap(s(8.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                .cursor_pointer()
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(d) = &mut this.dup {
                        d.mode = m;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .size(s(12.))
                        .mt(s(2.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                        .when(on, |d| d.bg(p.c(p.accent))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_color(p.c(p.text)).child(title))
                        .child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.muted))
                                .child(note),
                        ),
                )
        };
        let prod = d.production;
        Some(
            crate::qa::idiv("env-dup-dialog")
                .flex()
                .flex_col()
                .gap(s(8.))
                .p(s(12.))
                .border_t_1()
                .border_color(p.c(p.border))
                .text_size(s(font::S))
                .child(
                    div()
                        .text_color(p.c(p.text))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(format!("Duplicate {src}")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(div().text_color(p.c(p.muted)).child("Name"))
                        .child(input_box(&d.name, p).w(s(240.))),
                )
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(mode(
                            "dup-keys",
                            CopyMode::KeysOnly,
                            "Keys only",
                            "Empty values; the source's show as grey hints, never sent",
                        ))
                        .child(mode(
                            "dup-values",
                            CopyMode::WithValues,
                            "Keys and values",
                            "Same values, except secrets",
                        ))
                        .child(mode("dup-empty", CopyMode::Empty, "Empty", "No variables")),
                )
                .child(
                    crate::qa::idiv("dup-prod")
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = &mut this.dup {
                                d.production = !d.production;
                                d.touched = true;
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .size(s(14.))
                                .rounded(s(3.))
                                .border_1()
                                .border_color(if prod { p.c(p.err) } else { p.c(p.faint) })
                                .when(prod, |d| d.bg(p.c(p.err)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(s(10.))
                                .text_color(p.c(p.on_accent))
                                .child(if prod { "✓" } else { "" }),
                        )
                        .child(
                            div()
                                .text_color(p.c(p.text))
                                .child("Production (red; asks before every Send)"),
                        ),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Secret values are never copied: the copy's secrets need a value."),
                )
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(btn("dup-cancel", "Cancel", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dup = None;
                                cx.notify();
                            },
                        )))
                        .child(
                            btn("dup-ok", "Duplicate", true, p).on_click(
                                cx.listener(|this, _, w, cx| this.confirm_duplicate(w, cx)),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for EnvEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let main: AnyElement = match self.mode {
            Mode::Grid => self.grid(p, cx),
            Mode::Bulk => div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(format!(
                    "{}: one `name: value` per line. New names are added to every environment.",
                    self.sel_name().unwrap_or_default()
                )))
                .child(
                    div()
                        .flex_1()
                        .min_h(s(240.))
                        .p(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .font_family(font::MONO)
                        .text_size(s(font::S + 0.5))
                        .child(
                            Input::new(&self.bulk_input)
                                .appearance(false)
                                .bordered(false),
                        ),
                )
                .into_any_element(),
            Mode::Diff(o) => self.diff_view(o, p, cx),
        };
        let msg = self.message.clone();
        let dirty = self.dirty;
        let missing = self.empty_cells(cx);
        let sheet = div()
            .flex()
            .flex_col()
            .w(s(1100.))
            .max_w(gpui::relative(0.95))
            .h(s(660.))
            .max_h(gpui::relative(0.92))
            .rounded(s(radius::L))
            .bg(p.c(p.chrome))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(40.))
                    .px(s(14.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Environments"),
                    )
                    .child(div().text_size(s(font::S)).text_color(p.c(p.faint)).child(
                        if self.in_project {
                            "Shared by every collection of the project"
                        } else {
                            "This collection's environments"
                        },
                    )),
            )
            .child(self.toolbar(p, cx))
            .child(
                crate::qa::idiv("env-main")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(s(14.))
                    .child(
                        crate::qa::idiv("env-grid-x")
                            .overflow_x_scroll()
                            .child(main),
                    ),
            )
            .children(self.dup_pane(p, cx))
            .children(self.rename_pane(p, cx))
            .children(self.usages_pane(p, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(44.))
                    .px(s(14.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::S))
                            .text_color(match &msg {
                                Some((_, true)) => p.c(p.err),
                                _ => p.c(p.muted),
                            })
                            .child(match (&msg, dirty) {
                                (Some((m, _)), _) => m.clone(),
                                (None, true) => "Unsaved changes".to_owned(),
                                (None, false) if missing > 0 => format!(
                                    "{missing} empty value{} (red)",
                                    if missing == 1 { "" } else { "s" }
                                ),
                                _ => String::new(),
                            }),
                    )
                    .child(
                        btn("env-close", "Close", false, p)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(EnvEvent::Close))),
                    )
                    .child(
                        btn(
                            "env-save",
                            if self.saving { "Saving…" } else { "Save" },
                            true,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            );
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
            .child(sheet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e2e_tests::{open_view, wait_until};
    use gpui::{TestAppContext, VisualTestContext};

    fn var(k: &str, v: &str, secret: bool) -> Variable {
        Variable {
            key: k.into(),
            value: v.into(),
            secret,
            enabled: true,
            ..Default::default()
        }
    }

    fn env(name: &str, vars: Vec<Variable>) -> Environment {
        Environment {
            name: name.into(),
            variables: vars,
            ..Default::default()
        }
    }

    /// A project with collection `api` whose request uses `{{user}}`; the editor over
    /// `envs`.
    fn editor(
        cx: &mut TestAppContext,
        envs: Vec<Environment>,
    ) -> (PathBuf, Entity<EnvEditor>, &mut VisualTestContext) {
        let d = tempfile::tempdir().unwrap().keep();
        rigel_model::project::create_project(&d, "P").unwrap();
        let coll = d.join("api");
        std::fs::create_dir_all(&coll).unwrap();
        std::fs::write(coll.join("rigel.toml"), "name = \"api\"\n").unwrap();
        std::fs::write(
            coll.join("me.req.toml"),
            "name = \"Me\"\nmethod = \"GET\"\nurl = \"http://x/{{user}}\"\n",
        )
        .unwrap();
        let c2 = coll.clone();
        let (ed, vcx) = open_view(cx, move |w, cx| {
            EnvEditor::new(
                EnvSnapshot {
                    root: c2.clone(),
                    envs,
                    colors: HashMap::new(),
                    active: Some(0),
                    in_project: true,
                    collections: vec![c2],
                },
                w,
                cx,
            )
        });
        (coll, ed, vcx)
    }

    fn duplicate(
        ed: &Entity<EnvEditor>,
        vcx: &mut VisualTestContext,
        source: usize,
        name: &str,
        mode: Option<CopyMode>,
    ) {
        let n = name.to_owned();
        vcx.update(|w, app| {
            ed.update(app, |e, cx| {
                e.sel = source;
                e.open_duplicate(w, cx);
                let d = e.dup.as_mut().unwrap();
                assert_eq!(d.mode, CopyMode::KeysOnly, "keys only is the default");
                if let Some(m) = mode {
                    d.mode = m;
                }
                let inp = d.name.clone();
                inp.update(cx, |s, cx| s.set_value(n, w, cx));
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, app| ed.update(app, |e, cx| e.confirm_duplicate(w, cx)));
        vcx.run_until_parked();
    }

    fn model(ed: &Entity<EnvEditor>, vcx: &mut VisualTestContext) -> Vec<Environment> {
        ed.update(vcx, |e, cx| e.model(cx))
    }

    fn value<'a>(envs: &'a [Environment], env: &str, key: &str) -> Option<&'a Variable> {
        envs.iter()
            .find(|e| e.name == env)?
            .variables
            .iter()
            .find(|v| v.key == key)
    }

    #[gpui::test]
    fn duplicate_keys_only_values_or_empty(cx: &mut TestAppContext) {
        let dev = env(
            "dev",
            vec![var("base", "http://dev", false), var("token", "s3", true)],
        );
        let (_c, ed, vcx) = editor(cx, vec![dev]);
        assert_eq!(ed.read_with(vcx, |e, cx| e.empty_cells(cx)), 0);

        // Keys only: same keys, empty values; the source's plain values are hints only.
        duplicate(&ed, vcx, 0, "staging", None);
        let envs = model(&ed, vcx);
        let base = value(&envs, "staging", "base").unwrap();
        assert_eq!(
            base.value, "",
            "a keys-only copy sends nothing of the source"
        );
        let token = value(&envs, "staging", "token").unwrap();
        assert!(token.secret && token.value.is_empty());
        ed.read_with(vcx, |e, _| {
            let hints = e.entries[1].hints.as_ref();
            assert_eq!(grid::hint(hints, "base").as_deref(), Some("http://dev"));
            assert_eq!(grid::hint(hints, "token"), None, "never a secret as a hint");
            assert!(!e.colors.contains_key("staging"));
        });
        // Both empty cells of the copy are red.
        assert_eq!(ed.read_with(vcx, |e, cx| e.empty_cells(cx)), 2);

        // Keys and values: plain values copied, secrets need a value.
        duplicate(&ed, vcx, 0, "qa", Some(CopyMode::WithValues));
        let envs = model(&ed, vcx);
        assert_eq!(value(&envs, "qa", "base").unwrap().value, "http://dev");
        let token = value(&envs, "qa", "token").unwrap();
        assert!(
            token.secret && token.value.is_empty(),
            "secret never copied"
        );

        // Empty: no variables.
        duplicate(&ed, vcx, 0, "scratch", Some(CopyMode::Empty));
        let envs = model(&ed, vcx);
        assert!(
            envs.iter()
                .find(|e| e.name == "scratch")
                .unwrap()
                .variables
                .is_empty()
        );

        // A production-like name ticks Production; a copy of production is not.
        duplicate(&ed, vcx, 0, "prod", None);
        ed.read_with(vcx, |e, _| {
            assert_eq!(e.colors.get("prod"), Some(&EnvColor::Red));
            assert_eq!(e.entries.last().unwrap().env.color.as_deref(), Some("red"));
        });
        let prod = ed.read_with(vcx, |e, _| e.entries.len() - 1);
        duplicate(&ed, vcx, prod, "sandbox", None);
        ed.read_with(vcx, |e, _| {
            assert!(!e.colors.contains_key("sandbox"));
            assert_eq!(
                e.entries.last().unwrap().env.color,
                None,
                "production not copied"
            );
        });
        // A taken name is refused, nothing added.
        let n = ed.read_with(vcx, |e, _| e.entries.len());
        duplicate(&ed, vcx, 0, "qa", None);
        ed.read_with(vcx, |e, _| {
            assert_eq!(e.entries.len(), n);
            assert!(e.message.as_ref().is_some_and(|(_, err)| *err));
        });
    }

    #[gpui::test]
    fn keys_are_added_renamed_and_deleted_everywhere(cx: &mut TestAppContext) {
        let envs = vec![
            env("local", vec![var("base", "http://l", false)]),
            env("staging", vec![var("base", "http://s", false)]),
        ];
        let (coll, ed, vcx) = editor(cx, envs);
        // Add: every environment gets the key, empty (red).
        let add = |ed: &Entity<EnvEditor>, vcx: &mut VisualTestContext| {
            vcx.update(|w, app| {
                ed.update(app, |e, cx| {
                    let inp = e.new_key.clone();
                    inp.update(cx, |s, cx| s.set_value("user", w, cx));
                    e.add_key(w, cx);
                })
            });
        };
        add(&ed, vcx);
        let envs = model(&ed, vcx);
        assert!(value(&envs, "local", "user").is_some());
        assert!(value(&envs, "staging", "user").is_some());
        assert_eq!(ed.read_with(vcx, |e, cx| e.empty_cells(cx)), 2);
        // Adding it again is refused.
        add(&ed, vcx);
        assert_eq!(ed.read_with(vcx, |e, _| e.rows.len()), 2);

        // Rename: a preview lists the request that uses it, then every environment and
        // the request change on save.
        let ix = ed.read_with(vcx, |e, _| {
            e.rows.iter().position(|r| r.key == "user").unwrap()
        });
        vcx.update(|w, app| {
            ed.update(app, |e, cx| {
                e.start_key_rename(ix, w, cx);
                let inp = e.key_rename.as_ref().unwrap().input.clone();
                inp.update(cx, |s, cx| s.set_value("login", w, cx));
                e.preview_key_rename(cx);
            })
        });
        wait_until(vcx, "the rename preview", |c| {
            ed.read_with(c, |e, _| {
                e.key_rename.as_ref().is_some_and(|k| k.plan.is_some())
            })
        });
        let files = ed.read_with(vcx, |e, _| match &e.key_rename.as_ref().unwrap().plan {
            Some(Ok(p)) => p.files.len(),
            _ => panic!("no plan"),
        });
        assert_eq!(files, 1, "the request using user");
        vcx.update(|w, app| ed.update(app, |e, cx| e.apply_key_rename(w, cx)));
        let envs = model(&ed, vcx);
        for n in ["local", "staging"] {
            assert!(value(&envs, n, "login").is_some() && value(&envs, n, "user").is_none());
        }
        ed.update(vcx, |e, cx| e.save(cx));
        wait_until(vcx, "the save", |c| {
            ed.read_with(c, |e, _| !e.saving && !e.dirty)
        });
        let req = std::fs::read_to_string(coll.join("me.req.toml")).unwrap();
        assert!(
            req.contains("{{login}}") && !req.contains("{{user}}"),
            "{req}"
        );
        let ctx = rigel_model::project::context_for(&coll);
        let saved = ctx.load_environments().unwrap();
        assert!(
            saved
                .iter()
                .all(|e| e.variables.iter().any(|v| v.key == "login"))
        );

        // Delete: gone from every environment.
        let ix = ed.read_with(vcx, |e, _| {
            e.rows.iter().position(|r| r.key == "login").unwrap()
        });
        vcx.update(|w, app| ed.update(app, |e, cx| e.delete_key(ix, w, cx)));
        let envs = model(&ed, vcx);
        assert!(
            envs.iter()
                .all(|e| e.variables.iter().all(|v| v.key != "login"))
        );
    }
}
