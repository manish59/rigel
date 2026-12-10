//! Integrations tab: the collection's `storage/` and `observability/` connections and its
//! `browser.toml` (`pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`).
//!
//! Connection files are small TOML documents, like database connections. The tab lists them,
//! edits one at a time and validates it the way a run would load it before saving. Secrets are
//! never typed here: a `*_var` field names one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Entity, IntoElement, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_integrations::config::{self, BROWSER_FILE, FileKind, OBSERVABILITY_DIR, STORAGE_DIR};
use rigel_script::{VarMap, VariableScopes};

use crate::panels::protocols::conn_panel::{ConnEvent, ConnPanel};
use crate::panels::protocols::connections::Scope;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state};

/// One connection file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What it configures.
    pub kind: FileKind,
    /// Connection name (file stem), or `browser` for `browser.toml`.
    pub name: String,
    /// Path relative to the collection.
    pub rel: String,
}

impl Item {
    fn kind_label(&self) -> &'static str {
        match self.kind {
            FileKind::Storage => "Storage",
            FileKind::Observability => "Logs/traces",
            FileKind::Browser => "Browser",
        }
    }
}

/// Where the file of `item` lives: `browser.toml` in the collection at `root`, connections
/// in its project's `connections/` (ADR 0030).
fn path_of(root: &Path, kind: FileKind, rel: &str) -> PathBuf {
    match kind {
        FileKind::Browser => root.join(rel),
        _ => crate::project_ui::conns(root).join(rel),
    }
}

/// The connection files of the collection at `root`, grouped storage, observability, browser.
pub fn list(root: &Path) -> Vec<Item> {
    let mut out = vec![];
    let conns = crate::project_ui::conns(root);
    for (dir, kind) in [
        (STORAGE_DIR, FileKind::Storage),
        (OBSERVABILITY_DIR, FileKind::Observability),
    ] {
        for name in config::list_names(&conns, dir) {
            out.push(Item {
                kind,
                rel: format!("{dir}/{name}.toml"),
                name,
            });
        }
    }
    if root.join(BROWSER_FILE).is_file() {
        out.push(Item {
            kind: FileKind::Browser,
            name: "browser".into(),
            rel: BROWSER_FILE.into(),
        });
    }
    out
}

/// A name for a new file of `kind` that does not exist yet.
pub fn free_item(root: &Path, kind: FileKind) -> Item {
    match kind {
        FileKind::Browser => Item {
            kind,
            name: "browser".into(),
            rel: BROWSER_FILE.into(),
        },
        _ => {
            let (dir, base) = if kind == FileKind::Storage {
                (STORAGE_DIR, "store")
            } else {
                (OBSERVABILITY_DIR, "backend")
            };
            let mut n = 1;
            loop {
                let name = if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base}-{n}")
                };
                let rel = format!("{dir}/{name}.toml");
                if !path_of(root, kind, &rel).exists() {
                    return Item { kind, name, rel };
                }
                n += 1;
            }
        }
    }
}

