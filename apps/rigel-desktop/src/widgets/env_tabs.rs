//! The one connection-editor layout (ADR 0027), shared by databases, messaging, storage and
//! observability: tabs `Default | <each environment> | + environment`. The Default tab
//! holds the connection's top-level values; an environment tab holds only what differs
//! there (`[env.<name>]` in the file). On an environment tab an inherited value shows greyed
//! (the input is empty and its placeholder is the Default value), an overridden one bold
//! with "Reset to default".
//!
//! The editor keeps one input per field; [`EnvTabs`] stores the values of every tab and
//! swaps them in and out of the inputs when the tab changes. Rendering helpers take the
//! host view's listeners, so every form draws the same strip and labels.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, Window, div};
use gpui_component::input::InputState;

use crate::theme::{Palette, font, radius, s};

/// One environment tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTab {
    /// Environment name.
    pub name: String,
    /// Production (red or named prod): the tab shows the production colour.
    pub production: bool,
}

/// Values of every tab of a connection form, keyed by field.
#[derive(Debug, Clone)]
pub struct EnvTabs<K> {
    /// The collection's environments (and any section of the file without one), in order.
    pub envs: Vec<EnvTab>,
    /// The tab shown: `None` is Default.
    pub tab: Option<String>,
    /// Default values.
    pub defaults: HashMap<K, String>,
    /// Per environment: only the overridden fields (non-empty values).
    pub overrides: BTreeMap<String, HashMap<K, String>>,
    /// Environments that have a section even with nothing overridden yet.
    pub sections: Vec<String>,
}

impl<K> Default for EnvTabs<K> {
    fn default() -> Self {
        Self {
            envs: Vec::new(),
            tab: None,
            defaults: HashMap::new(),
            overrides: BTreeMap::new(),
            sections: Vec::new(),
        }
    }
}

