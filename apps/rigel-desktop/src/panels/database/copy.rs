//! "Copy from another collection…" in the New connection form: connections of the user's
//! recent collections, read off the UI thread. Picking one fills the form; credentials are
//! never copied, and nothing connects before Save.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, Window, div};
use rigel_db::ConnectionConfig;

use super::model::{self, EnvInfo, Field};
use super::{DatabaseView, Level};
use crate::exec::runtime;
use crate::theme::{Palette, font, radius, s};

/// Hint in the credential fields of a copied connection.
pub const COPY_HINT: &str = "Enter it for this collection; it's stored in your keychain";

/// The user's recent collections (set by the app; read when the picker opens).
#[derive(Default)]
pub struct RecentCollections(pub Vec<PathBuf>);

impl gpui::Global for RecentCollections {}

/// Remember the recent collections the picker lists.
pub fn set_recent(cx: &mut gpui::App, recent: &[PathBuf]) {
    let same = cx
        .try_global::<RecentCollections>()
        .is_some_and(|r| r.0 == recent);
    if !same {
        cx.set_global(RecentCollections(recent.to_vec()));
    }
}

/// One connection of another collection.
#[derive(Clone)]
pub struct Source {
    /// Its display name (from `rigel.toml`, else the folder name).
    pub collection: String,
    /// Connection name (file stem).
    pub name: String,
    /// Its file.
    pub config: ConnectionConfig,
    /// The other collection's environments (plain variables only, never secrets).
    pub envs: Vec<EnvInfo>,
}

/// What the picker shows.
pub(super) struct Picker {
    /// Still reading.
    pub loading: bool,
    /// Connections found.
    pub items: Vec<Source>,
    /// This collection's environments (read with the sources).
    pub here_envs: Vec<EnvInfo>,
}

fn canon(p: &Path) -> PathBuf {
    rigel_model::portable::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Display name of the collection at `root`.
pub fn collection_name(root: &Path) -> String {
    std::fs::read_to_string(root.join(rigel_model::fs::COLLECTION_FILE))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("name").and_then(|v| v.as_str()).map(str::to_owned))
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// Database connections of `recent` collections (blocking). Missing or unreadable roots and
/// the current collection are skipped.
pub fn load_sources(recent: &[PathBuf], current: &Path) -> Vec<Source> {
    let here = canon(current);
    let mut seen = vec![here];
    let mut out = Vec::new();
    for root in recent {
        let c = canon(root);
        if seen.contains(&c) || !root.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            continue;
        }
        seen.push(c);
        let Ok(list) = rigel_db::list_connections(&crate::project_ui::conns(root)) else {
            continue;
        };
        let list: Vec<_> = list
            .into_iter()
            .filter(|(_, c)| model::is_db_kind(&c.kind))
            .collect();
        if list.is_empty() {
            continue;
        }
        let collection = collection_name(root);
        let envs = super::conn::load_envs(root);
        for (name, config) in list {
            out.push(Source {
                collection: collection.clone(),
                name,
                config,
                envs: envs.clone(),
            });
        }
    }
    out
}