/// Write `text` as the file of `item` after checking it loads.
pub fn save(root: &Path, item: &Item, text: &str) -> Result<(), String> {
    if !config::valid_name(&item.name) {
        return Err(format!("`{}` is not a valid connection name", item.name));
    }
    config::validate(item.kind, text)?;
    let path = path_of(root, item.kind, &item.rel);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Delete the file of `item`.
pub fn delete(root: &Path, item: &Item) -> Result<(), String> {
    std::fs::remove_file(path_of(root, item.kind, &item.rel)).map_err(|e| e.to_string())
}

/// The `pm.storage` / `pm.logs` / `pm.traces` / `pm.browser` service for a run of the
/// collection at `root`, or `None` when it has nothing configured. Call inside a tokio runtime.
pub fn service(
    root: &Path,
    environment: Option<&rigel_model::Environment>,
    overrides: &VarMap,
    run_id: &str,
) -> Option<Arc<rigel_integrations::Integrations>> {
    let root = rigel_model::portable::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !rigel_integrations::Integrations::configured(&root) {
        return None;
    }
    let mut vars = VariableScopes::default();
    if let Some(e) = environment {
        for v in e.variables.iter().filter(|v| v.enabled) {
            vars.environment.insert(v.key.clone(), v.value.clone());
        }
    }
    vars.environment.extend(overrides.clone());
    let env_name = environment.map(|e| e.name.clone());
    let (store, scope) = crate::panels::env::secrets::store_for(&root);
    Some(rigel_integrations::Integrations::new(
        rigel_integrations::config::Context {
            scope,
            artifacts_dir: root.join(".rigel").join("artifacts"),
            root,
            vars,
            // The shared rule: named like production, or coloured red.
            production: environment.is_some_and(rigel_model::env::is_production_env),
            environment: env_name,
            store: Some(store),
            allow_prod_writes: false,
            run_id: run_id.to_owned(),
            guard: None,
        },
    ))
}

/// The Integrations tab entity.
pub struct IntegrationsView {
    root: PathBuf,
    items: Vec<Item>,
    /// The item being edited (may be new and not on disk yet).
    current: Option<Item>,
    editor: Entity<InputState>,
    confirm_delete: bool,
    note: Option<(bool, String)>,
    /// The New storage connection form (fields per kind, environments, keychain password).
    storage_form: Entity<ConnPanel>,
    /// The New / Edit logs and traces connection form (same editor, ADR 0027).
    obs_form: Entity<ConnPanel>,
    _form_subs: [gpui::Subscription; 2],
}

impl IntegrationsView {
    /// The tab for the collection at `root`.
    /// Open the New storage connection form (tests).
    #[cfg(test)]
    pub fn open_storage_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.storage_form
            .update(cx, |f, cx| f.open_form("s3", window, cx));
    }

    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Pick a connection or add one")
        });
        let form =
            |family, kinds: Vec<&'static str>, window: &mut Window, cx: &mut Context<Self>| {
                let root = root.clone();
                cx.new(|cx| {
                    let mut c = ConnPanel::new(family, kinds, window, cx);
                    c.form_only = true;
                    c.set_scope(
                        Scope {
                            root: Some(root),
                            trusted: true,
                            ..Default::default()
                        },
                        cx,
                    );
                    c
                })
            };
        let storage_form = form(
            rigel_model::connection::Family::Storage,
            rigel_model::connection::STORAGE_KINDS.to_vec(),
            window,
            cx,
        );
        let obs_form = form(
            rigel_model::connection::Family::Observability,
            vec!["loki", "jaeger"],
            window,
            cx,
        );
        // Saved from a form: list again and show the file as it is now.
        let changed = |this: &mut Self,
                       _: &Entity<ConnPanel>,
                       ev: &ConnEvent,
                       window: &mut Window,
                       cx: &mut Context<Self>| {
            if *ev == ConnEvent::Changed {
                this.items = list(&this.root);
                if let Some(cur) = this.current.clone() {
                    this.open(cur, window, cx);
                }
                cx.notify();
            }
        };
        let subs = [
            cx.subscribe_in(&storage_form, window, changed),
            cx.subscribe_in(&obs_form, window, changed),
        ];
        let mut v = Self {
            storage_form,
            obs_form,
            _form_subs: subs,
            items: list(&root),
            root,
            current: None,
            editor,
            confirm_delete: false,
            note: None,
        };
        if let Some(first) = v.items.first().cloned() {
            v.open(first, window, cx);
        }
        v
    }

    fn open(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let text =
            std::fs::read_to_string(path_of(&self.root, item.kind, &item.rel)).unwrap_or_default();
        self.editor
            .update(cx, |st, cx| st.set_value(text, window, cx));
        self.current = Some(item);
        self.confirm_delete = false;
        self.note = None;
    }

    /// Open a storage or observability connection in the shared editor (Default and
    /// environment tabs).
    pub fn edit_in_form(
        &mut self,
        kind: FileKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = match kind {
            FileKind::Storage => &self.storage_form,
            FileKind::Observability => &self.obs_form,
            FileKind::Browser => return,
        };
        form.update(cx, |f, cx| f.open_edit(name, None, window, cx));
        cx.notify();
    }

    /// The storage and observability forms (tests).
    #[cfg(test)]
    pub fn forms(&self) -> (Entity<ConnPanel>, Entity<ConnPanel>) {
        (self.storage_form.clone(), self.obs_form.clone())
    }

    fn add(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        let item = free_item(&self.root, kind);
        self.editor.update(cx, |st, cx| {
            st.set_value(config::template(kind), window, cx)
        });
        self.current = Some(item);
        self.confirm_delete = false;
        self.note = Some((true, "New file: edit it, then Save.".into()));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.current.clone() else {
            return;
        };
        let text = self.editor.read(cx).value().to_string();
        self.note = Some(match save(&self.root, &item, &text) {
            Ok(()) => {
                self.items = list(&self.root);
                (true, format!("Saved {}", item.rel))
            }
            Err(e) => (false, e),
        });
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current.clone() else {
            return;
        };
        self.note = Some(match delete(&self.root, &item) {
            Ok(()) => (true, format!("Deleted {}", item.rel)),
            // A file that was never saved has nothing to delete.
            Err(_) if !path_of(&self.root, item.kind, &item.rel).exists() => {
                (true, "Discarded".into())
            }
            Err(e) => (false, e),
        });
        self.items = list(&self.root);
        self.current = None;
        self.confirm_delete = false;
        self.editor
            .update(cx, |st, cx| st.set_value("", window, cx));
        if let Some(first) = self.items.first().cloned() {
            let note = self.note.take();
            self.open(first, window, cx);
            self.note = note;
        }
    }
}

