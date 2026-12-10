//! The connection area of a messaging or Kafka tab: a picker of the collection's named
//! connections (filtered by the tab's kind and the active environment), the "Sign in to
//! <conn> (<env>)" prompt when a credential is missing, and the New connection form.
//!
//! Credentials typed here go to the OS keychain for the collection and environment; the
//! connection file only names them (`password_var`). Keychain and network work runs on the
//! shared runtime, never on the UI thread.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, FontWeight, IntoElement, Window, div, px};
use gpui_component::input::{Input, InputState};
use rigel_model::connection::Family;
use rigel_secrets::SecretStore;

use std::collections::HashMap;

use super::connections::{self, Draft, Entry, EnvDraft, Fld, OpenError, Scope};
use super::form;
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::widgets::env_tabs::{self, EnvTab, EnvTabs};

/// Something the hosting view should react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnEvent {
    /// The chosen connection changed (or was saved, or signed in to).
    Changed,
    /// A connection was written to disk (emitted once, only when the save succeeded).
    Saved,
}

/// The New connection form.
struct FormState {
    kind: &'static str,
    name: Entity<InputState>,
    addr: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    extra: Entity<InputState>,
    sasl: usize,
    tls: bool,
    allow_writes: bool,
    /// Legacy `environments = [..]` tag of an edited file (kept as is).
    chosen: Vec<String>,
    error: Option<String>,
    testing: bool,
    test: Option<(String, bool)>,
    /// Values of every tab: Default and each environment (ADR 0027).
    tabs: EnvTabs<Fld>,
    /// "+ environment" name input, while adding one.
    new_env: Option<Entity<InputState>>,
    /// AMQP: declare the queue when it is missing.
    declare: bool,
    /// Editing this existing file (its contents), not creating one.
    editing: Option<(String, toml::Table)>,
}

impl FormState {
    fn inputs(&self) -> HashMap<Fld, Entity<InputState>> {
        HashMap::from([
            (Fld::Addr, self.addr.clone()),
            (Fld::User, self.user.clone()),
            (Fld::Password, self.password.clone()),
            (Fld::Extra, self.extra.clone()),
        ])
    }
}

/// Placeholder of `k` on the Default tab for `kind`.
fn hint(kind: &str, k: Fld) -> String {
    let l = connections::form_labels(kind);
    match k {
        Fld::Addr => l[0],
        Fld::User => l[1],
        Fld::Password => "Stored in the OS keychain",
        Fld::Extra => l[3],
    }
    .to_owned()
}

/// Kafka SASL choices (caption, saved key).
const SASL: [(&str, &str); 4] = [
    ("None", ""),
    ("PLAIN", "plain"),
    ("SCRAM-256", "scram-sha-256"),
    ("SCRAM-512", "scram-sha-512"),
];

/// Picker, sign-in prompt and New connection form.
pub struct ConnPanel {
    family: Family,
    kinds: Vec<&'static str>,
    scope: Scope,
    entries: Vec<Entry>,
    hidden: usize,
    selected: Option<String>,
    missing: Vec<String>,
    signin: Entity<InputState>,
    note: Option<(String, bool)>,
    form: Option<FormState>,
    store: Arc<dyn SecretStore>,
    /// The form is opened with this kind first (the tab's kind).
    pub default_kind: &'static str,
    /// Show only the New connection form and notes (no picker): the Connections window,
    /// where the grid lists the connections.
    pub form_only: bool,
}

impl EventEmitter<ConnEvent> for ConnPanel {}

impl ConnPanel {
    /// An empty panel for `family` listing `kinds`.
    pub fn new(
        family: Family,
        kinds: Vec<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_kind = kinds.first().copied().unwrap_or("amqp");
        ConnPanel {
            family,
            kinds,
            scope: Scope {
                trusted: true,
                ..Default::default()
            },
            entries: Vec::new(),
            hidden: 0,
            selected: None,
            missing: Vec::new(),
            signin: form::secret(window, cx, "Password or token"),
            note: None,
            form: None,
            store: crate::panels::env::secrets::default_store(),
            default_kind,
            form_only: false,
        }
    }

    /// Use another secret store (tests).
    #[cfg(test)]
    pub fn set_store(&mut self, store: Arc<dyn SecretStore>) {
        self.store = store;
    }

