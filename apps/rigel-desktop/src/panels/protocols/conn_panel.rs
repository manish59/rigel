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

use super::connections::{self, Draft, Entry, OpenError, Scope};
use super::form;
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};

/// Something the hosting view should react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnEvent {
    /// The chosen connection changed (or was saved, or signed in to).
    Changed,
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
    envs: Vec<String>,
    chosen: Vec<String>,
    error: Option<String>,
    testing: bool,
    test: Option<(String, bool)>,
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
    /// Show only the New connection form and notes (no picker): the collection's Integrations
    /// tab, where the files are listed by the editor.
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
                let path = root.join(self.family.dir()).join(format!("{name}.toml"));
                let legacy = root
                    .join(rigel_stream::config::LEGACY_DIR)
                    .join(format!("{name}.kafka.toml"));
                let file = if path.is_file() { path } else { legacy };
                std::fs::read_to_string(file)
                    .ok()
                    .and_then(|t| t.parse::<toml::Table>().ok())
                    .map(|t| connections::missing_secrets(&self.scope, self.store.as_ref(), &t))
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

    /// Open the New connection form on `kind` (Environments default to the active one).
    pub fn open_form(&mut self, kind: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let labels = connections::form_labels(kind);
        let envs = self
            .scope
            .root
            .as_deref()
            .map(connections::env_names)
            .unwrap_or_default();
        let chosen = self.scope.env.iter().cloned().collect();
        self.form = Some(FormState {
            kind,
            name: form::input(window, cx, "orders-rabbit", ""),
            addr: form::input(window, cx, labels[0], ""),
            user: form::input(window, cx, labels[1], ""),
            password: form::secret(window, cx, "Stored in the OS keychain"),
            extra: form::input(window, cx, labels[3], ""),
            sasl: 0,
            tls: false,
            allow_writes: false,
            envs,
            chosen,
            error: None,
            testing: false,
            test: None,
        });
        cx.notify();
    }

    fn set_form_kind(&mut self, kind: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            f.kind = kind;
            f.error = None;
            f.test = None;
            let l = connections::form_labels(kind);
            for (e, hint) in [(&f.addr, l[0]), (&f.user, l[1]), (&f.extra, l[3])] {
                let hint = hint.to_owned();
                e.update(cx, |st, cx| st.set_placeholder(hint, window, cx));
            }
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
        Some(Draft {
            kind: f.kind.to_owned(),
            name: form::text(&f.name, cx),
            addr: form::text(&f.addr, cx),
            user: form::text(&f.user, cx),
            password: form::text(&f.password, cx),
            extra: form::text(&f.extra, cx),
            sasl: SASL[f.sasl].1.to_owned(),
            tls: f.tls,
            allow_writes: f.allow_writes,
            environments: f.chosen.clone(),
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
            f.chosen = d.environments.clone();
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
        if let Err(e) = connections::build(self.family, &d) {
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
                        t.reload(cx);
                        t.select(Some(name.trim().to_owned()), cx);
                    }
                    Err(e) => {
                        if let Some(f) = &mut t.form {
                            f.error = Some(e);
                        }
                    }
                }
                cx.emit(ConnEvent::Changed);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Test connection: connect with what is typed (nothing is saved), off the UI thread.
    pub fn test_form(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.draft(cx) else {
            return;
        };
        let built = connections::build(self.family, &d);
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
            if n.ends_with("ACCESS_KEY") {
                Some(user.clone())
            } else {
                Some(pw.clone())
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
        div()
            .id(id)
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
                Self::chip("conn-inline", "Item fields", self.selected.is_none(), p)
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
            div()
                .id("conn-new")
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
        let info = rigel_model::connection::load(root, self.family, &name);
        let line = match &info {
            Ok((i, t)) => {
                let addr = ["url", "brokers", "endpoint", "host"]
                    .iter()
                    .find_map(|k| t.get(*k).and_then(toml::Value::as_str))
                    .map(rigel_queues::redis_client::redact_url)
                    .unwrap_or_default();
                let envs = if i.environments.is_empty() {
                    "all environments".to_owned()
                } else {
                    i.environments.join(", ")
                };
                format!(
                    "{} · {addr} · {envs} · {}/{name}.toml",
                    i.kind,
                    self.family.dir()
                )
            }
            Err(_) => format!("kafka/{name}.kafka.toml (deprecated folder: move it to messaging/)"),
        };
        let mut col = div().flex().flex_col().gap(s(6.)).child(
            div()
                .pl(s(96.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(line),
        );
        if let Some(title) = self.sign_in_title() {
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
                                 keychain for this collection, never in the file."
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
        let mut col = div()
            .id("conn-form")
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
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("New connection"),
            )
            .child(row("Kind", kinds.into_any_element()))
            .child(row("Name", input(&f.name)))
            .child(row(
                labels[0].split(" (").next().unwrap_or(labels[0]),
                input(&f.addr),
            ));
        if f.kind == "kafka" {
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
            col = col
                .child(row(labels[1], input(&f.user)))
                .child(row(labels[2], input(&f.password)));
        }
        if !labels[3].is_empty() {
            col = col.child(row(labels[3], input(&f.extra)));
        }
        let mut envs = div().flex().flex_wrap().gap(s(4.)).child(
            Self::chip("conn-form-env-all", "All", f.chosen.is_empty(), p).on_click(cx.listener(
                |t, _, _, cx| {
                    if let Some(f) = &mut t.form {
                        f.chosen.clear();
                    }
                    cx.notify();
                },
            )),
        );
        for (ix, e) in f.envs.iter().enumerate() {
            let on = f.chosen.contains(e);
            let e = e.clone();
            envs = envs.child(
                Self::chip(("conn-form-env", ix), &e.clone(), on, p).on_click(cx.listener(
                    move |t, _, _, cx| {
                        if let Some(f) = &mut t.form {
                            if let Some(i) = f.chosen.iter().position(|x| *x == e) {
                                f.chosen.remove(i);
                            } else {
                                f.chosen.push(e.clone());
                            }
                        }
                        cx.notify();
                    },
                )),
            );
        }
        col = col.child(row("Environments", envs.into_any_element()));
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
        if is_storage {
            col = col.child(
                div().pl(s(140.)).child(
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
                ),
            );
        } else {
            col = col.child(
                div().pl(s(140.)).child(
                    switch_row("conn-form-tls", f.tls, "TLS")
                        .id("conn-form-tls-row")
                        .on_click(cx.listener(|t, _, _, cx| {
                            if let Some(f) = &mut t.form {
                                f.tls = !f.tls;
                            }
                            cx.notify();
                        })),
                ),
            );
        }
        col = col.child(
            div()
                .pl(s(140.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(format!(
                    "Saved as {}/<name>.toml, safe to commit: passwords go to the OS keychain for \
                     the chosen environments, the file only names them. Values may use \
                     {{{{variables}}}}; teammates sign in with their own credentials.",
                    self.family.dir()
                )),
        );
        if let Some(e) = &f.error {
            col = col.child(
                div()
                    .id("conn-form-error")
                    .pl(s(140.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        if let Some((m, bad)) = &f.test {
            col = col.child(
                div()
                    .pl(s(140.))
                    .text_size(s(font::S))
                    .text_color(if *bad { p.c(p.err) } else { p.c(p.ok) })
                    .child(m.clone()),
            );
        }
        col = col.child(
            div()
                .pl(s(140.))
                .flex()
                .gap(s(8.))
                .child(
                    form::button(
                        "conn-form-test",
                        if f.testing {
                            "Testing…"
                        } else {
                            "Test connection"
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
async fn test_table(kind: String, t: toml::Table, trusted: bool) -> Result<String, String> {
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
