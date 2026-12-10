//! Adding and editing from the Connections window: the New connection kind picker, the
//! shared connection forms (messaging, storage, logs & traces; Default + per-environment
//! values, ADR 0027), the raw file editor (browser settings, and storage / logs kinds the
//! form does not offer) and the grouped grid with each group's script example.
//!
//! Nothing here connects. The raw file is checked the way a run loads it before it is
//! written: valid name, unique in its group, no literal secret (a `*_var` names one).

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::Input;
use rigel_integrations::config::{self, FileKind};
use rigel_model::connection::Family;

use super::groups::{self, Group};
use super::list::{self, Folder};
use super::{ConnWindow, ConnWindowEvent, Here};
use crate::exec::runtime;
use crate::panels::coll_settings::integrations::{self, Item};
use crate::panels::protocols::conn_panel::{ConnEvent, ConnPanel};
use crate::panels::protocols::connections::{self, Scope};
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon_btn, settings_card, settings_group};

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
                cx.subscribe(&f, |this: &mut ConnWindow, _, ev: &ConnEvent, cx| {
                    // Only a finished save lists again (a failed one keeps the test results).
                    if *ev == ConnEvent::Saved {
                        this.picking = false;
                        this.reload(cx);
                    }
                })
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

/// The form kind a group's New connection opens on.
fn first_kind(g: Group) -> &'static str {
    match g {
        Group::Messaging => "kafka",
        Group::Storage => "s3",
        Group::Logs => "loki",
        _ => "",
    }
}

impl ConnWindow {
    /// Show the New connection kind picker.
    pub fn show_picker(&mut self, cx: &mut Context<Self>) {
        if self.here.is_none() {
            return;
        }
        self.close_editors(cx);
        self.picking = true;
        cx.notify();
    }

    /// Close the raw file and every form (a read or write still running is dropped).
    fn close_editors(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        self.file_gen += 1;
        self.forms.close_all(cx);
    }

    /// Forget everything of the previous project: file, forms, notes, picker.
    pub(super) fn reset_editing(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        self.file_gen += 1;
        self.note = None;
        self.copied = None;
        self.picking = false;
        self.forms.reset(cx);
    }

