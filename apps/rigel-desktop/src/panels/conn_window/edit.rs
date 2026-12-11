//! Adding and editing connections (ADR 0038): the New connection picker (one tab per group,
//! each listing its products), the shared connection forms (messaging, storage, logs &
//! traces; one set of values per connection) and the raw file editor (browser settings, and
//! storage / logs kinds the form does not offer). The sidebar opens this dialog.
//!
//! Nothing here connects. The raw file is checked the way a run loads it before it is
//! written: valid name, unique in its group, no literal secret (a `*_var` names one).

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::Input;
use rigel_integrations::config::{self, FileKind};
use rigel_model::connection::Family;

use super::groups::Group;
use super::list::Folder;
use super::{ConnWindow, ConnWindowEvent, Here};
use crate::exec::runtime;
use crate::panels::coll_settings::integrations::{self, Item};
use crate::panels::protocols::conn_panel::{ConnEvent, ConnPanel};
use crate::panels::protocols::connections::{self, Scope};
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, settings_group};

/// The connection forms the window opens (one per family).
pub struct Forms {
    /// Messaging (Kafka, AMQP, MQTT, NATS, Redis).
    pub msg: Entity<ConnPanel>,
    /// Storage (S3, MinIO, R2, GCS).
    pub storage: Entity<ConnPanel>,
    /// Logs & traces (Loki, Jaeger).
    pub obs: Entity<ConnPanel>,
}

impl Forms {
    /// The three forms, and subscriptions that list the window again after a save.
    pub fn new(
        window: &mut Window,
        cx: &mut Context<ConnWindow>,
    ) -> (Self, Vec<gpui::Subscription>) {
        let make = |family: Family, window: &mut Window, cx: &mut Context<ConnWindow>| {
            let kinds = connections::form_kinds(family)
                .iter()
                .map(|(_, k)| *k)
                .collect();
            cx.new(|cx| {
                let mut c = ConnPanel::new(family, kinds, window, cx);
                c.form_only = true;
                c
            })
        };
        let forms = Forms {
            msg: make(Family::Messaging, window, cx),
            storage: make(Family::Storage, window, cx),
            obs: make(Family::Observability, window, cx),
        };
        let subs = forms
            .all()
            .into_iter()
            .map(|f| {
                cx.subscribe(
                    &f,
                    |this: &mut ConnWindow, _, ev: &ConnEvent, cx| match ev {
                        // Only a finished save lists again (a failed one keeps the test results).
                        ConnEvent::Saved => {
                            this.picking = false;
                            this.reload(cx);
                            cx.emit(ConnWindowEvent::Editor(false));
                        }
                        // A form closed (Cancel) with nothing else open: the dialog goes too.
                        ConnEvent::Closed => {
                            if !this.picking
                                && this.file.is_none()
                                && this.compose.is_none()
                                && this.forms.open_form(cx).is_none()
                            {
                                cx.emit(ConnWindowEvent::Editor(false));
                            }
                        }
                        ConnEvent::Changed => {}
                    },
                )
            })
            .collect();
        (forms, subs)
    }

    fn all(&self) -> [Entity<ConnPanel>; 3] {
        [self.msg.clone(), self.storage.clone(), self.obs.clone()]
    }

    /// The form of `family`.
    pub fn of(&self, family: Family) -> &Entity<ConnPanel> {
        match family {
            Family::Messaging => &self.msg,
            Family::Storage => &self.storage,
            Family::Observability => &self.obs,
        }
    }

    /// Point every form at the open collection (nothing is listed: a form reads the files
    /// when it opens).
    pub fn set_scope(&self, here: Option<&Here>, cx: &mut Context<ConnWindow>) {
        let scope = Scope {
            root: here.map(|h| h.root.clone()),
            env: here.and_then(|h| h.env.clone()),
            production: false,
            trusted: here.is_none_or(|h| h.trusted),
            scopes: here.map(|h| h.scopes.clone()).unwrap_or_default(),
        };
        for f in self.all() {
            let scope = scope.clone();
            f.update(cx, |f, _| f.set_scope_lazy(scope));
        }
    }

    /// Close every form and clear its note.
    pub fn reset(&self, cx: &mut Context<ConnWindow>) {
        for f in self.all() {
            f.update(cx, |f, cx| f.reset(cx));
        }
    }