    /// The collection, environment and trust.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        self.reload(cx);
    }

    /// Point the panel at another scope without listing the files (a form-only panel
    /// never shows the list; it is read when needed).
    pub(crate) fn set_scope_lazy(&mut self, scope: Scope) {
        self.scope = scope;
        self.entries.clear();
        self.hidden = 0;
        self.selected = None;
        self.missing.clear();
    }

    /// Drop the open form, the note and the choice (the scope changed under them).
    pub(crate) fn reset(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.note = None;
        self.selected = None;
        self.missing.clear();
        cx.notify();
    }

    /// The scope the panel resolves in.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// The kinds the picker lists (the tab's kind).
    pub fn set_kinds(&mut self, kinds: Vec<&'static str>, cx: &mut Context<Self>) {
        if self.kinds != kinds {
            self.default_kind = kinds.first().copied().unwrap_or(self.default_kind);
            self.kinds = kinds;
            self.reload(cx);
        }
    }

    /// Re-read the connection files.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        (self.entries, self.hidden) = match &self.scope.root {
            Some(root) => {
                connections::picker(root, self.family, &self.kinds, self.scope.env.as_deref())
            }
            None => (Vec::new(), 0),
        };
        self.refresh_missing();
        cx.notify();
    }

    /// Entries shown and how many exist only in other environments.
    pub fn entries(&self) -> (&[Entry], usize) {
        (&self.entries, self.hidden)
    }

    /// The chosen named connection (`None`: the item's own fields).
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Choose a connection by name (`None`: the item's own fields).
    pub fn select(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let name = name.filter(|n| !n.trim().is_empty());
        if self.selected != name {
            self.selected = name;
            self.note = None;
            self.refresh_missing();
            cx.emit(ConnEvent::Changed);
            cx.notify();
        }
    }

    /// Secrets the chosen connection needs that are not set for this environment.
    pub fn missing(&self) -> &[String] {
        &self.missing
    }

    fn refresh_missing(&mut self) {
        self.missing = match (&self.selected, &self.scope.root) {
            (Some(name), Some(root)) => {
                // The project's connections folder (ADR 0030).
                let path = crate::project_ui::conns(root)
                    .join(self.family.dir())
                    .join(format!("{name}.toml"));
                let legacy = root
                    .join(rigel_stream::config::LEGACY_DIR)
                    .join(format!("{name}.kafka.toml"));
                let file = if path.is_file() { path } else { legacy };
                std::fs::read_to_string(file)
                    .ok()
                    .and_then(|t| t.parse::<toml::Table>().ok())
                    .map(|t| {
                        // The secrets the active environment's values name.
                        let t = rigel_model::connection::overlay(&t, self.scope.env.as_deref());
                        connections::missing_secrets(&self.scope, self.store.as_ref(), &t)
                    })
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
    }

    /// Resolve the chosen connection for `kind`.
    pub fn resolve(&self, kind: &str) -> Option<Result<connections::Resolved, OpenError>> {
        let name = self.selected.as_deref()?;
        Some(connections::resolve(
            &self.scope,
            self.store.as_ref(),
            self.family,
            name,
            kind,
        ))
    }

    /// The secret store (keychain).
    pub fn store(&self) -> Arc<dyn SecretStore> {
        self.store.clone()
    }

    /// The text for the sign-in prompt: `Sign in to <conn> (<env>)`.
    pub fn sign_in_title(&self) -> Option<String> {
        let name = self.selected.as_deref()?;
        (!self.missing.is_empty()).then(|| match &self.scope.env {
            Some(e) => format!("Sign in to {name} ({e})"),
            None => format!("Sign in to {name}"),
        })
    }

    /// Store the typed secret for the first missing name (keychain, off the UI thread).
    pub fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(root), Some(var)) = (self.scope.root.clone(), self.missing.first().cloned())
        else {
            return;
        };
        let value = form::text(&self.signin, cx);
        // The typed secret does not stay in the box.
        form::set_text(&self.signin, "", window, cx);
        let env = self.scope.env.clone();
        let store = self.store.clone();
        let job = runtime().spawn_blocking(move || {
            connections::sign_in(store.as_ref(), &root, env.as_deref(), &var, &value)
        });
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                match r {
                    Ok(()) => {
                        t.note = Some(("Saved to the OS keychain".into(), false));
                        t.refresh_missing();
                        cx.emit(ConnEvent::Changed);
                    }
                    Err(e) => t.note = Some((e, true)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------ form

    /// Whether the New connection form is open.
    pub fn form_open(&self) -> bool {
        self.form.is_some()
    }

    /// Open the New connection form on `kind`: tabs Default and each environment.
    pub fn open_form(&mut self, kind: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let labels = connections::form_labels(kind);
        let envs = self
            .scope
            .root
            .as_deref()
            .map(connections::env_tabs)
            .unwrap_or_default();
        let tabs = EnvTabs::new(
            envs.into_iter()
                .map(|(name, production)| EnvTab { name, production })
                .collect(),
        );
        self.form = Some(FormState {
            kind,
            name: form::input(window, cx, example_name(kind), ""),
            addr: form::input(window, cx, labels[0], ""),
            user: form::input(window, cx, labels[1], ""),
            password: form::secret(window, cx, "Stored in the OS keychain"),
            extra: form::input(window, cx, labels[3], ""),
            sasl: 0,
            tls: false,
            allow_writes: false,
            chosen: Vec::new(),
            error: None,
            testing: false,
            test: None,
            tabs,
            new_env: None,
            declare: false,
            editing: None,
        });
        cx.notify();
    }

    /// Edit the saved connection `name` on the tab of `env` (`None`: Default), e.g. "Add
    /// <env> values" for a connection not set up there.
    pub fn open_edit(
        &mut self,
        name: &str,
        env: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.scope.root.clone() else {
            return;
        };
        let (info, t) = match rigel_model::connection::load(
            &crate::project_ui::conns(&root),
            self.family,
            name,
        ) {
            Ok(x) => x,
            Err(e) => {
                self.note = Some((e, true));
                cx.notify();
                return;
            }
        };
        let Some(kind) = connections::form_kinds(self.family)
            .iter()
            .map(|(_, k)| *k)
            .find(|k| *k == info.kind)
        else {
            self.note = Some((
                format!(
                    "`{name}` is a {} connection: edit its file directly",
                    info.kind
                ),
                true,
            ));
            cx.notify();
            return;
        };
        self.open_form(kind, window, cx);
        let Some(f) = &mut self.form else {
            return;
        };
        let put = |m: &mut HashMap<Fld, String>, vals: [String; 3]| {
            for (k, v) in [Fld::Addr, Fld::User, Fld::Extra].into_iter().zip(vals) {
                if !v.is_empty() {
                    m.insert(k, v);
                }
            }
        };
        put(&mut f.tabs.defaults, connections::fields_of(kind, &t));
        for env in rigel_model::connection::env_sections(&t).unwrap_or_default() {
            if let (Some(key), Some(sec)) = (
                f.tabs.add_env(&env),
                rigel_model::connection::env_section(&t, &env),
            ) {
                let mut m = HashMap::new();
                put(&mut m, connections::fields_of(kind, sec));
                f.tabs.overrides.insert(key, m);
            }
        }
        let flag = |k: &str| t.get(k).and_then(toml::Value::as_bool).unwrap_or(false);
        f.tls = flag("tls");
        f.allow_writes = flag("allow_writes");
        f.declare = flag("declare");
        let sasl = t
            .get("sasl_mechanism")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        f.sasl = SASL.iter().position(|x| x.1 == sasl).unwrap_or(0);
        f.chosen = info.environments.clone();
        form::set_text(&f.name, name, window, cx);
        f.editing = Some((name.to_owned(), t));
        let inputs = f.inputs();
        f.tabs.tab = None;
        f.tabs.load(&inputs, &|k| hint(kind, k), window, cx);
        if let Some(env) = env {
            let key = f.tabs.add_env(&env);
            f.tabs.switch(key, &inputs, &|k| hint(kind, k), window, cx);
        }
        cx.notify();
    }

    /// Show another tab of the form (`None`: Default).
    pub fn form_tab(&mut self, to: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            let (inputs, kind) = (f.inputs(), f.kind);
            f.tabs.switch(to, &inputs, &|k| hint(kind, k), window, cx);
            f.new_env = None;
        }
        cx.notify();
    }

    /// "+ environment": first ask for the name, then add the tab and show it.
    pub fn form_add_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &mut self.form else {
            return;
        };
        match &f.new_env {
            None => {
                f.new_env = Some(form::input(
                    window,
                    cx,
                    "Environment name, e.g. staging",
                    "",
                ))
            }
            Some(input) => {
                let name = form::text(input, cx);
                match f.tabs.add_env(&name) {
                    Some(key) => {
                        f.new_env = None;
                        self.form_tab(Some(key), window, cx);
                    }
                    None => f.error = Some("Enter an environment name".into()),
                }
            }
        }
        cx.notify();
    }

    /// "Reset to default" for `k` on the shown environment tab.
    fn form_reset(&mut self, k: Fld, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            let input = f.inputs().remove(&k);
            f.tabs.reset(k, input.as_ref(), window, cx);
        }
        cx.notify();
    }

    /// The form's input for `k` (tests and QA).
    #[cfg(test)]
    pub fn form_input(&self, k: Fld) -> Option<Entity<InputState>> {
        self.form.as_ref().map(|f| f.inputs()[&k].clone())
    }

    /// The form's Name input and the "+ environment" name input (tests and QA).
    #[cfg(test)]
    pub fn form_name_inputs(&self) -> Option<(Entity<InputState>, Option<Entity<InputState>>)> {
        self.form
            .as_ref()
            .map(|f| (f.name.clone(), f.new_env.clone()))
    }

    /// The form's shown tab (`None`: Default; outer `None`: no form). Tests and QA.
    #[cfg(test)]
    pub fn form_tab_shown(&self) -> Option<Option<String>> {
        self.form.as_ref().map(|f| f.tabs.tab.clone())
    }

    fn set_form_kind(&mut self, kind: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            f.kind = kind;
            f.error = None;
            f.test = None;
            let inputs = f.inputs();
            f.tabs.load(&inputs, &|k| hint(kind, k), window, cx);
        }
        cx.notify();
    }

    /// Close the form without saving.
    pub fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        cx.notify();
    }

    fn draft(&self, cx: &gpui::App) -> Option<Draft> {
        let f = self.form.as_ref()?;
        // What the inputs hold belongs to the shown tab.
        let mut tabs = f.tabs.clone();
        tabs.commit(&f.inputs(), cx);
        let sections = tabs
            .section_names()
            .into_iter()
            .map(|env| {
                let get = |k| tabs.override_of(&env, k).unwrap_or_default().to_owned();
                EnvDraft {
                    addr: get(Fld::Addr),
                    user: get(Fld::User),
                    password: get(Fld::Password),
                    extra: get(Fld::Extra),
                    env,
                }
            })
            .collect();
        Some(Draft {
            kind: f.kind.to_owned(),
            name: form::text(&f.name, cx),
            addr: tabs.default_of(Fld::Addr),
            user: tabs.default_of(Fld::User),
            password: tabs.default_of(Fld::Password),
            extra: tabs.default_of(Fld::Extra),
            sasl: SASL[f.sasl].1.to_owned(),
            tls: f.tls,
            allow_writes: f.allow_writes,
            environments: f.chosen.clone(),
            sections,
            declare: f.declare,
            original: f.editing.as_ref().map(|(_, t)| t.clone()),
        })
    }

    /// Fill the form (screenshot scenes and tests).
    pub fn fill_form(&mut self, d: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            for (e, v) in [
                (&f.name, &d.name),
                (&f.addr, &d.addr),
                (&f.user, &d.user),
                (&f.password, &d.password),
                (&f.extra, &d.extra),
            ] {
                form::set_text(e, v, window, cx);
            }
            f.tabs.tab = None;
            f.tabs.commit(&f.inputs(), cx);
            f.chosen = d.environments.clone();
            f.declare = d.declare;
            f.tls = d.tls;
            f.sasl = SASL.iter().position(|s| s.1 == d.sasl).unwrap_or(0);
        }
        cx.notify();
    }

    /// Save: secrets to the keychain, then the file; the new connection is chosen.
    pub fn save_form(&mut self, cx: &mut Context<Self>) {
        let (Some(d), Some(root)) = (self.draft(cx), self.scope.root.clone()) else {
            return;
        };
        if let Err(e) = connections::build_all(self.family, &d) {
            if let Some(f) = &mut self.form {
                f.error = Some(e);
            }
            cx.notify();
            return;
        }
        let (family, env, store) = (self.family, self.scope.env.clone(), self.store.clone());
        let job = runtime().spawn_blocking(move || {
            connections::save(&root, family, &d, env.as_deref(), store.as_ref()).map(|_| d.name)
        });
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                match r {
                    Ok(name) => {
                        t.form = None;
                        t.note = Some((
                            format!(
                                "Saved {}/{}.toml (credentials are in the OS keychain, not in the file)",
                                t.family.dir(),
                                name.trim()
                            ),
                            false,
                        ));
                        if !t.form_only {
                            t.reload(cx);
                        }
                        t.selected = Some(name.trim().to_owned());
                        t.refresh_missing();
                        cx.emit(ConnEvent::Changed);
                        cx.emit(ConnEvent::Saved);
                    }
                    Err(e) => {
                        if let Some(f) = &mut t.form {
                            f.error = Some(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Test connection: connect with what is typed (nothing is saved), off the UI thread.
    pub fn test_form(&mut self, cx: &mut Context<Self>) {
        let Some(mut d) = self.draft(cx) else {
            return;
        };
        // Test the shown tab's values: an environment tab is Default plus its overrides.
        let shown = self.form.as_ref().and_then(|f| f.tabs.tab.clone());
        if let Some(env) = &shown
            && let Some(e) = d.sections.iter().find(|e| e.env == *env).cloned()
        {
            let pick = |own: String, def: &mut String| {
                if !own.trim().is_empty() {
                    *def = own;
                }
            };
            pick(e.addr, &mut d.addr);
            pick(e.user, &mut d.user);
            pick(e.password, &mut d.password);
            pick(e.extra, &mut d.extra);
        }
        d.sections.clear();
        // Editing: keep the file's named secrets so the stored ones are used.
        let built = connections::build_all(self.family, &d)
            .map(|(t, _)| (rigel_model::connection::overlay(&t, shown.as_deref()), ()));
        let mut lookup_scope = self.scope.clone();
        if shown.is_some() {
            lookup_scope.env = shown.clone();
        }
        let store = self.store.clone();
        let Some(f) = &mut self.form else {
            return;
        };
        let (mut table, _) = match built {
            Ok(b) => b,
            Err(e) => {
                f.error = Some(e);
                cx.notify();
                return;
            }
        };
        // The typed secrets stand in for the keychain; {{variables}} use the environment.
        connections::interpolate(&mut table, &self.scope.scopes);
        let (pw, user) = (d.password.clone(), d.user.clone());
        connections::fill_secrets(&mut table, &|n| {
            let typed = if n.ends_with("ACCESS_KEY") {
                user.clone()
            } else {
                pw.clone()
            };
            if typed.is_empty() {
                connections::lookup(&lookup_scope, store.as_ref(), n)
            } else {
                Some(typed)
            }
        });
        f.testing = true;
        f.test = None;
        f.error = None;
        let trusted = self.scope.trusted;
        let job = runtime().spawn(test_table(d.kind.clone(), table, trusted));
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                if let Some(f) = &mut t.form {
                    f.testing = false;
                    f.test = Some(match r {
                        Ok(m) => (m, false),
                        Err(e) => (e, true),
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---------------------------------------------------------------- render

    fn chip(
        id: impl Into<gpui::ElementId>,
        text: &str,
        on: bool,
        p: Palette,
    ) -> gpui::Stateful<gpui::Div> {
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
    }

    fn picker_row(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(6.))
            .child(
                div()
                    .w(s(90.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Connection"),
            )
            .child(
                Self::chip(
                    "conn-inline",
                    "Custom for this request",
                    self.selected.is_none(),
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.select(None, cx))),
            );
        for (ix, e) in self.entries.iter().enumerate() {
            let on = self.selected.as_deref() == Some(e.name.as_str());
            let caption = if e.legacy {
                format!("{} (kafka/, deprecated)", e.name)
            } else {
                e.name.clone()
            };
            let name = e.name.clone();
            row = row.child(
                Self::chip(("conn-pick", ix), &caption, on, p)
                    .on_click(cx.listener(move |t, _, _, cx| t.select(Some(name.clone()), cx))),
            );
        }
        let kind = self.default_kind;
        row = row.child(
            crate::ui::id_div("conn-new")
                .px(s(10.))
                .h(s(24.))
                .flex()
                .items_center()
                .rounded(s(12.))
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(p.c(p.accent))
                .hover(move |st| st.bg(p.c(p.raised)))
                .on_click(cx.listener(move |t, _, w, cx| t.open_form(kind, w, cx)))
                .child("+ New connection"),
        );
        if self.hidden > 0 {
            row = row.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!("{} more in other environments", self.hidden)),
            );
        }
        row
    }

    fn summary(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let name = self.selected.clone()?;
        let root = self.scope.root.as_deref()?;
        let env = self.scope.env.clone();
        let info =
            rigel_model::connection::load(&crate::project_ui::conns(root), self.family, &name);
        let not_set_up = info.as_ref().is_ok_and(|(i, _)| {
            i.availability(env.as_deref()) == rigel_model::connection::Availability::NotSetUp
        });
        let line = match &info {
            Ok((i, t)) => {
                // The values the active environment uses (Default plus its section).
                let t = rigel_model::connection::overlay(t, env.as_deref());
                let addr = ["url", "brokers", "endpoint", "host"]
                    .iter()
                    .find_map(|k| t.get(*k).and_then(toml::Value::as_str))
                    .map(rigel_queues::redis_client::redact_url)
                    .unwrap_or_default();
                let envs = if !i.environments.is_empty() {
                    i.environments.join(", ")
                } else if let Some(e) = &env {
                    format!("values for {e}")
                } else {
                    "Default values".to_owned()
                };
                format!(
                    "{} · {addr} · {envs} · {}/{name}.toml",
                    i.kind,
                    self.family.dir()
                )
            }
            Err(_) => format!("kafka/{name}.kafka.toml (deprecated folder: move it to messaging/)"),
        };
        let (n3, e3) = (name.clone(), env.clone());
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(
                div()
                    .pl(s(96.))
                    .text_size(s(font::S))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(format!("Use a saved connection: {name}")),
            )
            .child(
                div()
                    .pl(s(96.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(line),
                    )
                    .child(
                        form::button("conn-edit-in-connections", "Edit in Connections", false, p)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                t.open_edit(&n3, e3.clone(), w, cx);
                            })),
                    ),
            );
        if not_set_up {
            let env = env.clone().unwrap_or_default();
            let (n2, e2) = (name.clone(), env.clone());
            col = col.child(
                crate::ui::id_div("conn-missing")
                    .ml(s(96.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.warn))
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::panels::database::model::not_set_up_message(
                                &name, &env,
                            )),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!(
                                "It has no address for {env}, so nothing is sent: Rigel never \
                                 falls back to another environment's values."
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .child(
                                form::button(
                                    "conn-add-env-values",
                                    &format!("Add {env} values"),
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |t, _, w, cx| {
                                        t.open_edit(&n2, Some(e2.clone()), w, cx);
                                    },
                                )),
                            )
                            .child(
                                form::button(
                                    "conn-pick-other",
                                    "Pick another connection",
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(|t, _, _, cx| t.select(None, cx))),
                            ),
                    ),
            );
        } else if let Some(title) = self.sign_in_title() {
            let var = self.missing.first().cloned().unwrap_or_default();
            col = col.child(
                div()
                    .id("conn-signin")
                    .ml(s(96.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.warn))
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(format!(
                                "{var} is not set for this environment. It is stored in your OS \
                                 keychain for this project, never in the file."
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(
                                crate::ui::field_box(p).max_w(s(320.)).child(
                                    Input::new(&self.signin).appearance(false).bordered(false),
                                ),
                            )
                            .child(
                                form::button("conn-signin-save", "Save to keychain", true, p)
                                    .on_click(cx.listener(|t, _, w, cx| t.sign_in(w, cx))),
                            ),
                    ),
            );
        }
        Some(col)
    }

    fn form_view(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let f = self.form.as_ref()?;
        let row = |label: &str, body: gpui::AnyElement| {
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
        let input = |e: &Entity<InputState>| {
            crate::ui::field_box(p)
                .child(Input::new(e).appearance(false).bordered(false))
                .into_any_element()
        };
        let mut kinds = div().flex().flex_wrap().gap(s(4.));
        for (ix, (caption, kind)) in connections::form_kinds(self.family).iter().enumerate() {
            let kind: &'static str = kind;
            kinds = kinds.child(
                Self::chip(("conn-form-kind", ix), caption, f.kind == kind, p)
                    .on_click(cx.listener(move |t, _, w, cx| t.set_form_kind(kind, w, cx))),
            );
        }
        let labels = connections::form_labels(f.kind);
        let env_tab = f.tabs.tab.clone();
        let on_env = env_tab.is_some();
        let lbl = |text: &str, k: Fld, cx: &mut Context<Self>| {
            let overridden = env_tab
                .as_deref()
                .is_some_and(|e| f.tabs.override_of(e, k).is_some())
                || (on_env && !form::text(&f.inputs()[&k], cx).trim().is_empty());
            env_tabs::label(
                text,
                overridden,
                format!("conn-reset-{k:?}"),
                p,
                cx,
                move |t: &mut Self, w, cx| t.form_reset(k, w, cx),
            )
        };
        let frow = |label: gpui::AnyElement, body: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(s(10.))
                .child(label)
                .child(body)
        };
        let mut col = crate::ui::id_div("conn-form")
            .flex()
            .flex_col()
            .gap(s(10.))
            .max_w(px(680.))
            .p(s(14.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(match &f.editing {
                                Some((n, _)) => format!("Edit {n}"),
                                None => "New connection".to_owned(),
                            }),
                    )
                    .child(
                        form::button(
                            "conn-form-test",
                            &if f.testing {
                                "Testing…".to_owned()
                            } else if let Some(e) = &env_tab {
                                format!("Test in {e}")
                            } else {
                                "Test connection".to_owned()
                            },
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.test_form(cx))),
                    )
                    .child(
                        form::button("conn-form-save", "Save", true, p)
                            .on_click(cx.listener(|t, _, _, cx| t.save_form(cx))),
                    )
                    .child(
                        form::button("conn-form-cancel", "Cancel", false, p)
                            .on_click(cx.listener(|t, _, _, cx| t.close_form(cx))),
                    ),
            );
        if let Some(e) = &f.error {
            col = col.child(
                div()
                    .id("conn-form-error")
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        if let Some((m, bad)) = &f.test {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(if *bad { p.c(p.err) } else { p.c(p.ok) })
                    .child(m.clone()),
            );
        }
        let complete = |env: Option<&str>| !f.tabs.value_in(env, Fld::Addr).trim().is_empty();
        col = col.child(env_tabs::strip(
            "conn-env",
            &f.tabs,
            self.scope.env.as_deref(),
            &complete,
            p,
            cx,
            |t: &mut Self, to, w, cx| t.form_tab(to, w, cx),
            |t: &mut Self, w, cx| t.form_add_env(w, cx),
        ));
        if let Some(input) = &f.new_env {
            col = col.child(row(
                "New environment",
                div()
                    .flex()
                    .flex_1()
                    .gap(s(6.))
                    .child(
                        crate::ui::field_box(p)
                            .debug_selector(|| "conn-new-env-name".into())
                            .child(Input::new(input).appearance(false).bordered(false)),
                    )
                    .child(
                        form::button("conn-new-env-add", "Add", true, p)
                            .on_click(cx.listener(|t, _, w, cx| t.form_add_env(w, cx))),
                    )
                    .into_any_element(),
            ));
        }
        if let Some(env) = &env_tab {
            let prod = f.tabs.tab_production();
            col = col.child(
                crate::ui::id_div("conn-env-note")
                    .p(s(8.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(if prod {
                        p.c(p.err).opacity(0.5)
                    } else {
                        p.c(p.border)
                    })
                    .text_size(s(font::S))
                    .text_color(if prod { p.c(p.err) } else { p.c(p.muted) })
                    .child(if prod {
                        format!(
                            "{env} is production: publishes, writes and deletes there ask you to                              type its name first. Greyed values come from Default; type to                              override."
                        )
                    } else {
                        format!(
                            "Values in {env}: greyed ones come from Default; type to override.                              A password typed here is stored for {env} only."
                        )
                    }),
            );
        }
        if !on_env {
            if f.editing.is_none() {
                col = col.child(row("Kind", kinds.into_any_element()));
            }
            col = col.child(row("Name", input(&f.name)));
        }
        let addr_label = lbl(
            labels[0].split(" (").next().unwrap_or(labels[0]),
            Fld::Addr,
            cx,
        );
        col = col.child(frow(addr_label, input(&f.addr)));
        if f.kind == "kafka" && !on_env {
            let mut sasl = div().flex().gap(s(4.));
            for (ix, (caption, _)) in SASL.iter().enumerate() {
                sasl = sasl.child(
                    Self::chip(("conn-form-sasl", ix), caption, f.sasl == ix, p).on_click(
                        cx.listener(move |t, _, _, cx| {
                            if let Some(f) = &mut t.form {
                                f.sasl = ix;
                            }
                            cx.notify();
                        }),
                    ),
                );
            }
            col = col.child(row("SASL", sasl.into_any_element()));
        }
        let creds = f.kind != "kafka" || f.sasl != 0;
        if creds {
            let (lu, lp) = (
                lbl(labels[1], Fld::User, cx),
                lbl(labels[2], Fld::Password, cx),
            );
            col = col
                .child(frow(lu, input(&f.user)))
                .child(frow(lp, input(&f.password)));
        }
        if !labels[3].is_empty() {
            let le = lbl(labels[3], Fld::Extra, cx);
            col = col.child(frow(le, input(&f.extra)));
        }
        let is_storage = self.family == Family::Storage;
        let switch_row = |id: &'static str, on: bool, caption: &str| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(crate::ui::switch(id, on, p))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(caption.to_owned()),
                )
        };
        let declare = (f.kind == "amqp").then(|| {
            div().ml(s(12.)).child(
                switch_row("conn-form-declare", f.declare, "Declare queue if missing")
                    .id("conn-form-declare-row")
                    .tooltip(crate::ui::tip(
                        "Create the queue when a consume finds it missing (off: a missing queue is \
                     an error, nothing is created on the broker)",
                    ))
                    .on_click(cx.listener(|t, _, _, cx| {
                        if let Some(f) = &mut t.form {
                            f.declare = !f.declare;
                        }
                        cx.notify();
                    })),
            )
        });
        let switch = if is_storage {
            div().ml(s(12.)).child(
                switch_row(
                    "conn-form-writes",
                    f.allow_writes,
                    "Allow writes (put, delete)",
                )
                .id("conn-form-writes-row")
                .on_click(cx.listener(|t, _, _, cx| {
                    if let Some(f) = &mut t.form {
                        f.allow_writes = !f.allow_writes;
                    }
                    cx.notify();
                })),
            )
        } else {
            div().ml(s(12.)).child(
                switch_row("conn-form-tls", f.tls, "TLS")
                    .id("conn-form-tls-row")
                    .on_click(cx.listener(|t, _, _, cx| {
                        if let Some(f) = &mut t.form {
                            f.tls = !f.tls;
                        }
                        cx.notify();
                    })),
            )
        };
        if !on_env {
            col = col.child(row(
                "Options",
                div()
                    .flex()
                    .flex_wrap()
                    .gap(s(4.))
                    .child(switch)
                    .children(declare)
                    .into_any_element(),
            ));
        }
        if !f.chosen.is_empty() {
            col = col.child(
                crate::ui::id_div("conn-legacy-tag")
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!(
                        "Older format: only offered in {} (environments = [...]); kept as is.",
                        f.chosen.join(", ")
                    )),
            );
        }
        col = col.child(
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(format!(
                    "Saved as {}/<name>.toml, safe to commit: Default values at the top, each \
                     environment's differences under [env.<name>]. Passwords go to the OS \
                     keychain per environment, the file only names them; teammates sign in \
                     with their own.",
                    self.family.dir()
                )),
        );
        Some(div().child(col))
    }
}

impl Render for ConnPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap(s(8.));
        if !self.form_only {
            col = col.child(self.picker_row(p, cx));
            if let Some(sum) = self.summary(p, cx) {
                col = col.child(sum);
            } else {
                col = col.child(
                    div()
                        .pl(s(96.))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(
                            "Custom for this request: the fields below are stored in this \
                             request. Pick a saved connection to share them.",
                        ),
                );
            }
        }
        if let Some((m, bad)) = &self.note {
            col = col.child(
                div()
                    .pl(s(96.))
                    .text_size(s(font::S))
                    .text_color(if *bad { p.c(p.err) } else { p.c(p.ok) })
                    .child(m.clone()),
            );
        }
        if let Some(f) = self.form_view(p, cx) {
            col = col.child(f);
        }
        col
    }
}