/// Stable id fragment for an environment name (`env-tab-<slug>`).
pub fn slug(env: &str) -> String {
    env.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

impl<K: Copy + Eq + Hash> EnvTabs<K> {
    /// Tabs over `envs`, showing Default.
    pub fn new(envs: Vec<EnvTab>) -> Self {
        Self {
            envs,
            ..Self::default()
        }
    }

    /// Key of `env` in `overrides` (the listed spelling when there is one).
    fn key(&self, env: &str) -> String {
        self.envs
            .iter()
            .find(|e| rigel_model::connection::same_env(&e.name, env))
            .map_or_else(|| env.trim().to_owned(), |e| e.name.clone())
    }

    /// The Default value of `k`.
    pub fn default_of(&self, k: K) -> String {
        self.defaults.get(&k).cloned().unwrap_or_default()
    }

    /// The override of `k` in `env`, if set.
    pub fn override_of(&self, env: &str, k: K) -> Option<&str> {
        self.overrides
            .get(&self.key(env))
            .and_then(|m| m.get(&k))
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }

    /// The value `k` has in `env` (`None`: Default): the override, else the Default value.
    pub fn value_in(&self, env: Option<&str>, k: K) -> String {
        env.and_then(|e| self.override_of(e, k))
            .map_or_else(|| self.default_of(k), str::to_owned)
    }

    /// Store `v` as the shown tab's value of `k` (on an environment tab, empty means
    /// "inherit the Default value").
    pub fn put(&mut self, k: K, v: String) {
        match self.tab.clone() {
            None => {
                self.defaults.insert(k, v);
            }
            Some(e) => {
                let key = self.key(&e);
                let m = self.overrides.entry(key).or_default();
                if v.trim().is_empty() {
                    m.remove(&k);
                } else {
                    m.insert(k, v);
                }
            }
        }
    }

    /// Environments with a section: an override, or added with "+ environment".
    pub fn section_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .envs
            .iter()
            .map(|e| e.name.clone())
            .filter(|n| {
                self.overrides.get(n).is_some_and(|m| !m.is_empty())
                    || self
                        .sections
                        .iter()
                        .any(|s| rigel_model::connection::same_env(s, n))
            })
            .collect();
        for (n, m) in &self.overrides {
            if !m.is_empty() && !v.contains(n) {
                v.push(n.clone());
            }
        }
        v
    }

    /// Read every input into the shown tab's values.
    pub fn commit(&mut self, inputs: &HashMap<K, Entity<InputState>>, cx: &gpui::App) {
        for (k, i) in inputs {
            self.put(*k, i.read(cx).value().to_string());
        }
    }

    /// Put the shown tab's values into the inputs. On an environment tab an inherited field
    /// is empty with the Default value as its (greyed) placeholder; `hint` gives the
    /// Default tab's placeholders. Fields in `skip` keep their input as is.
    pub fn load<V: 'static>(
        &self,
        inputs: &HashMap<K, Entity<InputState>>,
        hint: &dyn Fn(K) -> String,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        for (k, i) in inputs {
            let (value, ph) = match &self.tab {
                None => (self.default_of(*k), hint(*k)),
                Some(e) => {
                    let inherited = self.default_of(*k);
                    (
                        self.override_of(e, *k).unwrap_or_default().to_owned(),
                        if inherited.trim().is_empty() {
                            format!("{} (not set in Default)", hint(*k))
                        } else {
                            inherited
                        },
                    )
                }
            };
            i.update(cx, |i, cx| {
                i.set_value(value, window, cx);
                i.set_placeholder(ph, window, cx);
            });
        }
    }

    /// Switch to `to`: keep what the inputs hold for the old tab, then show the new one.
    pub fn switch<V: 'static>(
        &mut self,
        to: Option<String>,
        inputs: &HashMap<K, Entity<InputState>>,
        hint: &dyn Fn(K) -> String,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        self.commit(inputs, cx);
        self.tab = to.map(|e| self.key(&e));
        if let Some(e) = &self.tab
            && !self.envs.iter().any(|x| x.name == *e)
        {
            self.envs.push(EnvTab {
                name: e.clone(),
                production: rigel_model::env::is_production(e, false),
            });
        }
        self.load(inputs, hint, window, cx);
    }

    /// "Reset to default" on the shown tab: forget the override, show the inherited value.
    pub fn reset<V: 'static>(
        &mut self,
        k: K,
        input: Option<&Entity<InputState>>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(e) = self.tab.clone() else {
            return;
        };
        let key = self.key(&e);
        if let Some(m) = self.overrides.get_mut(&key) {
            m.remove(&k);
        }
        if let Some(i) = input {
            i.update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    /// "+ environment": add (or show) an environment tab named `name`.
    pub fn add_env(&mut self, name: &str) -> Option<String> {
        let name = name.trim();
        if !rigel_model::connection::valid_name(name) || name.is_empty() {
            return None;
        }
        let key = self.key(name);
        if !self.envs.iter().any(|e| e.name == key) {
            self.envs.push(EnvTab {
                name: key.clone(),
                production: rigel_model::env::is_production(&key, false),
            });
        }
        if !self.sections.contains(&key) {
            self.sections.push(key.clone());
        }
        Some(key)
    }

    /// The production flag of the shown tab.
    pub fn tab_production(&self) -> bool {
        self.tab
            .as_deref()
            .and_then(|t| self.envs.iter().find(|e| e.name == t))
            .is_some_and(|e| e.production)
    }
}

