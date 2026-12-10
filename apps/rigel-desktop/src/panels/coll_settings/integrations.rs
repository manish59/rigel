//! Connections tab: the collection's `storage/` and `observability/` connections and its
//! `browser.toml` (`pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`), grouped by what a
//! test uses them for: Storage, Logs & traces, Browser.
//!
//! Connection files are small TOML documents, like database connections. Each group lists
//! its own, adds one through the shared connection form (raw-file editing is the secondary
//! path) and validates a file the way a run would load it before saving. Secrets are never
//! written here: a `*_var` field names one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, FontWeight, IntoElement, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_integrations::config::{self, BROWSER_FILE, FileKind, OBSERVABILITY_DIR, STORAGE_DIR};
use rigel_model::connection::Family;
use rigel_script::{VarMap, VariableScopes};

use crate::panels::protocols::conn_panel::{ConnEvent, ConnPanel};
use crate::panels::protocols::connections::{self, Scope};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, settings_card, settings_group};

/// One connection file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What it configures.
    pub kind: FileKind,
    /// Connection name (file stem), or `browser` for `browser.toml`.
    pub name: String,
    /// Path relative to the collection.
    pub rel: String,
    /// The file's `kind` (`minio`, `loki`, …); empty for `browser.toml` or an unreadable file.
    pub sub: String,
}

impl Item {
    /// The connection family of a storage or observability item.
    fn family(&self) -> Option<Family> {
        match self.kind {
            FileKind::Storage => Some(Family::Storage),
            FileKind::Observability => Some(Family::Observability),
            FileKind::Browser => None,
        }
    }

    /// Whether the connection form can edit this file (its kind is one the form offers).
    pub fn form_editable(&self) -> bool {
        self.family().is_some_and(|f| {
            connections::form_kinds(f)
                .iter()
                .any(|(_, k)| *k == self.sub)
        })
    }
}

/// How a connection kind is written for people (`minio` → `MinIO`).
pub fn kind_caption(kind: &str) -> String {
    match kind {
        "s3" => "S3",
        "minio" => "MinIO",
        "r2" => "R2",
        "gcs" => "GCS",
        "loki" => "Loki",
        "elasticsearch" => "Elasticsearch",
        "opensearch" => "OpenSearch",
        "jaeger" => "Jaeger",
        "tempo" => "Tempo",
        other => other,
    }
    .to_owned()
}

/// Where the file of `item` lives: `browser.toml` in the collection at `root`, connections
/// in its project's `connections/` (ADR 0030).
fn path_of(root: &Path, kind: FileKind, rel: &str) -> PathBuf {
    match kind {
        FileKind::Browser => root.join(rel),
        _ => crate::project_ui::conns(root).join(rel),
    }
}

/// The `kind = "…"` of the connection file at `path` (empty when it has none).
fn file_kind(path: &Path) -> String {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| {
            t.get("kind")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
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
            let rel = format!("{dir}/{name}.toml");
            out.push(Item {
                kind,
                sub: file_kind(&conns.join(&rel)),
                rel,
                name,
            });
        }
    }
    if root.join(BROWSER_FILE).is_file() {
        out.push(Item {
            kind: FileKind::Browser,
            name: "browser".into(),
            rel: BROWSER_FILE.into(),
            sub: String::new(),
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
            sub: String::new(),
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
                    return Item {
                        kind,
                        name,
                        rel,
                        sub: String::new(),
                    };
                }
                n += 1;
            }
        }
    }
}

