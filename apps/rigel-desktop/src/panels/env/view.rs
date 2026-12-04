//! The environment editor sheet. Thin view over the logic in this module.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Stateful, Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::{Environment, Variable};

use super::bulk;
use super::color::{self, EnvColor};
use super::diff::{self, DiffKind};
use super::ops;
use super::scope::{self, Layers};
use super::secrets::{self, SecretStore};
use super::usage::{self, Usage};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{label, pill};

/// Everything the editor starts from.
pub struct EnvSnapshot {
    /// Collection root.
    pub root: PathBuf,
    /// Global variables (session only today).
    pub globals: Vec<Variable>,
    /// Collection variables.
    pub collection: Vec<Variable>,
    /// Environments.
    pub envs: Vec<Environment>,
    /// Chosen colors by environment name.
    pub colors: HashMap<String, EnvColor>,
    /// Active environment index.
    pub active: Option<usize>,
}

/// What a successful save hands back to the app.
pub struct Saved {
    /// Global variables.
    pub globals: Vec<Variable>,
    /// Collection variables (secret values still filled in memory).
    pub collection: Vec<Variable>,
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
enum Sel {
    Globals,
    Collection,
    Env(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Table,
    Bulk,
    Diff(usize),
}

struct Entry {
    env: Environment,
    /// Name and variables as loaded (None for a new environment).
    orig: Option<Environment>,
}

struct RowUi {
    enabled: bool,
    secret: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    /// Comma separated allowed values (`vars.choices`).
    choices: Entity<InputState>,
    /// Several choices may be selected (a run matrix).
    multi: bool,
    /// The choices editor line is open.
    edit_choices: bool,
    /// Note kept from the loaded variable.
    description: Option<String>,
    _subs: [Subscription; 3],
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

/// The editor view.
pub struct EnvEditor {
    root: PathBuf,
    scope: String,
    store: Arc<dyn SecretStore>,
    globals: Vec<Variable>,
    collection: Vec<Variable>,
    orig_globals: Vec<Variable>,
    orig_collection: Vec<Variable>,
    entries: Vec<Entry>,
    deleted: Vec<Environment>,
    colors: HashMap<String, EnvColor>,
    active: Option<usize>,
    sel: Sel,
    mode: Mode,
    rows: Vec<RowUi>,
    bulk_input: Entity<InputState>,
    rename_input: Option<Entity<InputState>>,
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
        let scope = secrets::scope_id(&snap.root);
        let store = secrets::default_store();
        let mut collection = snap.collection;
        secrets::fill_secrets(&*store, &scope, None, &mut collection);
        let entries: Vec<Entry> = snap
            .envs
            .into_iter()
            .map(|mut e| {
                secrets::fill_secrets(&*store, &scope, Some(&e.name), &mut e.variables);
                Entry {
                    orig: Some(e.clone()),
                    env: e,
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
        let sel = snap.active.map_or(Sel::Collection, Sel::Env);
        let mut this = Self {
            root: snap.root,
            scope,
            store,
            orig_globals: snap.globals.clone(),
            globals: snap.globals,
            orig_collection: collection.clone(),
            collection,
            entries,
            deleted: Vec::new(),
            colors: snap.colors,
            active: snap.active,
            sel,
            mode: Mode::Table,
            rows: Vec::new(),
            bulk_input,
            rename_input: None,
            confirm_delete: false,
            usages: None,
            message: None,
            dirty: false,
            saving: false,
            _subs: vec![sub],
        };
        this.load_rows(window, cx);
        this
    }

    // ---- model access --------------------------------------------------------

    fn vars(&self) -> &Vec<Variable> {
        match self.sel {
            Sel::Globals => &self.globals,
            Sel::Collection => &self.collection,
            Sel::Env(i) => {
                &self.entries[i.min(self.entries.len().saturating_sub(1))]
                    .env
                    .variables
            }
        }
    }

    fn vars_mut(&mut self) -> &mut Vec<Variable> {
        match self.sel {
            Sel::Globals => &mut self.globals,
            Sel::Collection => &mut self.collection,
            Sel::Env(i) => {
                let i = i.min(self.entries.len().saturating_sub(1));
                &mut self.entries[i].env.variables
            }
        }
    }

    fn env_name(&self) -> Option<&str> {
        match self.sel {
            Sel::Env(i) => self.entries.get(i).map(|e| e.env.name.as_str()),
            _ => None,
        }
    }

    fn layers(&self) -> Layers<'_> {
        Layers {
            globals: &self.globals,
            collection: &self.collection,
            environment: match self.sel {
                Sel::Env(i) => self.entries.get(i).map(|e| e.env.variables.as_slice()),
                _ => None,
            },
        }
    }

    /// Pull the visible editor (table or bulk text) into the model.
    fn collect(&mut self, cx: &mut Context<Self>) {
        let old = self.vars().clone();
        let new: Vec<Variable> = match self.mode {
            Mode::Table => self
                .rows
                .iter()
                .map(|r| Variable {
                    description: r.description.clone(),
                    key: r.key.read(cx).value().to_string(),
                    value: r.value.read(cx).value().to_string(),
                    secret: r.secret,
                    enabled: r.enabled,
                    choices: parse_choices(&r.choices.read(cx).value()),
                    multi: r.multi,
                })
                .collect(),
            Mode::Bulk => bulk::from_bulk(&self.bulk_input.read(cx).value(), &old),
            Mode::Diff(_) => return,
        };
        if new != old {
            *self.vars_mut() = new;
        }
    }

    fn load_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vars = self.vars().clone();
        self.rows = vars.iter().map(|v| self.make_row(v, window, cx)).collect();
        cx.notify();
    }