    /// Add a connection of group `g`: its form (databases: the Database window's), or the
    /// browser settings file.
    pub fn add(&mut self, g: Group, window: &mut Window, cx: &mut Context<Self>) {
        self.note = None;
        self.close_editors(cx);
        match g {
            Group::Databases => cx.emit(ConnWindowEvent::Database {
                new: true,
                edit: None,
            }),
            Group::Messaging | Group::Storage | Group::Logs => {
                let family = match g {
                    Group::Messaging => Family::Messaging,
                    Group::Storage => Family::Storage,
                    _ => Family::Observability,
                };
                let kind = first_kind(g);
                self.forms
                    .of(family)
                    .update(cx, |f, cx| f.open_form(kind, window, cx));
                self.picking = false;
            }
            Group::Browser => {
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
        }
        cx.notify();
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
                new: false,
                edit: Some(row.name.clone()),
            }),
            Folder::Service(family) if row.problem.is_none() && form_kind(family, &row.kind) => {
                self.close_editors(cx);
                self.picking = false;
                self.forms
                    .of(family)
                    .update(cx, |f, cx| f.open_edit(&row.name, None, window, cx));
            }
            Folder::Service(family @ (Family::Storage | Family::Observability)) => {
                let kind = if family == Family::Storage {
                    FileKind::Storage
                } else {
                    FileKind::Observability
                };
                self.forms.close_all(cx);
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

    /// The Edit button of row `ri` (none when nothing here can edit it).
    pub(super) fn edit_button(
        &self,
        ri: usize,
        row: &list::Row,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let p = pal(cx);
        let tip = match row.folder {
            Folder::Databases => "Edit in the Database window",
            Folder::Service(f) if row.problem.is_none() && form_kind(f, &row.kind) => {
                "Edit: Default values and each environment's overrides"
            }
            Folder::Service(Family::Storage | Family::Observability) => "Edit the file",
            Folder::Service(Family::Messaging) => return None,
        };
        Some(
            icon_btn(
                SharedString::from(format!("conn-edit-{ri}")),
                "@pencil",
                tip,
                p,
            )
            .on_click(cx.listener(move |this, _, window, cx| this.edit_row(ri, window, cx))),
        )
    }

    // ------------------------------------------------------------------ render

    /// The kind picker: one clickable card per kind (icon, plural title, one line), then a
    /// quiet link to write a connection file by hand. `compact` (connections exist, so this
    /// is the New connection panel): shorter lines and a Cancel back to the list.
    pub(super) fn picker_el(&self, compact: bool, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let (title, desc) = if compact {
            ("New connection", "What do your tests need to reach?")
        } else {
            (
                "Add a connection",
                "Pick what your tests need to reach. Passwords and keys go to the OS \
                 keychain, never into the project.",
            )
        };
        let mut col = div().flex().flex_col().gap(s(8.)).p(s(14.)).child(
            div()
                .flex()
                .items_start()
                .gap(s(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(s(160.))
                        .child(settings_group(title, desc, p)),
                )
                .when(compact, |d| {
                    d.child(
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
                            cx.notify();
                        })),
                    )
                }),
        );
        for g in Group::ALL {
            let name = g.title();
            let line = if g == Group::Browser && self.browser {
                "Browser steps are on. Click to edit the settings."
            } else if compact {
                g.short()
            } else {
                g.purpose()
            };
            col = col.child(
                crate::qa::idiv(SharedString::from(format!("conn-kind-{}", g.key())))
                    .flex()
                    .flex_col()
                    .child(
                        crate::qa::idiv(SharedString::from(format!("conn-new-{}", g.key())))
                            .flex()
                            .items_center()
                            .gap(s(12.))
                            .px(s(14.))
                            .py(s(if compact { 8. } else { 12. }))
                            .rounded(s(radius::L))
                            .border_1()
                            .border_color(p.c(p.border))
                            .bg(p.c(p.panel))
                            .cursor_pointer()
                            .hover(move |d| d.bg(p.c(p.raised)).border_color(p.c(p.accent)))
                            .tab_index(0)
                            .focus(move |d| d.border_color(p.c(p.accent)))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(s(32.))
                                    .rounded(s(radius::M))
                                    .bg(p.c(p.raised))
                                    .child(crate::ui::icon(g.icon(), 16.0, p.c(p.muted))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(s(2.))
                                    .child(
                                        div()
                                            .text_size(s(font::M))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .text_size(s(font::S))
                                            .text_color(p.c(p.muted))
                                            .child(line),
                                    ),
                            )
                            .child(crate::ui::icon("chevron-right", 14.0, p.c(p.faint)))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.add(g, window, cx)),
                            ),
                    ),
            );
        }
        let file_link = |id: &'static str, text: &'static str, kind: FileKind| {
            crate::qa::idiv(id)
                .cursor_pointer()
                .text_color(p.c(p.accent))
                .hover(|d| d.underline())
                .tab_index(0)
                .focus(|d| d.underline())
                .child(text)
                .on_click(cx.listener(move |this, _, window, cx| this.new_file(kind, window, cx)))
        };
        col.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(s(4.))
                .pt(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child("Prefer editing files? Write a connection file by hand (needed for Elasticsearch, OpenSearch, Tempo):")
                .child(file_link("conn-file-s", "Storage", FileKind::Storage))
                .child("\u{b7}")
                .child(file_link(
                    "conn-file-o",
                    "Logs & traces",
                    FileKind::Observability,
                )),
        )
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

    /// A group's copyable script example.
    fn example_el(&self, g: Group, text: String, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let copied = self.copied == Some(g);
        div()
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
                            SharedString::from(format!("conn-copy-{}", g.key())),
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
                                this.copied = Some(g);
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
                    .children(text.lines().map(|l| div().child(l.to_owned()))),
            )
    }

    /// The grid, one titled table per group that has connections, each with its example.
    pub(super) fn groups_el(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap(s(18.));
        for g in Group::ALL {
            let rows: Vec<(usize, list::Row)> = self
                .grid
                .rows
                .iter()
                .cloned()
                .enumerate()
                .filter(|(_, r)| Group::of(r.folder) == g)
                .collect();
            let table = if g == Group::Browser {
                if !self.browser {
                    continue;
                }
                settings_card(p).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .px(s(10.))
                        .py(s(7.))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Browser settings"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .font_family(font::MONO)
                                .text_size(s(font::XS))
                                .text_color(p.c(p.muted))
                                .child(rigel_integrations::config::BROWSER_FILE),
                        )
                        .child(
                            icon_btn(
                                "conn-edit-browser",
                                "@pencil",
                                "Edit the browser settings",
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.add(Group::Browser, window, cx),
                            )),
                        ),
                )
            } else {
                if rows.is_empty() {
                    continue;
                }
                let mut t = div()
                    .flex()
                    .flex_col()
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .child(self.header_el(cx));
                for (n, (ri, row)) in rows.iter().enumerate() {
                    t = t.child(self.row_el(*ri, n == 0, row, cx));
                }
                t
            };
            let example = groups::snippet(g, &self.grid.rows).map(|t| self.example_el(g, t, cx));
            col = col.child(
                crate::qa::idiv(SharedString::from(format!("conn-group-{}", g.key())))
                    .flex()
                    .flex_col()
                    .gap(s(8.))
                    .child(settings_group(g.title(), g.purpose(), p))
                    .child(table)
                    .children(example),
            );
        }
        col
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