    /// Close every open form (its note stays).
    pub fn close_all(&self, cx: &mut Context<ConnWindow>) {
        for f in self.all() {
            if f.read(cx).form_open() {
                f.update(cx, |f, cx| f.close_form(cx));
            }
        }
    }

    /// The form being filled, if any.
    pub fn open_form(&self, cx: &gpui::App) -> Option<Entity<ConnPanel>> {
        self.all().into_iter().find(|f| f.read(cx).form_open())
    }
}

/// A raw connection file being edited.
pub struct FileEdit {
    /// The file (for a new storage / logs file the name comes from the Name field).
    pub item: Item,
    /// Not on disk yet.
    pub creating: bool,
    /// Delete was clicked once.
    pub confirm_delete: bool,
    /// A save or delete is running (off the UI thread).
    pub busy: bool,
    /// What is wrong with the name (shown under it).
    pub name_error: Option<String>,
    /// What is wrong with the file (shown under it).
    pub error: Option<String>,
}

/// Why a raw file was not written.
enum SaveFail {
    /// The name is taken.
    Name(String),
    /// The file is invalid or cannot be written.
    File(String),
}

impl ConnWindow {
    /// Show the New connection picker (in the dialog).
    pub fn show_picker(&mut self, cx: &mut Context<Self>) {
        if self.here.is_none() {
            return;
        }
        self.close_editors(cx);
        self.note = None;
        self.picking = true;
        self.pick_tab = Group::Databases;
        cx.emit(ConnWindowEvent::Editor(true));
        cx.notify();
    }

    /// Close the raw file and every form (a read or write still running is dropped).
    pub(super) fn close_editors(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        self.compose = None;
        self.file_gen += 1;
        self.forms.close_all(cx);
    }

    /// Forget everything of the previous project: file, forms, notes, picker.
    pub(super) fn reset_editing(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        self.compose = None;
        self.file_gen += 1;
        self.note = None;
        self.picking = false;
        self.forms.reset(cx);
    }

    /// Add a connection of product `kind` in group `g`: the form of that kind (databases:
    /// the Database window's), or a file for the kinds without a form.
    pub fn add_kind(
        &mut self,
        g: Group,
        kind: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note = None;
        self.close_editors(cx);
        match g {
            Group::Databases => {
                self.picking = false;
                cx.emit(ConnWindowEvent::Editor(false));
                cx.emit(ConnWindowEvent::Database {
                    new: Some(kind),
                    edit: None,
                });
            }
            Group::Messaging | Group::Storage | Group::Logs => {
                let family = match g {
                    Group::Messaging => Family::Messaging,
                    Group::Storage => Family::Storage,
                    _ => Family::Observability,
                };
                if form_kind(family, kind) {
                    self.forms
                        .of(family)
                        .update(cx, |f, cx| f.open_form(kind, window, cx));
                    self.picking = false;
                } else {
                    let file = if g == Group::Storage {
                        FileKind::Storage
                    } else {
                        FileKind::Observability
                    };
                    self.new_file(file, window, cx);
                }
            }
            Group::Browser => self.add_browser(window, cx),
        }
        cx.notify();
    }

    /// Open the browser settings (a new file from its template when there is none).
    pub fn add_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_editors(cx);
        cx.emit(ConnWindowEvent::Editor(true));
        if self.browser {
            self.open_file(
                integrations::free_item(&self.root(), FileKind::Browser),
                false,
                window,
                cx,
            );
        } else {
            self.new_file(FileKind::Browser, window, cx);
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.here
            .as_ref()
            .map(|h| h.root.clone())
            .unwrap_or_default()
    }

    /// Start a new raw file of `kind` from its template.
    pub fn new_file(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.here.is_none() {
            return;
        }
        let item = integrations::free_item(&self.root(), kind);
        self.file_name
            .update(cx, |st, cx| st.set_value(item.name.clone(), window, cx));
        self.file_text.update(cx, |st, cx| {
            st.set_value(config::template(kind), window, cx)
        });
        self.file = Some(FileEdit {
            item,
            creating: true,
            confirm_delete: false,
            busy: false,
            name_error: None,
            error: None,
        });
        self.picking = false;
        cx.emit(ConnWindowEvent::Editor(true));
        cx.notify();
    }