/// Write `text` as the file of `item` after checking it loads and holds no literal secret.
/// `create`: the file is new, so a connection of that name in the group is refused rather
/// than overwritten.
pub fn save(root: &Path, item: &Item, text: &str, create: bool) -> Result<(), String> {
    if !config::valid_name(&item.name) {
        return Err(format!("`{}` is not a valid connection name", item.name));
    }
    let path = path_of(root, item.kind, &item.rel);
    if create && path.exists() {
        return Err(match item.kind {
            FileKind::Browser => "Browser settings already exist: edit them instead".into(),
            _ => format!(
                "A connection named `{}` already exists in this group",
                item.name
            ),
        });
    }
    config::validate(item.kind, text)?;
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

/// What a group of the Connections page says: its title, purpose, empty state and buttons.
#[derive(Debug, Clone, Copy)]
pub struct GroupText {
    /// Short key used in element ids (`s`, `o`, `b`).
    pub key: &'static str,
    /// Section title.
    pub title: &'static str,
    /// One plain line: what a test uses it for, then the products it covers.
    pub purpose: &'static str,
    /// The one line shown when the group has nothing.
    pub empty: &'static str,
    /// The primary add button.
    pub add: &'static str,
    /// The secondary "write the file" action (`None`: the file is the only editor).
    pub file: Option<&'static str>,
}

/// The wording of the group for `kind`.
pub fn group_text(kind: FileKind) -> GroupText {
    match kind {
        FileKind::Storage => GroupText {
            key: "s",
            title: "Storage",
            purpose: "Check the files your app uploads. S3, MinIO, R2 or Google Cloud Storage.",
            empty: "No storage connections yet.",
            add: "Add storage connection",
            file: Some("Write the file instead"),
        },
        FileKind::Observability => GroupText {
            key: "o",
            title: "Logs & traces",
            purpose: "Check what your app logged or traced during a test. Loki, \
                      Elasticsearch, OpenSearch, Jaeger or Tempo.",
            empty: "No log or trace connections yet.",
            add: "Add logs / traces connection",
            file: Some("Write the file instead (Elasticsearch, OpenSearch, Tempo)"),
        },
        FileKind::Browser => GroupText {
            key: "b",
            title: "Browser",
            purpose: "Drive a browser as a step in a test: open a page, click, type, check.",
            empty: "Browser steps are off.",
            add: "Turn on browser steps",
            file: None,
        },
    }
}

/// The short script a test uses a group with, naming the group's first connection (or a
/// placeholder). Only `pm.*` calls that exist in the script API.
pub fn snippet(kind: FileKind, items: &[Item]) -> String {
    let first = |pred: &dyn Fn(&Item) -> bool| items.iter().find(|i| i.kind == kind && pred(i));
    match kind {
        FileKind::Storage => {
            let name = first(&|_| true).map_or("files", |i| i.name.as_str());
            format!(
                "const file = await pm.storage.get(\"{name}\", \"uploads\", \"avatars/42.png\");\n\
                 pm.expect(file.size).to.be.above(0);"
            )
        }
        FileKind::Observability => {
            let logs =
                first(&|i| matches!(i.sub.as_str(), "loki" | "elasticsearch" | "opensearch"));
            let traces = first(&|i| matches!(i.sub.as_str(), "jaeger" | "tempo"));
            let log_name = logs.map_or("logs", |i| i.name.as_str());
            // Loki needs a LogQL selector; the others search every line.
            let log_line = if logs.is_none_or(|i| i.sub == "loki") {
                format!(
                    "await pm.logs.expectLine(\"{log_name}\", {{ query: '{{app=\"api\"}}', contains: \"order created\" }});"
                )
            } else {
                format!(
                    "await pm.logs.expectLine(\"{log_name}\", {{ contains: \"order created\" }});"
                )
            };
            let trace_name = traces.map_or("traces", |i| i.name.as_str());
            format!(
                "{log_line}\nawait pm.traces.expectSpan(\"{trace_name}\", {{ service: \"api\", traceId: \"current\" }});"
            )
        }
        FileKind::Browser => "await pm.browser.open(\"http://localhost:3000/login\");\n\
                              await pm.browser.fill(\"#email\", \"test@example.com\");\n\
                              await pm.browser.click(\"button[type=submit]\");\n\
                              await pm.browser.waitFor(\"/dashboard\");"
            .to_owned(),
    }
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

/// The groups of the page, in order.
const GROUPS: [FileKind; 3] = [
    FileKind::Storage,
    FileKind::Observability,
    FileKind::Browser,
];

/// The Connections tab entity.
pub struct IntegrationsView {
    root: PathBuf,
    items: Vec<Item>,
    /// The item being edited (may be new and not on disk yet).
    current: Option<Item>,
    /// `current` is a new file, not on disk yet.
    creating: bool,
    /// Show the raw file of `current` (always for the browser and kinds the form lacks).
    show_file: bool,
    editor: Entity<InputState>,
    confirm_delete: bool,
    note: Option<(bool, String)>,
    /// The group whose example was just copied.
    copied: Option<FileKind>,
    /// The New storage connection form (fields per kind, environments, keychain password).
    storage_form: Entity<ConnPanel>,
    /// The New / Edit logs and traces connection form (same editor, ADR 0027).
    obs_form: Entity<ConnPanel>,
    _form_subs: [gpui::Subscription; 2],
}

impl IntegrationsView {
    /// Open the New storage connection form (tests).
    #[cfg(test)]
    pub fn open_storage_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.storage_form
            .update(cx, |f, cx| f.open_form("s3", window, cx));
    }

    /// The tab for the collection at `root`.
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("The connection file")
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
            Family::Storage,
            rigel_model::connection::STORAGE_KINDS.to_vec(),
            window,
            cx,
        );
        let obs_form = form(Family::Observability, vec!["loki", "jaeger"], window, cx);
        // Saved from a form: list again and show the file as it is now.
        let changed = |this: &mut Self,
                       _: &Entity<ConnPanel>,
                       ev: &ConnEvent,
                       window: &mut Window,
                       cx: &mut Context<Self>| {
            if *ev == ConnEvent::Changed {
                this.items = list(&this.root);
                if let Some(cur) = this.current.clone()
                    && !this.creating
                {
                    let cur = this
                        .items
                        .iter()
                        .find(|i| i.rel == cur.rel)
                        .cloned()
                        .unwrap_or(cur);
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
            creating: false,
            show_file: false,
            editor,
            confirm_delete: false,
            note: None,
            copied: None,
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
        self.show_file = !item.form_editable();
        self.current = Some(item);
        self.creating = false;
        self.confirm_delete = false;
        self.note = None;
    }

    /// The connection form of `kind` (`None` for the browser).
    fn form_of(&self, kind: FileKind) -> Option<&Entity<ConnPanel>> {
        match kind {
            FileKind::Storage => Some(&self.storage_form),
            FileKind::Observability => Some(&self.obs_form),
            FileKind::Browser => None,
        }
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
        if let Some(form) = self.form_of(kind) {
            form.update(cx, |f, cx| f.open_edit(name, None, window, cx));
        }
        cx.notify();
    }

    /// Open the connection in the form and run its Test connection (nothing is saved).
    fn test_in_form(
        &mut self,
        kind: FileKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_in_form(kind, name, window, cx);
        if let Some(form) = self.form_of(kind) {
            form.update(cx, |f, cx| f.test_form(cx));
        }
    }

    /// The group's primary add: the connection form, or a new `browser.toml`.
    pub fn add_in_group(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        match kind {
            FileKind::Storage => self
                .storage_form
                .update(cx, |f, cx| f.open_form("s3", window, cx)),
            FileKind::Observability => self
                .obs_form
                .update(cx, |f, cx| f.open_form("loki", window, cx)),
            FileKind::Browser => self.add(kind, window, cx),
        }
        cx.notify();
    }

    /// The storage and observability forms (tests).
    #[cfg(test)]
    pub fn forms(&self) -> (Entity<ConnPanel>, Entity<ConnPanel>) {
        (self.storage_form.clone(), self.obs_form.clone())
    }

    /// The item being edited, whether it is new, and the status line (tests).
    #[cfg(test)]
    pub fn state(&self) -> (Option<Item>, bool, Option<(bool, String)>) {
        (self.current.clone(), self.creating, self.note.clone())
    }

    /// Replace the raw file text (tests).
    #[cfg(test)]
    pub fn set_file_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |st, cx| st.set_value(text.to_owned(), window, cx));
    }

    /// Start a new raw file of `kind` from its template.
    fn add(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        let item = free_item(&self.root, kind);
        self.editor.update(cx, |st, cx| {
            st.set_value(config::template(kind), window, cx)
        });
        self.current = Some(item);
        self.creating = true;
        self.show_file = true;
        self.confirm_delete = false;
        self.note = Some((true, "New file: edit it, then Save.".into()));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.current.clone() else {
            return;
        };
        let text = self.editor.read(cx).value().to_string();
        self.note = Some(match save(&self.root, &item, &text, self.creating) {
            Ok(()) => {
                self.items = list(&self.root);
                self.creating = false;
                self.current = Some(
                    self.items
                        .iter()
                        .find(|i| i.rel == item.rel)
                        .cloned()
                        .unwrap_or(item.clone()),
                );
                (true, format!("Saved {}", item.rel))
            }
            Err(e) => (false, e),
        });
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current.clone() else {
            return;
        };
        self.note = Some(if self.creating {
            (true, "Discarded".into())
        } else {
            match delete(&self.root, &item) {
                Ok(()) => (true, format!("Deleted {}", item.rel)),
                Err(e) => (false, e),
            }
        });
        self.items = list(&self.root);
        self.current = None;
        self.creating = false;
        self.confirm_delete = false;
        self.editor
            .update(cx, |st, cx| st.set_value("", window, cx));
        if let Some(first) = self.items.first().cloned() {
            let note = self.note.take();
            self.open(first, window, cx);
            self.note = note;
        }
    }

    /// One connection row; click to show its actions (or close them).
    fn row(
        &self,
        i: usize,
        it: &Item,
        on: bool,
        first: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let caption = match it.kind {
            FileKind::Browser => "browser.toml".to_owned(),
            _ if it.sub.is_empty() => "unknown kind".to_owned(),
            _ => kind_caption(&it.sub),
        };
        let title = match it.kind {
            FileKind::Browser => "Browser settings".to_owned(),
            _ => it.name.clone(),
        };
        let it = it.clone();
        crate::qa::idiv(("int-row", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .min_h(s(40.))
            .px(s(16.))
            .cursor_pointer()
            .when(!first, |d| d.border_t_1().border_color(p.c(p.hairline)))
            .when(on, |d| d.bg(p.c(p.raised)))
            .hover(move |h| h.bg(p.c(p.raised)))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.current.as_ref().is_some_and(|c| c.rel == it.rel) && !this.creating {
                    this.current = None;
                } else {
                    this.open(it.clone(), window, cx);
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(caption),
            )
    }

    /// The actions (and the raw file, when shown) of the item being edited.
    fn detail(&self, item: &Item, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let confirm = self.confirm_delete;
        let form = item.form_editable();
        let (kind, name) = (item.kind, item.name.clone());
        let edit = |label: &str, kind_: BtnKind, cx: &mut Context<Self>| {
            let name = name.clone();
            button(
                "int-edit-form",
                label,
                Some("pencil"),
                kind_,
                BtnSize::Md,
                false,
                p,
            )
            .tooltip(crate::ui::tip(
                "Open the connection form: Default values and each environment's overrides",
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.edit_in_form(kind, &name, window, cx);
            }))
        };
        let test = {
            let name = name.clone();
            button(
                "int-test",
                "Test connection",
                None,
                BtnKind::Secondary,
                BtnSize::Md,
                false,
                p,
            )
            .tooltip(crate::ui::tip(
                "Connect with the saved values; nothing is changed",
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.test_in_form(kind, &name, window, cx);
            }))
        };
        let del = button(
            "int-del",
            if self.creating {
                "Discard"
            } else if confirm {
                "Click again to delete"
            } else {
                "Delete"
            },
            None,
            BtnKind::Danger,
            BtnSize::Md,
            false,
            p,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            if this.confirm_delete || this.creating {
                this.remove(window, cx);
            } else {
                this.confirm_delete = true;
            }
            cx.notify();
        }));
        let note = self.note.clone().map(|(ok, n)| {
            crate::qa::idiv("int-note")
                .min_w_0()
                .text_size(s(font::S))
                .text_color(p.c(if ok { p.muted } else { p.err }))
                .child(n)
        });
        let actions = div().flex().flex_wrap().items_center().gap(s(8.));
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(8.))
            .px(s(16.))
            .py(s(12.))
            .border_t_1()
            .border_color(p.c(p.hairline))
            .bg(p.c(p.bg));
        if !self.show_file {
            return body.child(
                actions
                    .child(edit("Edit", BtnKind::Primary, cx))
                    .child(test)
                    .child(
                        button(
                            "int-file",
                            "Edit file",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_file = true;
                            cx.notify();
                        })),
                    )
                    .child(del)
                    .children(note),
            );
        }
        let path = match item.kind {
            FileKind::Browser => item.rel.clone(),
            _ => format!("connections/{}", item.rel),
        };
        body.child(
            div()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .font_family(font::MONO)
                .child(if self.creating {
                    format!("New file: {path}")
                } else {
                    path
                }),
        )
        .child(
            div()
                .h(s(200.))
                .p(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .font_family(font::MONO)
                .child(Input::new(&self.editor).appearance(false).bordered(false)),
        )
        .child(
            actions
                .child(
                    button(
                        "int-save",
                        "Save",
                        None,
                        BtnKind::Primary,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save(cx);
                        cx.notify();
                    })),
                )
                .when(form && !self.creating, |d| {
                    d.child(edit("Edit with the form", BtnKind::Secondary, cx))
                })
                .child(del)
                .children(note),
        )
    }

    /// One titled group: purpose, its connections (or its empty state), add, example.
    fn group(
        &self,
        kind: FileKind,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let g = group_text(kind);
        let cur = self.current.clone().filter(|c| c.kind == kind);
        let mut card = settings_card(p);
        let mut first = true;
        for (i, it) in self
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.kind == kind)
        {
            let on = cur.as_ref().is_some_and(|c| c.rel == it.rel) && !self.creating;
            card = card.child(self.row(i, it, on, first, p, cx));
            if on && let Some(c) = &cur {
                card = card.child(self.detail(c, p, cx));
            }
            first = false;
        }
        // A new file not saved yet sits at the end of its group.
        if self.creating
            && let Some(c) = &cur
        {
            card = card.child(self.detail(c, p, cx));
            first = false;
        }
        let add = button(
            format!("int-new-{}", g.key),
            g.add,
            Some("plus"),
            BtnKind::Primary,
            BtnSize::Md,
            false,
            p,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.add_in_group(kind, window, cx)));
        let file = g.file.map(|label| {
            button(
                format!("int-add-{}", g.key),
                label,
                None,
                BtnKind::Ghost,
                BtnSize::Md,
                false,
                p,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.add(kind, window, cx);
                cx.notify();
            }))
        });
        let adding_shown = !(kind == FileKind::Browser
            && (self.creating && cur.is_some() || self.items.iter().any(|i| i.kind == kind)));
        let add_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(8.))
            .when(adding_shown, |d| d.child(add))
            .children(file);
        let card = if first {
            // Empty: one line and the add button.
            card.child(
                crate::qa::idiv(format!("int-empty-{}", g.key))
                    .flex()
                    .flex_col()
                    .gap(s(10.))
                    .px(s(16.))
                    .py(s(14.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .text_color(p.c(p.muted))
                            .child(g.empty),
                    )
                    .child(add_row),
            )
        } else {
            card.child(
                div()
                    .px(s(16.))
                    .py(s(10.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .child(add_row),
            )
        };
        let text = snippet(kind, &self.items);
        let copied = self.copied == Some(kind);
        let example = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(6.))
            .p(s(10.))
            .rounded(s(radius::M))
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
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("In a test script"),
                    )
                    .child(
                        button(
                            format!("int-copy-{}", g.key),
                            if copied { "Copied" } else { "Copy" },
                            Some(if copied { "check" } else { "copy" }),
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click({
                            let text = text.clone();
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                this.copied = Some(kind);
                                cx.notify();
                            })
                        }),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .text_size(s(font::S))
                    .font_family(font::MONO)
                    .text_color(p.c(p.text))
                    .children(text.lines().map(|l| div().child(l.to_owned()))),
            );
        crate::qa::idiv(format!("int-group-{}", g.key))
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(8.))
            .child(settings_group(g.title, g.purpose, p))
            .child(card)
            .child(example)
    }
}