impl Render for IntegrationsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let cur = self.current.clone();
        let rows = self.items.iter().cloned().enumerate().map(|(i, it)| {
            let on = cur.as_ref().is_some_and(|c| c.rel == it.rel);
            let label_text = it.kind_label();
            let name = it.name.clone();
            crate::qa::idiv(("int-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(s(8.))
                .h(s(30.))
                .px(s(10.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S + 0.5))
                .when(on, |d| d.bg(p.c(p.raised)))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open(it.clone(), window, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .w(s(78.))
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(label_text),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.c(p.text))
                        .child(name),
                )
        });
        let list = crate::qa::idiv("int-list")
            .flex()
            .flex_col()
            .w(s(260.))
            .flex_none()
            .min_h_0()
            .overflow_y_scroll()
            .gap(s(2.))
            .children(rows)
            .when(self.items.is_empty() && cur.is_none(), |d| {
                d.child(empty_state(
                    "No connections yet",
                    "Add one to use pm.storage, pm.logs, pm.traces or pm.browser in scripts.",
                    p,
                ))
            });
        let confirm = self.confirm_delete;
        let editor = match &cur {
            Some(item) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(s(8.))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(item.rel.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .p(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .font_family(font::MONO)
                        .child(Input::new(&self.editor).appearance(false).bordered(false)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            button(
                                "int-save",
                                "Save",
                                None,
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save(cx);
                                cx.notify();
                            })),
                        )
                        .when(
                            matches!(item.kind, FileKind::Storage | FileKind::Observability),
                            |d| {
                                let (kind, name) = (item.kind, item.name.clone());
                                d.child(
                                    button(
                                        "int-edit-form",
                                        "Edit environments…",
                                        None,
                                        BtnKind::Secondary,
                                        BtnSize::Lg,
                                        false,
                                        p,
                                    )
                                    .tooltip(crate::ui::tip(
                                        "Open the connection editor: Default values and each \
                                         environment's overrides",
                                    ))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.edit_in_form(kind, &name, window, cx);
                                        },
                                    )),
                                )
                            },
                        )
                        .child(
                            button(
                                "int-del",
                                if confirm {
                                    "Click again to delete"
                                } else {
                                    "Delete"
                                },
                                None,
                                BtnKind::Danger,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    if this.confirm_delete {
                                        this.remove(window, cx);
                                    } else {
                                        this.confirm_delete = true;
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .children(self.note.clone().map(|(ok, n)| {
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(if ok { p.muted } else { p.err }))
                                .child(n)
                        })),
                ),
            None => div().flex_1().child(empty_state(
                "Nothing selected",
                "Pick a connection on the left, or add one above.",
                p,
            )),
        };
        // A form being filled takes the page: the list and editor below it were squeezed to
        // nothing and drawn over each other (owner report).
        let form_open =
            self.storage_form.read(cx).form_open() || self.obs_form.read(cx).form_open();
        crate::qa::idiv("int-page")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .p(s(14.))
            .gap(s(10.))
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Object storage (S3, MinIO, R2, GCS), log and trace backends (Loki, Elasticsearch, OpenSearch, Jaeger, Tempo) and the browser step. Credentials are named secrets (*_var), never written here."),
            )
            .child(div().flex_none().child(self.storage_form.clone()))
            .child(div().flex_none().child(self.obs_form.clone()))
            .when(!form_open, |d| d.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button("int-new-s", "New storage connection", Some("plus"), BtnKind::Primary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.storage_form
                                    .update(cx, |f, cx| f.open_form("s3", window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        button("int-add-s", "Storage file", Some("plus"), BtnKind::Secondary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add(FileKind::Storage, window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        button("int-new-o", "New logs / traces connection", Some("plus"), BtnKind::Secondary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.obs_form
                                    .update(cx, |f, cx| f.open_form("loki", window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        button("int-add-o", "Logs / traces file", Some("plus"), BtnKind::Secondary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add(FileKind::Observability, window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        button("int-add-b", "Browser settings", Some("plus"), BtnKind::Secondary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add(FileKind::Browser, window, cx);
                                cx.notify();
                            })),
                    ),
            ))
            .when(!form_open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h(s(320.))
                        .gap(s(14.))
                        .child(list)
                        .child(editor),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(
                            "Scripts: pm.storage.get(…), pm.logs.expectLine(…), \
                             pm.traces.expectSpan(…), pm.browser.open(…)",
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_saves_validates_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(list(root).is_empty());

        let store = free_item(root, FileKind::Storage);
        assert_eq!(store.rel, "storage/store.toml");
        save(root, &store, config::template(FileKind::Storage)).unwrap();
        let obs = free_item(root, FileKind::Observability);
        save(root, &obs, config::template(FileKind::Observability)).unwrap();
        let b = free_item(root, FileKind::Browser);
        save(root, &b, config::template(FileKind::Browser)).unwrap();

        let items = list(root);
        assert_eq!(
            items.iter().map(|i| i.rel.as_str()).collect::<Vec<_>>(),
            [
                "storage/store.toml",
                "observability/backend.toml",
                "browser.toml"
            ]
        );
        // A second storage connection gets the next free name.
        assert_eq!(free_item(root, FileKind::Storage).name, "store-2");

        // What was written loads the way a run loads it.
        let conns = crate::project_ui::conns(root);
        assert!(config::load_storage(&conns, "store").is_ok());
        assert!(config::load_observability(&conns, "backend").is_ok());
        assert!(config::load_browser(root).unwrap().enabled);

        delete(root, &items[0]).unwrap();
        assert_eq!(list(root).len(), 2);
    }

    #[test]
    fn invalid_files_are_refused_before_they_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let item = free_item(dir.path(), FileKind::Storage);
        let e = save(
            dir.path(),
            &item,
            "kind = \"minio\"\nsecret = \"hunter2\"\n",
        )
        .unwrap_err();
        // A literal secret is refused before anything else (SEC-19).
        assert!(
            e.contains("literal secret") && e.contains("secret_var"),
            "{e}"
        );
        assert!(!dir.path().join("storage").exists());
        let bad = Item {
            name: "../x".into(),
            ..item
        };
        assert!(save(dir.path(), &bad, config::template(FileKind::Storage)).is_err());
    }

    #[test]
    fn a_run_gets_a_service_only_when_something_is_configured() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _g = rt.enter();
        assert!(service(dir.path(), None, &VarMap::new(), "r").is_none());
        let b = free_item(dir.path(), FileKind::Browser);
        save(dir.path(), &b, config::template(FileKind::Browser)).unwrap();
        assert!(service(dir.path(), None, &VarMap::new(), "r").is_some());
    }
}