    /// Edit the file of `item` as it is on disk (read off the UI thread; a read that fails
    /// shows why and opens no editor).
    fn open_file(
        &mut self,
        item: Item,
        creating: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file = None;
        self.picking = false;
        self.file_gen += 1;
        let generation = self.file_gen;
        let path = integrations::path_of(&self.root(), item.kind, &item.rel);
        let job = runtime().spawn_blocking(move || std::fs::read_to_string(path));
        cx.spawn_in(window, async move |this, cx| {
            let read = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            this.update_in(cx, |this, window, cx| {
                if this.file_gen != generation {
                    return;
                }
                match read {
                    Ok(text) => {
                        this.file_text
                            .update(cx, |st, cx| st.set_value(text, window, cx));
                        this.file = Some(FileEdit {
                            item,
                            creating,
                            confirm_delete: false,
                            busy: false,
                            name_error: None,
                            error: None,
                        });
                    }
                    Err(e) => {
                        this.note =
                            Some((false, format!("Cannot read {}: {e}", shown_path(&item))));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Edit row `ri`: its form, the Database window, or its file.
    pub fn edit_row(&mut self, ri: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.grid.rows.get(ri).cloned() else {
            return;
        };
        self.note = None;
        match row.folder {
            Folder::Databases => cx.emit(ConnWindowEvent::Database {
                new: None,
                edit: Some(row.name.clone()),
            }),
            Folder::Service(family) if row.problem.is_none() && form_kind(family, &row.kind) => {
                self.close_editors(cx);
                self.picking = false;
                self.forms
                    .of(family)
                    .update(cx, |f, cx| f.open_edit(&row.name, window, cx));
                cx.emit(ConnWindowEvent::Editor(true));
            }
            Folder::Service(family @ (Family::Storage | Family::Observability)) => {
                let kind = if family == Family::Storage {
                    FileKind::Storage
                } else {
                    FileKind::Observability
                };
                self.forms.close_all(cx);
                cx.emit(ConnWindowEvent::Editor(true));
                self.open_file(integrations::named_item(kind, &row.name), false, window, cx);
            }
            Folder::Service(Family::Messaging) => {}
        }
        cx.notify();
    }

    /// Save the raw file after checking it (name, unique in its group, loads, no literal
    /// secret). The checks that read the disk and the write run off the UI thread.
    pub fn save_file(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.here.as_ref().map(|h| h.root.clone()) else {
            return;
        };
        let name = self.file_name.read(cx).value().trim().to_owned();
        let text = self.file_text.read(cx).value().to_string();
        let Some(f) = &mut self.file else {
            return;
        };
        if f.busy {
            return;
        }
        f.name_error = None;
        f.error = None;
        let named = f.creating && f.item.kind != FileKind::Browser;
        let mut item = f.item.clone();
        if named {
            if !config::valid_name(&name) {
                f.name_error = Some("Enter a name (letters, digits, - and _)".into());
                cx.notify();
                return;
            }
            item = integrations::named_item(item.kind, &name);
        }
        f.busy = true;
        let creating = f.creating;
        self.file_gen += 1;
        let generation = self.file_gen;
        let job = runtime().spawn_blocking(move || {
            if named && integrations::path_of(&root, item.kind, &item.rel).exists() {
                let group = if item.kind == FileKind::Storage {
                    "storage"
                } else {
                    "logs & traces"
                };
                let e = format!("A {group} connection named `{}` already exists", item.name);
                return (item, Err(SaveFail::Name(e)));
            }
            let r = integrations::save(&root, &item, &text, creating).map_err(SaveFail::File);
            (item, r)
        });
        cx.spawn(async move |this, cx| {
            let Ok((item, r)) = job.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let current = this.file_gen == generation;
                match r {
                    Ok(()) => {
                        if current {
                            this.note = Some((true, format!("Saved {}", shown_path(&item))));
                            this.file = None;
                            cx.emit(ConnWindowEvent::Editor(false));
                        }
                        // The file changed on disk either way.
                        this.reload(cx);
                    }
                    Err(e) if current => {
                        if let Some(f) = &mut this.file {
                            f.busy = false;
                            match e {
                                SaveFail::Name(e) => f.name_error = Some(e),
                                SaveFail::File(e) => {
                                    f.item = item;
                                    f.error = Some(e);
                                }
                            }
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Delete (second click) or discard the raw file.
    pub fn delete_file(&mut self, cx: &mut Context<Self>) {
        let root = self.root();
        let Some(f) = &mut self.file else {
            return;
        };
        if f.busy {
            return;
        }
        if f.creating {
            self.file = None;
            self.file_gen += 1;
            cx.emit(ConnWindowEvent::Editor(false));
        } else if !f.confirm_delete {
            f.confirm_delete = true;
        } else {
            f.busy = true;
            let item = f.item.clone();
            self.file_gen += 1;
            let generation = self.file_gen;
            let job = runtime().spawn_blocking(move || {
                let r = integrations::delete(&root, &item);
                (item, r)
            });
            cx.spawn(async move |this, cx| {
                let Ok((item, r)) = job.await else {
                    return;
                };
                this.update(cx, |this, cx| {
                    let current = this.file_gen == generation;
                    match r {
                        Ok(()) => {
                            if current {
                                this.note = Some((true, format!("Deleted {}", shown_path(&item))));
                                this.file = None;
                                cx.emit(ConnWindowEvent::Editor(false));
                            }
                            this.reload(cx);
                        }
                        Err(e) if current => {
                            if let Some(f) = &mut this.file {
                                f.busy = false;
                                f.error = Some(e);
                            }
                        }
                        Err(_) => {}
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ render

    /// The New connection picker: tabs (Databases | Messaging | Storage | Logs & traces |
    /// Browser), each listing the products of that kind. Choosing one opens its form.
    pub(super) fn picker_el(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let tab = self.pick_tab;
        let mut tabs = div().flex().flex_wrap().gap(s(4.));
        for g in Group::ALL {
            let on = g == tab;
            tabs = tabs.child(
                crate::qa::idiv(SharedString::from(format!("conn-tab-{}", g.key())))
                    .px(s(10.))
                    .py(s(5.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .tab_index(0)
                    .map(|d| {
                        if on {
                            d.bg(p.c(p.raised))
                                .text_color(p.c(p.text))
                                .font_weight(FontWeight::SEMIBOLD)
                        } else {
                            d.text_color(p.c(p.muted))
                                .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                        }
                    })
                    .child(g.title())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_tab = g;
                        cx.notify();
                    })),
            );
        }
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(14.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .child(div().flex_1().min_w(s(160.)).child(settings_group(
                        "New connection",
                        "Pick what your tests need to reach. Passwords and keys go to the OS \
                         keychain, never into the project.",
                        p,
                    )))
                    .when(super::compose::COMPOSE_IMPORT_ENABLED, |row| {
                        row.child(
                            button(
                                "conn-import-compose",
                                "Import from Docker Compose…",
                                Some("import"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_compose(window, cx)),
                            ),
                        )
                    })
                    .child(
                        button(
                            "conn-new-cancel",
                            "Cancel",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.picking = false;
                            cx.emit(ConnWindowEvent::Editor(false));
                            cx.notify();
                        })),
                    ),
            )
            .child(tabs)
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(tab.purpose()),
            );
        for (label, kind) in products(tab, self.browser) {
            col =
                col.child(
                    crate::qa::idiv(SharedString::from(format!("conn-pick-{kind}")))
                        .flex()
                        .items_center()
                        .gap(s(12.))
                        .px(s(14.))
                        .py(s(8.))
                        .rounded(s(radius::L))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.panel))
                        .cursor_pointer()
                        .hover(move |d| d.bg(p.c(p.raised)).border_color(p.c(p.accent)))
                        .tab_index(0)
                        .focus(move |d| d.border_color(p.c(p.accent)))
                        .child(crate::ui::icon(tab.icon(), 16.0, p.c(p.muted)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(label),
                        )
                        .child(crate::ui::icon("chevron-right", 14.0, p.c(p.faint)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add_kind(tab, kind, window, cx)
                        })),
                );
        }
        col
    }

    /// The raw file editor.
    pub(super) fn file_el(&self, f: &FileEdit, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let title = match (f.item.kind, f.creating) {
            (FileKind::Browser, _) => "Browser settings".to_owned(),
            (FileKind::Storage, true) => "New storage file".to_owned(),
            (FileKind::Observability, true) => "New logs & traces file".to_owned(),
            (_, false) => f.item.name.clone(),
        };
        let err = |id: &'static str, e: &Option<String>| {
            e.clone().map(|e| {
                crate::qa::idiv(id)
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e)
            })
        };
        let named = f.creating && f.item.kind != FileKind::Browser;
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(14.))
            .child(settings_group(
                &title,
                if named {
                    "Name it, edit the values, then Save. The name must be unique in its group."
                } else {
                    "Edit the values, then Save. The file is checked the way a run loads it."
                },
                p,
            ))
            .when(named, |d| {
                d.child(
                    div().w(s(320.)).max_w_full().child(
                        crate::ui::field_box(p).child(
                            Input::new(&self.file_name)
                                .appearance(false)
                                .bordered(false),
                        ),
                    ),
                )
                .children(err("conn-file-name-error", &f.name_error))
            })
            .when(!named, |d| {
                d.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .font_family(font::MONO)
                        .child(shown_path(&f.item)),
                )
            })
            .child(
                div()
                    .h(s(260.))
                    .p(s(8.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .font_family(font::MONO)
                    .child(
                        Input::new(&self.file_text)
                            .appearance(false)
                            .bordered(false),
                    ),
            )
            .children(err("conn-file-error", &f.error))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button(
                            "conn-file-save",
                            "Save",
                            None,
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save_file(cx))),
                    )
                    .child(
                        button(
                            "conn-file-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.file = None;
                            this.file_gen += 1;
                            cx.emit(ConnWindowEvent::Editor(false));
                            cx.notify();
                        })),
                    )
                    .when(!f.creating, |d| {
                        d.child(
                            button(
                                "conn-file-del",
                                if f.confirm_delete {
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
                            .on_click(cx.listener(|this, _, _, cx| this.delete_file(cx))),
                        )
                    }),
            )
            .child(div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                "Passwords and keys are named secrets (a *_var field names one), kept \
                         in the OS keychain, never written in the file.",
            ))
    }
}

/// The products of group `g` the picker lists: (label, kind). Kinds without a form (needing
/// a hand-written file) are listed last and open the file editor.
pub fn products(g: Group, browser_exists: bool) -> Vec<(&'static str, &'static str)> {
    match g {
        Group::Databases => crate::panels::database::model::KINDS
            .iter()
            .map(|(k, l, _)| (*l, *k))
            .collect(),
        Group::Messaging => connections::form_kinds(Family::Messaging).to_vec(),
        Group::Storage => connections::form_kinds(Family::Storage).to_vec(),
        Group::Logs => {
            let mut v = connections::form_kinds(Family::Observability).to_vec();
            v.extend([
                ("Elasticsearch (edit a file)", "elasticsearch"),
                ("OpenSearch (edit a file)", "opensearch"),
                ("Tempo (edit a file)", "tempo"),
            ]);
            v
        }
        Group::Browser => vec![(
            if browser_exists {
                "Browser settings (already on): edit"
            } else {
                "Browser settings"
            },
            "browser",
        )],
    }
}

/// Whether the shared form offers `kind` of `family`.
fn form_kind(family: Family, kind: &str) -> bool {
    connections::form_kinds(family)
        .iter()
        .any(|(_, k)| *k == kind)
}

/// The path of `item` as people see it in the project.
fn shown_path(item: &Item) -> String {
    match item.kind {
        FileKind::Browser => item.rel.clone(),
        _ => format!("connections/{}", item.rel),
    }
}

/// Read access for tests.
#[cfg(test)]
impl ConnWindow {
    /// The form of `family`.
    pub fn form(&self, family: Family) -> Entity<ConnPanel> {
        self.forms.of(family).clone()
    }

    /// The raw file being edited: item, new, name problem, file problem.
    pub fn file_state(&self) -> Option<(Item, bool, Option<String>, Option<String>)> {
        self.file.as_ref().map(|f| {
            (
                f.item.clone(),
                f.creating,
                f.name_error.clone(),
                f.error.clone(),
            )
        })
    }

    /// Type into the raw file editor: its name (new files) and text.
    pub fn type_file(&self, name: &str, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.file_name
            .update(cx, |st, cx| st.set_value(name.to_owned(), window, cx));
        self.file_text
            .update(cx, |st, cx| st.set_value(text.to_owned(), window, cx));
    }

    /// The status line (ok, text).
    pub fn note_text(&self) -> Option<(bool, String)> {
        self.note.clone()
    }

    /// The kind picker is shown.
    pub fn picking(&self) -> bool {
        self.picking
    }

    /// The picker's tab.
    pub fn pick_tab(&self) -> Group {
        self.pick_tab
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_offers_the_common_kinds_and_files_cover_the_rest() {
        assert!(form_kind(Family::Storage, "minio"));
        assert!(form_kind(Family::Observability, "loki"));
        assert!(!form_kind(Family::Observability, "elasticsearch"));
        let item = integrations::named_item(FileKind::Storage, "files");
        assert_eq!(shown_path(&item), "connections/storage/files.toml");
    }
}