/// The tab strip: `Default`, one tab per environment (the active environment first, the
/// production colour on production tabs, a "not set up" dot where `complete` says so) and
/// `+ environment`. `id` prefixes every selector: `<id>-tab-default`, `<id>-tab-<slug>`,
/// `<id>-tab-add`.
#[allow(clippy::too_many_arguments)]
pub fn strip<V: 'static>(
    id: &str,
    tabs: &EnvTabs<impl Copy + Eq + Hash>,
    active_env: Option<&str>,
    complete: &dyn Fn(Option<&str>) -> bool,
    p: Palette,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, Option<String>, &mut Window, &mut Context<V>) + Clone + 'static,
    add: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    let prod = p.c(p.err);
    let tab = |sel: String, label: String, on: bool, production: bool, ok: bool| {
        crate::ui::id_div(gpui::SharedString::from(sel))
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(26.))
            .px(s(10.))
            .rounded_t(s(radius::M))
            .cursor_pointer()
            .tab_index(0)
            .text_size(s(font::S))
            .border_b_2()
            .border_color(if on {
                if production { prod } else { p.c(p.accent) }
            } else {
                gpui::transparent_black()
            })
            .text_color(if production {
                prod
            } else if on {
                p.c(p.text)
            } else {
                p.c(p.muted)
            })
            .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
            .hover(move |st| st.bg(p.c(p.raised)))
            .when(production, |d| {
                d.child(div().size(s(6.)).rounded_full().bg(prod))
            })
            .child(label)
            .when(!ok, |d| {
                d.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("not set up"),
                )
            })
    };
    let mut row = div()
        .id(gpui::SharedString::from(format!("{id}-tabs")))
        .flex()
        .flex_wrap()
        .items_end()
        .gap(s(2.))
        .border_b_1()
        .border_color(p.c(p.border));
    let on_default = tabs.tab.is_none();
    let pk = pick.clone();
    row = row.child(
        tab(
            format!("{id}-tab-default"),
            "Default".into(),
            on_default,
            false,
            true,
        )
        .tooltip(crate::ui::tip(
            "Values every environment uses unless its own tab overrides them",
        ))
        .on_click(cx.listener(move |v, _, w, cx| pk(v, None, w, cx))),
    );
    let mut envs: Vec<&EnvTab> = tabs.envs.iter().collect();
    if let Some(a) = active_env {
        envs.sort_by_key(|e| !rigel_model::connection::same_env(&e.name, a));
    }
    for e in envs {
        let name = e.name.clone();
        let on = tabs.tab.as_deref() == Some(name.as_str());
        let pk = pick.clone();
        let tip = if e.production {
            format!(
                "Values in {name} (production: read-only unless allowed here; writes ask first)"
            )
        } else {
            format!("Values in {name}: only what differs from Default")
        };
        row = row.child(
            tab(
                format!("{id}-tab-{}", slug(&name)),
                name.clone(),
                on,
                e.production,
                complete(Some(&name)),
            )
            .tooltip(crate::ui::tip(tip))
            .on_click(cx.listener(move |v, _, w, cx| pk(v, Some(name.clone()), w, cx))),
        );
    }
    row = row.child(
        crate::ui::id_div(gpui::SharedString::from(format!("{id}-tab-add")))
            .flex()
            .items_center()
            .h(s(26.))
            .px(s(10.))
            .cursor_pointer()
            .tab_index(0)
            .text_size(s(font::S))
            .text_color(p.c(p.accent))
            .hover(move |st| st.bg(p.c(p.raised)))
            .tooltip(crate::ui::tip("Add an environment with its own values"))
            .child("+ environment")
            .on_click(cx.listener(move |v, _, w, cx| add(v, w, cx))),
    );
    row.into_any_element()
}

/// A field label: bold with "Reset to default" when the shown environment tab overrides
/// it, plain otherwise. `sel` is the reset link's selector.
pub fn label<V: 'static>(
    text: &str,
    overridden: bool,
    sel: String,
    p: Palette,
    cx: &mut Context<V>,
    reset: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    div()
        .w(s(130.))
        .flex_none()
        .flex()
        .flex_col()
        .gap(s(1.))
        .child(
            div()
                .text_size(s(font::S))
                .when(overridden, |d| {
                    d.font_weight(FontWeight::BOLD).text_color(p.c(p.text))
                })
                .when(!overridden, |d| d.text_color(p.c(p.muted)))
                .child(text.to_owned()),
        )
        .when(overridden, |d| {
            d.child(
                crate::ui::id_div(gpui::SharedString::from(sel))
                    .cursor_pointer()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.accent))
                    .hover(|st| st.underline())
                    .child("Reset to default")
                    .on_click(cx.listener(move |v, _, w, cx| reset(v, w, cx))),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum F {
        Host,
        Port,
    }

    fn tabs() -> EnvTabs<F> {
        let mut t = EnvTabs::new(vec![
            EnvTab {
                name: "dev".into(),
                production: false,
            },
            EnvTab {
                name: "prod".into(),
                production: true,
            },
        ]);
        t.put(F::Port, "5432".into());
        t
    }

    #[test]
    fn values_inherit_and_override() {
        let mut t = tabs();
        t.tab = Some("prod".into());
        t.put(F::Host, "prod-db".into());
        t.put(F::Port, "  ".into());
        assert!(
            t.override_of("prod", F::Host).is_some() && t.override_of("prod", F::Port).is_none()
        );
        assert_eq!(t.value_in(Some("prod"), F::Host), "prod-db");
        assert_eq!(t.value_in(Some("prod"), F::Port), "5432");
        assert_eq!(t.value_in(Some("dev"), F::Host), "");
        assert_eq!(t.value_in(None, F::Port), "5432");
        assert_eq!(t.section_names(), ["prod"]);
        assert!(t.tab_production());
    }

    #[test]
    fn added_environments_have_a_section() {
        let mut t = tabs();
        assert_eq!(t.add_env(" qa "), Some("qa".into()));
        assert_eq!(t.add_env("../x"), None);
        assert_eq!(t.section_names(), ["qa"]);
        assert_eq!(t.envs.len(), 3);
        // Case-insensitive: the listed spelling wins.
        assert_eq!(t.add_env("DEV"), Some("dev".into()));
        assert_eq!(slug("EU Prod"), "eu-prod");
    }
}