impl Render for IntegrationsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        // A form being filled takes the page: the groups below it were squeezed and drawn
        // over each other (owner report).
        let form_open =
            self.storage_form.read(cx).form_open() || self.obs_form.read(cx).form_open();
        let groups: Vec<_> = if form_open {
            vec![]
        } else {
            GROUPS.iter().map(|k| self.group(*k, p, cx)).collect()
        };
        // With nothing selected the status line (e.g. "Deleted …") has no row to sit under.
        let loose_note = self
            .note
            .clone()
            .filter(|_| self.current.is_none() && !form_open);
        crate::qa::idiv("int-page")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .p(s(14.))
            .gap(s(18.))
            .child(div().flex_none().child(self.storage_form.clone()))
            .child(div().flex_none().child(self.obs_form.clone()))
            .children(loose_note.map(|(ok, n)| {
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(if ok { p.muted } else { p.err }))
                    .child(n)
            }))
            .children(groups)
            .when(!form_open, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .font_weight(FontWeight::NORMAL)
                        .child(
                            "Passwords and keys are named secrets kept in the OS keychain, \
                             never written in these files.",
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
        save(root, &store, config::template(FileKind::Storage), true).unwrap();
        let obs = free_item(root, FileKind::Observability);
        save(root, &obs, config::template(FileKind::Observability), true).unwrap();
        let b = free_item(root, FileKind::Browser);
        save(root, &b, config::template(FileKind::Browser), true).unwrap();

        let items = list(root);
        assert_eq!(
            items.iter().map(|i| i.rel.as_str()).collect::<Vec<_>>(),
            [
                "storage/store.toml",
                "observability/backend.toml",
                "browser.toml"
            ]
        );
        // Each row knows its file's kind, so the group can say "MinIO" and offer the form.
        assert_eq!(
            items.iter().map(|i| i.sub.as_str()).collect::<Vec<_>>(),
            ["minio", "loki", ""]
        );
        assert!(items[0].form_editable() && items[1].form_editable());
        assert!(!items[2].form_editable());
        // A second storage connection gets the next free name.
        assert_eq!(free_item(root, FileKind::Storage).name, "store-2");

        // What was written loads the way a run loads it.
        let conns = crate::project_ui::conns(root);
        assert!(config::load_storage(&conns, "store").is_ok());
        assert!(config::load_observability(&conns, "backend").is_ok());
        assert!(config::load_browser(root).unwrap().enabled);

        // Editing an existing file overwrites it.
        save(root, &items[0], config::template(FileKind::Storage), false).unwrap();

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
            true,
        )
        .unwrap_err();
        // A literal secret is refused before anything else (SEC-19).
        assert!(
            e.contains("literal secret") && e.contains("secret_var"),
            "{e}"
        );
        assert!(
            !crate::project_ui::conns(dir.path())
                .join("storage")
                .exists()
        );
        let bad = Item {
            name: "../x".into(),
            ..item
        };
        assert!(save(dir.path(), &bad, config::template(FileKind::Storage), true).is_err());
    }

    #[test]
    fn a_new_file_never_overwrites_a_connection_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let item = free_item(root, FileKind::Observability);
        // Someone saved `backend` (e.g. through the form) after the new file was started.
        save(root, &item, config::template(FileKind::Observability), true).unwrap();
        let e = save(root, &item, "kind = \"jaeger\"\nurl = \"http://x\"\n", true).unwrap_err();
        assert!(e.contains("already exists"), "{e}");
        assert_eq!(list(root)[0].sub, "loki", "the first file is kept");
        // The same name in another group is fine: names are unique within a group.
        let s = Item {
            kind: FileKind::Storage,
            name: "backend".into(),
            rel: "storage/backend.toml".into(),
            sub: String::new(),
        };
        save(root, &s, config::template(FileKind::Storage), true).unwrap();
        // Browser settings exist once.
        let b = free_item(root, FileKind::Browser);
        save(root, &b, config::template(FileKind::Browser), true).unwrap();
        assert!(save(root, &b, config::template(FileKind::Browser), true).is_err());
    }

    /// Every `pm.<area>.<method>(` an example uses exists in the script API.
    #[test]
    fn examples_use_only_real_script_methods() {
        let api = include_str!("../../../../../crates/rigel-script/src/extras.js");
        let item = |kind, name: &str, sub: &str| Item {
            kind,
            name: name.into(),
            rel: String::new(),
            sub: sub.into(),
        };
        let sets = [
            vec![],
            vec![
                item(FileKind::Storage, "uploads-s3", "s3"),
                item(FileKind::Observability, "es", "elasticsearch"),
                item(FileKind::Observability, "jg", "jaeger"),
            ],
        ];
        for items in &sets {
            for kind in GROUPS {
                let text = snippet(kind, items);
                let mut calls = 0;
                for part in text.split("pm.").skip(1) {
                    let call: String = part
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '.')
                        .collect();
                    let Some((area, method)) = call.split_once('.') else {
                        continue;
                    };
                    if area == "expect" {
                        continue;
                    }
                    calls += 1;
                    assert!(
                        api.contains(&format!("const {area} = {{")),
                        "pm.{area} in {text}"
                    );
                    assert!(
                        api.contains(&format!("    {method}: (")),
                        "pm.{area}.{method} in {text}"
                    );
                }
                assert!(calls > 0, "{text}");
            }
        }
        // The examples name the group's own connections.
        let s = snippet(FileKind::Storage, &sets[1]);
        assert!(s.contains("\"uploads-s3\""), "{s}");
        let o = snippet(FileKind::Observability, &sets[1]);
        assert!(
            o.contains("expectLine(\"es\"") && o.contains("expectSpan(\"jg\""),
            "{o}"
        );
        // Loki needs a LogQL selector; Elasticsearch does not.
        assert!(!o.contains("query:"), "{o}");
        assert!(snippet(FileKind::Observability, &[]).contains("query: '{app=\"api\"}'"));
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
        save(dir.path(), &b, config::template(FileKind::Browser), true).unwrap();
        assert!(service(dir.path(), None, &VarMap::new(), "r").is_some());
    }
}