/// Connect with a connection table (secrets filled in) and close again.
pub(crate) async fn test_table(
    kind: String,
    t: toml::Table,
    trusted: bool,
) -> Result<String, String> {
    use super::messaging::model::Form;
    match kind.as_str() {
        "kafka" => {
            let profile =
                rigel_stream::config::KafkaProfile::from_table(&t).map_err(|e| format!("{e:#}"))?;
            let client = super::kafka::session::client(&profile, trusted)?;
            let info = super::kafka::session::cluster(client)
                .await
                .map_err(|e| e.to_string())??;
            Ok(format!(
                "Connected: {} broker(s), {} topic(s)",
                info.brokers.len(),
                info.topics.len()
            ))
        }
        "s3" | "minio" | "r2" | "gcs" | "loki" | "jaeger" => {
            let url = ["endpoint", "url"]
                .iter()
                .find_map(|k| t.get(*k).and_then(toml::Value::as_str))
                .unwrap_or("")
                .to_owned();
            let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
            let host = rest.split(['/', '?']).next().unwrap_or(rest);
            let addr = if host.contains(':') {
                host.to_owned()
            } else if url.starts_with("http://") {
                format!("{host}:80")
            } else {
                format!("{host}:443")
            };
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                tokio::net::TcpStream::connect(&addr),
            )
            .await
            .map_err(|_| format!("{addr}: timed out"))?
            .map_err(|e| format!("{addr}: {e}"))?;
            Ok(format!("Reached {addr}"))
        }
        k => {
            let src = super::bind::source_of(k).ok_or_else(|| format!("unknown kind `{k}`"))?;
            let mut f = Form::new(src);
            f.apply_connection(&t)?;
            super::messaging::session::test_connect(f).await
        }
    }
}

/// A placeholder name that fits the kind of connection being created.
fn example_name(kind: &str) -> &'static str {
    match kind {
        "s3" | "minio" | "r2" | "gcs" => "orders-files",
        "kafka" => "orders-kafka",
        "amqp" => "orders-rabbit",
        "redis" => "orders-cache",
        "nats" | "mqtt" => "orders-events",
        "loki" | "elasticsearch" | "opensearch" => "orders-logs",
        "jaeger" | "tempo" => "orders-traces",
        _ => "orders",
    }
}