    fn make_row(&self, v: &Variable, window: &mut Window, cx: &mut Context<Self>) -> RowUi {
        let key = cx.new(|cx| InputState::new(window, cx).placeholder("name"));
        key.update(cx, |s, cx| s.set_value(v.key.clone(), window, cx));
        let secret = v.secret;
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("value")
                .masked(secret)
        });
        value.update(cx, |s, cx| s.set_value(v.value.clone(), window, cx));
        crate::widgets::var_complete::attach_input(&value, window, cx);
        let mk = |inp: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe(inp, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.dirty = true;
                    cx.notify();
                }
            })
        };
        let choices = cx.new(|cx| InputState::new(window, cx).placeholder("dev, staging, prod"));
        choices.update(cx, |s, cx| s.set_value(v.choices.join(", "), window, cx));
        let subs = [mk(&key, cx), mk(&value, cx), mk(&choices, cx)];
        RowUi {
            enabled: v.enabled,
            secret: v.secret,
            key,
            value,
            choices,
            multi: v.multi,
            edit_choices: false,
            description: v.description.clone(),
            _subs: subs,
        }
    }

    // ---- actions -------------------------------------------------------------

    fn select(&mut self, sel: Sel, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        self.sel = sel;
        self.mode = Mode::Table;
        self.rename_input = None;
        self.confirm_delete = false;
        self.usages = None;
        self.load_rows(window, cx);
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.make_row(
            &Variable {
                description: Default::default(),
                key: String::new(),
                value: String::new(),
                secret: false,
                enabled: true,
                ..Default::default()
            },
            window,
            cx,
        );
        let key = row.key.clone();
        self.rows.push(row);
        self.dirty = true;
        key.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Add a variable row named `name` (unless the table has it) and focus
    /// its value: the autocomplete's "Create variable" flow.
    pub fn add_named_row(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Bulk {
            self.toggle_bulk(window, cx);
        } else if self.mode != Mode::Table {
            self.collect(cx);
            self.mode = Mode::Table;
            self.load_rows(window, cx);
        }
        let existing = self
            .rows
            .iter()
            .position(|r| r.key.read(cx).value().as_ref() == name);
        let value = match existing {
            Some(ix) => self.rows[ix].value.clone(),
            None => {
                let row = self.make_row(
                    &Variable {
                        key: name.to_owned(),
                        enabled: true,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                let value = row.value.clone();
                self.rows.push(row);
                self.dirty = true;
                value
            }
        };
        value.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn remove_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            self.dirty = true;
            cx.notify();
        }
    }

    fn toggle_secret(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.secret = !r.secret;
            let on = r.secret;
            r.value.update(cx, |s, cx| s.set_masked(on, window, cx));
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

    /// Click on a choice chip: set (or toggle, for a multi variable) the value.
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
        let all = parse_choices(&r.choices.read(cx).value());
        let now = toggle_choice(&r.value.read(cx).value(), choice, r.multi, &all);
        r.value.update(cx, |s, cx| s.set_value(now, window, cx));
        self.dirty = true;
        cx.notify();
    }

    fn toggle_enabled(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.dirty = true;
            cx.notify();
        }
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        if self.mode == Mode::Bulk {
            self.mode = Mode::Table;
            self.load_rows(window, cx);
        } else {
            let text = bulk::to_bulk(self.vars());
            self.bulk_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
            self.mode = Mode::Bulk;
        }
        cx.notify();
    }

    fn env_names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.env.name.as_str()).collect()
    }

    fn new_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = ops::unique_name(&self.env_names(), "New environment");
        self.collect(cx);
        self.entries.push(Entry {
            env: Environment {
                color: Default::default(),
                name,
                variables: Vec::new(),
            },
            orig: None,
        });
        self.dirty = true;
        let ix = self.entries.len() - 1;
        self.select(Sel::Env(ix), window, cx);
        self.start_rename(window, cx);
    }

    fn duplicate_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Sel::Env(i) = self.sel else { return };
        self.collect(cx);
        let copy = ops::duplicate(&self.entries[i].env, &self.env_names());
        self.entries.push(Entry {
            env: copy,
            orig: None,
        });
        self.dirty = true;
        let ix = self.entries.len() - 1;
        self.select(Sel::Env(ix), window, cx);
    }

    fn delete_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Sel::Env(i) = self.sel else { return };
        if !self.confirm_delete {
            self.confirm_delete = true;
            cx.notify();
            return;
        }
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
        self.dirty = true;
        self.confirm_delete = false;
        self.sel = Sel::Collection;
        self.mode = Mode::Table;
        self.load_rows(window, cx);
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.env_name().map(str::to_owned) else {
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
        let (Some(input), Sel::Env(i)) = (self.rename_input.clone(), self.sel) else {
            return;
        };
        let new = input.read(cx).value().to_string();
        let cur = self.entries[i].env.name.clone();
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
        if let Sel::Env(i) = self.sel {
            self.active = if self.active == Some(i) {
                None
            } else {
                Some(i)
            };
            self.dirty = true;
            cx.notify();
        }
    }

    fn sel_env(&self) -> Option<usize> {
        match self.sel {
            Sel::Env(i) => Some(i),
            _ => None,
        }
    }

    fn set_color(&mut self, c: Option<EnvColor>, cx: &mut Context<Self>) {
        if let Some(name) = self.env_name().map(str::to_owned) {
            match c {
                Some(c) => self.colors.insert(name, c),
                None => self.colors.remove(&name),
            };
            self.dirty = true;
            cx.notify();
        }
    }

    fn show_diff(&mut self, other: usize, cx: &mut Context<Self>) {
        self.collect(cx);
        self.mode = Mode::Diff(other);
        cx.notify();
    }

    fn find_usages(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(name) = self
            .rows
            .get(ix)
            .map(|r| r.key.read(cx).value().trim().to_owned())
            .filter(|n| !n.is_empty())
        else {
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
        let collection = self.collection.clone();
        let prev_collection = self.orig_collection.clone();
        let entries: Vec<(Environment, Option<Environment>)> = self
            .entries
            .iter()
            .map(|e| (e.env.clone(), e.orig.clone()))
            .collect();
        let deleted = self.deleted.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime()
                .spawn_blocking(move || -> anyhow::Result<()> {
                    let st: &dyn SecretStore = &*store;
                    for d in &deleted {
                        ops::delete_env(&root, st, &scope, d)?;
                    }
                    ops::save_collection_vars(&root, st, &scope, &collection, &prev_collection)?;
                    for (env, orig) in &entries {
                        match orig {
                            Some(o) if o.name != env.name => {
                                ops::rename_env(&root, st, &scope, &o.name, env)?
                            }
                            Some(o) => ops::save_env(&root, st, &scope, env, &o.variables)?,
                            None => ops::save_env(&root, st, &scope, env, &[])?,
                        }
                    }
                    Ok(())
                })
                .await
                .unwrap_or_else(|e| Err(e.into()));
            this.update(cx, |this, cx| {
                this.saving = false;
                match res {
                    Ok(()) => {
                        this.dirty = false;
                        this.deleted.clear();
                        this.orig_collection = this.collection.clone();
                        this.orig_globals = this.globals.clone();
                        for e in &mut this.entries {
                            e.orig = Some(e.env.clone());
                        }
                        this.message = Some(("Saved".into(), false));
                        cx.emit(EnvEvent::Saved(Box::new(Saved {
                            globals: this.globals.clone(),
                            collection: this.collection.clone(),
                            envs: this.entries.iter().map(|e| e.env.clone()).collect(),
                            colors: this.colors.clone(),
                            active: this.active,
                        })));
                    }
                    Err(e) => this.message = Some((format!("Save failed: {e}"), true)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

// ---- rendering ---------------------------------------------------------------

fn btn(
    id: impl Into<gpui::ElementId>,
    text: &str,
    primary: bool,
    p: Palette,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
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

fn cell(input: &Entity<InputState>, on: bool, p: Palette, mono_w: Option<f32>) -> impl IntoElement {
    crate::ui::kv_col(
        div(),
        if mono_w.is_some() {
            crate::ui::KvCol::Key
        } else {
            crate::ui::KvCol::Value
        },
    )
    .h(s(30.))
    .px(s(8.))
    .rounded(s(radius::M))
    .bg(p.c(p.panel))
    .border_1()
    .border_color(p.c(p.border))
    .font_family(font::MONO)
    .text_size(s(font::S + 0.5))
    .when(!on, |d| d.opacity(0.55))
    .child(
        Input::new(input)
            .appearance(false)
            .bordered(false)
            .focus_bordered(false),
    )
}

impl EnvEditor {
    fn sidebar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |id: gpui::ElementId, text: String, on: bool, dot: Option<gpui::Hsla>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(28.))
                .px(s(10.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::M))
                .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                .when(on, |d| d.bg(p.c(p.raised)))
                .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .child(
                    div()
                        .size(s(8.))
                        .flex_none()
                        .rounded_full()
                        .when_some(dot, |d, c| d.bg(c)),
                )
                .child(div().truncate().child(text))
        };
        let envs = self.entries.iter().enumerate().map(|(i, e)| {
            let c = color::effective(&e.env.name, self.colors.get(&e.env.name).copied())
                .map(|c| c.hsla(p));
            let mut name = e.env.name.clone();
            if self.active == Some(i) {
                name.push_str("  (active)");
            }
            item(("env-sel", i).into(), name, self.sel == Sel::Env(i), c)
                .on_click(cx.listener(move |this, _, w, cx| this.select(Sel::Env(i), w, cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap(s(2.))
            .w(s(210.))
            .flex_none()
            .p(s(8.))
            .border_r_1()
            .border_color(p.c(p.border))
            .child(label("Scopes", p).px(s(10.)).py(s(4.)))
            .child(
                item(
                    "sel-globals".into(),
                    "Globals".into(),
                    self.sel == Sel::Globals,
                    None,
                )
                .on_click(cx.listener(|this, _, w, cx| this.select(Sel::Globals, w, cx))),
            )
            .child(
                item(
                    "sel-coll".into(),
                    "Collection".into(),
                    self.sel == Sel::Collection,
                    None,
                )
                .on_click(cx.listener(|this, _, w, cx| this.select(Sel::Collection, w, cx))),
            )
            .child(label("Environments", p).px(s(10.)).pt(s(10.)).pb(s(4.)))
            .child(
                div()
                    .id("env-list")
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(envs),
            )
            .child(
                btn("env-new", "+ New environment", false, p)
                    .on_click(cx.listener(|this, _, w, cx| this.new_env(w, cx))),
            )
    }

    fn header(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let title: AnyElement = match (&self.rename_input, self.sel) {
            (Some(inp), Sel::Env(_)) => div()
                .w(s(240.))
                .h(s(30.))
                .px(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.accent))
                .child(
                    Input::new(inp)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
                .into_any_element(),
            _ => div()
                .text_size(s(font::L))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(match self.sel {
                    Sel::Globals => "Globals".to_owned(),
                    Sel::Collection => "Collection variables".to_owned(),
                    Sel::Env(i) => self
                        .entries
                        .get(i)
                        .map(|e| e.env.name.clone())
                        .unwrap_or_default(),
                })
                .into_any_element(),
        };
        let is_env = matches!(self.sel, Sel::Env(_));
        let cur_color = self.env_name().and_then(|n| self.colors.get(n).copied());
        let swatches = is_env.then(|| {
            div().flex().items_center().gap(s(5.)).children(
                EnvColor::ALL.into_iter().enumerate().map(|(i, c)| {
                    let on = cur_color == Some(c);
                    div()
                        .id(("env-color", i))
                        .size(s(14.))
                        .rounded_full()
                        .bg(c.hsla(p))
                        .cursor_pointer()
                        .border_2()
                        .border_color(if on { p.c(p.text) } else { p.c(p.chrome) })
                        .tooltip(crate::ui::tip(format!("Color: {}", c.name())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_color(if on { None } else { Some(c) }, cx)
                        }))
                }),
            )
        });
        let prod = self
            .env_name()
            .is_some_and(|n| color::needs_confirm(n, self.colors.get(n).copied()));
        div()
            .flex()
            .items_center()
            .gap(s(10.))
            .h(s(48.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(title)
            .when(prod, |d| d.child(pill("confirms before Send", p.c(p.err))))
            .child(div().flex_1())
            .children(swatches)
            .when(is_env, |d| {
                d.child(
                    btn(
                        "env-active",
                        if self.active == self.sel_env() {
                            "Deactivate"
                        } else {
                            "Use"
                        },
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set_active(cx))),
                )
                .child(
                    btn("env-rename", "Rename", false, p)
                        .on_click(cx.listener(|this, _, w, cx| this.start_rename(w, cx))),
                )
                .child(
                    btn("env-dup", "Duplicate", false, p)
                        .on_click(cx.listener(|this, _, w, cx| this.duplicate_env(w, cx))),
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
            })
            .child(
                btn(
                    "env-bulk",
                    if self.mode == Mode::Bulk {
                        "Table"
                    } else {
                        "Bulk edit"
                    },
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, w, cx| this.toggle_bulk(w, cx))),
            )
    }

    fn table(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.rows.iter().enumerate().map(|(i, r)| {
            let on = r.enabled;
            let secret = r.secret;
            let choices = parse_choices(&r.choices.read(cx).value());
            let picked: Vec<String> = r
                .value
                .read(cx)
                .value()
                .split(',')
                .map(|v| v.trim().to_owned())
                .collect();
            let multi = r.multi;
            let has_choices = !choices.is_empty();
            let editing = r.edit_choices;
            let chips: Vec<AnyElement> = choices
                .iter()
                .enumerate()
                .map(|(ci, c)| {
                    let sel = picked.iter().any(|v| v == c);
                    let value = c.clone();
                    div()
                        .id(("var-choice", i * 1000 + ci))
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
            let main = div()
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(34.))
                .child(
                    div()
                        .id(("var-on", i))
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
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_enabled(i, cx)))
                        .child(if on { "✓" } else { "" }),
                )
                .child(cell(&r.key, on, p, Some(260.)))
                .child(cell(&r.value, on, p, None))
                .child(
                    btn(("var-secret", i), "Secret", false, p)
                        .when(secret, |d| {
                            d.border_color(p.c(p.warn)).text_color(p.c(p.warn))
                        })
                        .tooltip(crate::ui::tip(
                            "Secret: masked, stored in the keychain, never written to the file",
                        ))
                        .on_click(cx.listener(move |this, _, w, cx| this.toggle_secret(i, w, cx))),
                )
                .child(
                    btn(("var-choices", i), "Choices", false, p)
                        .when(has_choices, |d| {
                            d.border_color(p.c(p.accent)).text_color(p.c(p.accent))
                        })
                        .tooltip(crate::ui::tip(
                            "Allowed values: pick one from a dropdown, or several to run a matrix",
                        ))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_choices_editor(i, cx)),
                        ),
                )
                .child(
                    btn(("var-used", i), "Usages", false, p)
                        .on_click(cx.listener(move |this, _, _, cx| this.find_usages(i, cx))),
                )
                .child(
                    crate::ui::icon_btn(("var-del", i), "✕", "Remove", p)
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_row(i, cx))),
                );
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
                            .child(cell(&r.choices, on, p, None))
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
        });
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(div().id("var-rows").flex().flex_col().children(rows))
            .child(
                btn("var-add", "+ Add variable", false, p)
                    .w(s(130.))
                    .on_click(cx.listener(|this, _, w, cx| this.add_row(w, cx))),
            )
            .into_any_element()
    }

    fn diff_view(&self, other: usize, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Sel::Env(me) = self.sel else {
            return div().into_any_element();
        };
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
                    div()
                        .id(("usage", i))
                        .flex()
                        .gap(s(10.))
                        .h(s(24.))
                        .items_center()
                        .px(s(6.))
                        .rounded(s(4.))
                        .when(open, |d| {
                            d.cursor_pointer().hover(move |h| h.bg(p.c(p.raised)))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if open {
                                cx.emit(EnvEvent::Open(path.clone()));
                                let _ = this;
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
                    div()
                        .id("usage-list")
                        .overflow_y_scroll()
                        .min_h_0()
                        .child(body),
                )
                .into_any_element(),
        )
    }

    fn shadow_note(&self, p: Palette) -> Option<AnyElement> {
        // Names defined in a broader scope that this table overrides.
        if !matches!(self.sel, Sel::Env(_) | Sel::Collection) {
            return None;
        }
        let l = self.layers();
        let shadowed: Vec<String> = self
            .vars()
            .iter()
            .filter(|v| v.enabled && !v.key.is_empty())
            .filter(|v| scope::definitions(l, &v.key).len() > 1)
            .map(|v| v.key.clone())
            .collect();
        (!shadowed.is_empty()).then(|| {
            div()
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(format!(
                    "Overrides a broader scope: {}",
                    shadowed.join(", ")
                ))
                .into_any_element()
        })
    }
}

impl Render for EnvEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let main: AnyElement = match self.mode {
            Mode::Table => self.table(p, cx),
            Mode::Bulk => div()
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
                )
                .into_any_element(),
            Mode::Diff(o) => self.diff_view(o, p, cx),
        };
        let can_diff = matches!(self.sel, Sel::Env(_)) && self.entries.len() > 1;
        let diff_btn = can_diff.then(|| {
            let target = match (self.sel, self.mode) {
                (_, Mode::Diff(_)) => None,
                (Sel::Env(i), _) => Some(if i == 0 { 1 } else { 0 }),
                _ => None,
            };
            match target {
                Some(t) => btn("env-diff", "Compare…", false, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_diff(t, cx)))
                    .into_any_element(),
                None => btn("env-diff-off", "Back to table", false, p)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.mode = Mode::Table;
                        this.load_rows(w, cx);
                    }))
                    .into_any_element(),
            }
        });
        let msg = self.message.clone();
        let dirty = self.dirty;
        let sheet = div()
            .flex()
            .flex_col()
            .w(s(980.))
            .max_w(gpui::relative(0.94))
            .h(s(620.))
            .max_h(gpui::relative(0.9))
            .rounded(s(radius::L))
            .bg(p.c(p.chrome))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(p, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(self.header(p, cx))
                            .child(
                                div()
                                    .id("env-main")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .gap(s(8.))
                                    .p(s(14.))
                                    .child(main)
                                    .children(self.shadow_note(p))
                                    .children(diff_btn),
                            )
                            .children(self.usages_pane(p, cx)),
                    ),
            )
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