/// `name`, or `<name>-2`, `<name>-3`… when this collection already has it.
pub fn free_name(name: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == name) {
        return name.to_owned();
    }
    let mut n = 2;
    loop {
        let cand = format!("{name}-{n}");
        if !taken.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// Environment tags for the copy: the source's tags that exist here; if none match (and the
/// source had tags), the active environment. Untagged stays untagged (everywhere).
pub fn pick_envs(src: &[String], here: &[String], active: Option<&str>) -> Vec<String> {
    if src.is_empty() {
        return Vec::new();
    }
    let kept: Vec<String> = here.iter().filter(|e| src.contains(e)).cloned().collect();
    if !kept.is_empty() {
        return kept;
    }
    active.map(|a| vec![a.to_owned()]).unwrap_or_default()
}

/// The copy keeps settings the form does not show (TLS, SSH, limits, options) but no
/// credentials and no environment tags (the form sets those).
pub fn base_config(c: &ConnectionConfig) -> ConnectionConfig {
    let mut b = c.clone();
    b.user = None;
    b.user_var = None;
    b.password_var = None;
    b.url_var = None;
    b.environments.clear();
    b
}

impl DatabaseView {
    /// "Copy from another collection…": read the recent collections' connections.
    pub(super) fn open_copy_picker(&mut self, cx: &mut Context<Self>) {
        if self.copy.is_some() {
            self.copy = None;
            cx.notify();
            return;
        }
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let recent = cx
            .try_global::<RecentCollections>()
            .map(|r| r.0.clone())
            .unwrap_or_default();
        self.copy = Some(Picker {
            loading: true,
            items: Vec::new(),
            here_envs: Vec::new(),
        });
        let job = runtime()
            .spawn_blocking(move || (load_sources(&recent, &root), super::conn::load_envs(&root)));
        cx.spawn(async move |this, cx| {
            let Ok((items, here_envs)) = job.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(p) = &mut this.copy {
                    p.loading = false;
                    p.items = items;
                    p.here_envs = here_envs;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Fill the New connection form from picker entry `ix`. Credentials stay empty.
    pub(super) fn fill_from_copy(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.copy.take() else {
            return;
        };
        let Some(src) = p.items.get(ix).cloned() else {
            return;
        };
        let taken: Vec<String> = self.conns.iter().map(|(n, _)| n.clone()).collect();
        let name = free_name(&src.name, &taken);
        // A renamed copy gets its own generated variable names (no clash with the
        // connection that already has the name); `pairs` maps them back to the source's.
        let (renamed_cfg, pairs) = super::carry::renamed(&src.config, &src.name, &name);
        let cfg = &renamed_cfg;
        let source_var = |v: &str| {
            pairs
                .iter()
                .find(|(_, n)| n == v)
                .map_or_else(|| v.to_owned(), |(o, _)| o.clone())
        };
        let sqlite = cfg.kind == "sqlite";
        let opt = |k: &str| cfg.options.get(k).cloned().unwrap_or_default();
        let port = match &cfg.port {
            Some(rigel_db::config::PortValue::Num(n)) => n.to_string(),
            Some(rigel_db::config::PortValue::Text(t)) => t.clone(),
            None => String::new(),
        };
        let mut values = [
            (Field::Name, name.clone()),
            (Field::Host, cfg.host.clone().unwrap_or_default()),
            (Field::Port, port),
            (
                Field::Database,
                if sqlite {
                    String::new()
                } else {
                    cfg.database.clone().unwrap_or_default()
                },
            ),
            (
                Field::File,
                if sqlite {
                    cfg.database.clone().unwrap_or_default()
                } else {
                    String::new()
                },
            ),
            (Field::User, String::new()),
            (Field::Password, String::new()),
            (Field::Url, String::new()),
            (Field::Region, opt("region")),
            (Field::Endpoint, opt("endpoint")),
            (Field::Profile, opt("profile")),
        ];
        let here: Vec<String> = p.here_envs.iter().map(|e| e.name.clone()).collect();
        let environments = pick_envs(&cfg.environments, &here, self.env_name());
        let Some(fi) = &mut self.form else {
            return;
        };
        fi.kind = cfg.kind.clone();
        fi.use_url = cfg.url_var.is_some() && model::offers_url(&cfg.kind);
        fi.existing_secret = false;
        fi.error = None;
        fi.envs = p.here_envs.clone();
        fi.environments = environments;
        fi.base = Some(base_config(cfg));
        fi.copied_from = Some(src.collection.clone());
        // Default values and the source's per-environment sections (ADR 0027); never
        // credentials.
        let mut tabs: crate::widgets::env_tabs::EnvTabs<Field> =
            crate::widgets::env_tabs::EnvTabs::new(
                p.here_envs
                    .iter()
                    .map(|e| crate::widgets::env_tabs::EnvTab {
                        name: e.name.clone(),
                        production: e.production,
                    })
                    .collect(),
            );
        for (f, v) in &values {
            tabs.defaults.insert(*f, v.clone());
        }
        // A legacy `{{variable}}` value becomes per-environment values: the source's
        // environment of the same name (plain variables only: secrets are never read).
        let mut legacy = Vec::new();
        for (f, v) in values.iter_mut() {
            let Some(var) = model::whole_ref(v).map(str::to_owned) else {
                continue;
            };
            let o = source_var(&var);
            for here in &p.here_envs {
                let found = src
                    .envs
                    .iter()
                    .find(|e| rigel_model::connection::same_env(&e.name, &here.name))
                    .and_then(|e| e.vars.iter().find(|(k, _)| *k == o))
                    .map(|(_, val)| val.clone());
                if let Some(val) = found {
                    legacy.push((here.name.clone(), *f, val));
                }
            }
            v.clear();
            tabs.defaults.insert(*f, String::new());
        }
        for (env, f, val) in legacy {
            if let Some(key) = tabs.add_env(&env) {
                tabs.overrides.entry(key).or_default().insert(f, val);
            }
        }
        // Only environments this collection has (like the legacy tag).
        for env in cfg.env.keys().filter(|e| {
            p.here_envs
                .iter()
                .any(|h| rigel_model::connection::same_env(&h.name, e))
        }) {
            if let Some(key) = tabs.add_env(env) {
                tabs.overrides
                    .entry(key)
                    .or_default()
                    .extend(model::section_values(cfg, env));
            }
        }
        fi.tabs = tabs;
        for (f, v) in values {
            if let Some(i) = fi.input(f).cloned() {
                i.update(cx, |i, cx| i.set_value(v, window, cx));
            }
        }
        self.sync_form_hints(window, cx);
        self.set_status(
            format!(
                "Copied {} from {}. Enter the credentials for this collection, then Save",
                src.name, src.collection
            ),
            Level::Info,
        );
        cx.notify();
    }

    /// The picker under the form's title.
    pub(super) fn copy_picker_el(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pk = self.copy.as_ref()?;
        let mut list = div()
            .id("db-copy-picker")
            .flex()
            .flex_col()
            .gap(s(2.))
            .p(s(6.))
            .max_h(s(260.))
            .overflow_y_scroll()
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel));
        if pk.loading {
            list = list.child(
                div()
                    .p(s(6.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Reading your recent collections…"),
            );
        } else if pk.items.is_empty() {
            list = list.child(
                div()
                    .p(s(6.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("No database connections in your recent collections."),
            );
        }
        for (ix, it) in pk.items.iter().enumerate() {
            list = list.child(
                crate::ui::id_div(("db-copy-item", ix))
                    .flex()
                    .flex_col()
                    .px(s(8.))
                    .py(s(5.))
                    .rounded(s(radius::S))
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |t, _, w, cx| t.fill_from_copy(ix, w, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(it.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(it.config.kind.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.muted))
                            .child(format!("from {}", it.collection)),
                    ),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(4.))
                .child(div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                    "Settings and environment values are copied; user names, passwords \
                             and URLs never are.",
                ))
                .child(list)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_environment_tags() {
        assert_eq!(free_name("pg", &[]), "pg");
        assert_eq!(free_name("pg", &["pg".into()]), "pg-2");
        assert_eq!(free_name("pg", &["pg".into(), "pg-2".into()]), "pg-3");
        let here = ["dev".to_owned(), "staging".to_owned()];
        assert_eq!(
            pick_envs(&["staging".into(), "prod".into()], &here, Some("dev")),
            ["staging"]
        );
        assert_eq!(pick_envs(&["prod".into()], &here, Some("dev")), ["dev"]);
        assert!(pick_envs(&[], &here, Some("dev")).is_empty());
    }
}
