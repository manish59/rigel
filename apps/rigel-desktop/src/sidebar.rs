//! Sidebar rows of the project tree (filter, inline rename, drag to reorder or move,
//! context-menu operations; `ws_view.rs` lays them out) and the scratch sidebar. All
//! edits go through `ops` (`rigel_model::fs`) on the current top-level folder; a row of
//! another top-level folder makes that folder current first.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, MouseButton, MouseDownEvent, SharedString,
    Window, div, px, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use rigel_workspace::IndexItem;

use crate::app::{AppView, Confirm, CtxMenu, MenuTarget, Rename, RowKind};
use crate::model::short_method;
use crate::ops;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{icon_btn, label};

/// Drag payload for a sidebar row.
#[derive(Clone)]
pub struct DragRow {
    /// Root of the top-level folder the row belongs to.
    root: std::path::PathBuf,
    path: String,
    is_folder: bool,
    label: SharedString,
}

struct DragGhost(SharedString);

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div()
            .px(s(10.))
            .py(s(5.))
            .rounded(s(radius::M))
            .bg(p.c(p.raised))
            .border_1()
            .border_color(p.c(p.accent))
            .text_size(s(font::M))
            .text_color(p.c(p.text))
            .child(self.0.clone())
    }
}

impl AppView {
    /// Render the sidebar column.
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let active_src = self
            .tabs
            .get(self.active)
            .and_then(|t| t.src.clone())
            .unwrap_or_default();
        let name = self
            .ws
            .as_ref()
            .map(|w| w.index.collection_name.clone())
            .unwrap_or_default();
        let count = self
            .ws
            .as_ref()
            .map(|w| w.tree.request_count())
            .unwrap_or(0);

        let query = self.filter.read(cx).value().trim().to_owned();
        let filtering = !query.is_empty();
        let shown = self
            .rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Req { .. }))
            .count();
        let empty_hint = if self.is_scratch() {
            Some(crate::scratch::scratch_sidebar_hint(cx))
        } else {
            // Only for a collection with nothing in it: the hint is laid over the list, so with
            // empty folders it covered their rows.
            (!filtering && count == 0 && self.rows.is_empty() && self.ws.is_some())
                .then(|| crate::new_collection::empty_sidebar_hint(cx))
        };
        let list = uniform_list(
            "sidebar-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .map(|ix| this.sidebar_row(ix, &active_src, 0, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.sidebar_scroll.clone())
        .size_full();

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.settings.sidebar_w * crate::theme::ui_scale()))
            .h_full()
            .bg(p.c(p.chrome))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x(s(6.))
                    .px(s(14.))
                    .pt(s(10.))
                    .pb(s(4.))
                    .child(
                        // Shares the row with the buttons (a long name truncates);
                        // wraps above them only in a very narrow sidebar.
                        div()
                            .flex()
                            .flex_col()
                            .flex_grow()
                            .flex_basis(s(110.))
                            .max_w_full()
                            .min_w(s(110.))
                            .child(label("Scratch", p).whitespace_nowrap())
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::M))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.c(p.text))
                                    .child(name),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(s(2.))
                            .child(
                                icon_btn("sb-import", "@import", "Import… (⇧⌘I)", p).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_tool(
                                            crate::panels::host::Tool::Import,
                                            window,
                                            cx,
                                        )
                                    }),
                                ),
                            )
                            .child(
                                icon_btn("sb-settings", "@settings", "Settings", p).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_tool(
                                            crate::panels::host::Tool::Settings,
                                            window,
                                            cx,
                                        )
                                    }),
                                ),
                            )
                            .child(
                                icon_btn("sb-new-req", "@file-plus", "New request (⌘N)", p)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        let f = this.default_folder();
                                        this.show_type_picker(f, cx)
                                    })),
                            )
                            .child(
                                icon_btn("sb-new-folder", "@folder-plus", "New folder (⇧⌘N)", p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let f = this.default_folder();
                                        this.new_folder_in(&f, cx)
                                    })),
                            )
                            .child(
                                icon_btn("sb-new-cross", "@waypoints", "New cross test", p)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let f = this.default_folder();
                                        this.open_cross_wizard(f, window, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                div().px(s(10.)).pb(s(6.)).child(
                    div()
                        .h(s(28.))
                        .px(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .text_size(s(font::S + 0.5))
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .child(crate::ui::icon("search", 14.0, p.c(p.faint)))
                        .child(
                            Input::new(&self.filter)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .cleanable(true),
                        ),
                ),
            )
            .child(
                crate::qa::idiv("sidebar-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(s(6.))
                    .pb(s(6.))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            this.menu = Some(CtxMenu {
                                pos: e.position,
                                target: MenuTarget::Root,
                            });
                            cx.notify();
                        }),
                    )
                    .child(list)
                    .children(empty_hint)
                    .when(filtering && shown == 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(s(6.))
                                .p(s(16.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(format!("No requests match \u{201c}{query}\u{201d}"))
                                .child(
                                    crate::qa::idiv("sb-clear-filter")
                                        .px(s(10.))
                                        .h(s(24.))
                                        .flex()
                                        .items_center()
                                        .rounded(s(radius::M))
                                        .border_1()
                                        .border_color(p.c(p.border))
                                        .cursor_pointer()
                                        .hover(move |h| h.bg(p.c(p.raised)))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.filter
                                                .update(cx, |st, cx| st.set_value("", window, cx));
                                            cx.notify();
                                        }))
                                        .child("Clear filter"),
                                ),
                        )
                    })
                    .vertical_scrollbar(&self.sidebar_scroll),
            )
            .child(
                div()
                    .px(s(14.))
                    .py(s(6.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(if filtering {
                        format!("{shown} of {count} {}", plural(count, "request"))
                    } else {
                        format!("{count} {}", plural(count, "request"))
                    }),
            )
    }

    /// Row `ix` of the current top-level folder, `indent` levels deeper than its depth
    /// (the project tree nests it under its top-level folder).
    pub(crate) fn sidebar_row(
        &self,
        ix: usize,
        active_src: &str,
        indent: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = &self.rows[ix];
        self.tree_row(("row", ix), row, None, active_src, indent, cx)
    }

    /// A folder or request row: of the current top-level folder (`member` `None`), or of
    /// member `member` (any action makes that folder current first).
    pub(crate) fn tree_row(
        &self,
        id: impl Into<gpui::ElementId>,
        row: &crate::app::Row,
        member: Option<usize>,
        active_src: &str,
        indent: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let depth = row.depth + indent;
        let pad = s(6. + depth as f32 * 14.);
        let path = row.path.to_string();
        let is_folder = matches!(row.kind, RowKind::Folder { .. });
        let root = match member {
            Some(i) => self.ws_member_root(i),
            None => self.ws.as_ref().map(|w| w.root.clone()),
        }
        .unwrap_or_default();
        let here = member.is_none();
        let renaming = self
            .rename
            .as_ref()
            .filter(|r| here && r.tab.is_none() && r.path == row.path)
            .map(|r| r.input.clone());
        let active_folder = self.tabs.get(self.active).and_then(|t| t.folder.as_ref());
        let selected =
            !is_folder && active_src == row.path.as_ref() && active_folder == Some(&root);
        // The row a context menu belongs to stays highlighted while it is open.
        let menu_target = here
            && matches!(
                self.menu.as_ref().map(|m| &m.target),
                Some(MenuTarget::Row { path, .. }) if *path == row.path
            );
        let drag = DragRow {
            root,
            path: row.path.to_string(),
            is_folder,
            label: row.label.clone(),
        };
        let (p1, p2) = (path.clone(), path.clone());

        let base = crate::qa::idiv(id)
            .flex()
            .items_center()
            .h(s(crate::theme::row_h()))
            .pl(pad)
            .pr(s(8.))
            .gap(s(6.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .text_size(s(font::M))
            .border_1()
            .border_color(gpui::Hsla::transparent_black())
            .relative()
            .children((0..depth).map(|d| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(s(6. + d as f32 * 14. + 7.))
                    .w(px(1.))
                    .bg(p.c(p.hairline))
            }))
            .when(selected, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .top(s(5.))
                        .bottom(s(5.))
                        .w(s(2.))
                        .rounded_full()
                        .bg(p.c(p.accent)),
                )
            })
            .when(selected || menu_target, |d| d.bg(p.c(p.raised)))
            .when(menu_target, |d| d.border_1().border_color(p.c(p.accent)))
            .hover(move |d| d.bg(p.c(p.raised)))
            .focus(move |d| d.border_color(p.c(p.accent)))
            .tab_index(0)
            .drag_over::<DragRow>(move |d, _, _, _| d.border_color(p.c(p.accent)))
            .on_drag(drag, |d, _, _, cx| cx.new(|_| DragGhost(d.label.clone())))
            .on_drop(cx.listener(move |this, d: &DragRow, _, cx| {
                if let Some(i) = member {
                    this.with_member(i, cx);
                }
                this.drop_on(d, &p1, is_folder, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    // The row's folder becomes current, so the menu acts on it.
                    if let Some(i) = member {
                        this.with_member(i, cx);
                    }
                    this.menu = Some(CtxMenu {
                        pos: e.position,
                        target: MenuTarget::Row {
                            path: p2.clone(),
                            is_folder,
                        },
                    });
                    cx.notify();
                }),
            );

        let label_el: AnyElement = match renaming {
            Some(input) => div()
                // Esc in the field cancels (the field passes it up as its own action).
                .on_action(
                    cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                        this.cancel_rename(window, cx)
                    }),
                )
                .flex_1()
                .w_full()
                .min_w(s(140.))
                .flex()
                .items_center()
                .h(s(24.))
                .px(s(4.))
                .rounded(s(4.))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.accent))
                .child(
                    Input::new(&input)
                        .w_full()
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
                .into_any_element(),
            None => div()
                .flex_1()
                .truncate()
                .when(is_folder, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(if selected || is_folder {
                    p.c(p.text)
                } else {
                    p.c(p.muted)
                })
                .child(row.label.clone())
                .into_any_element(),
        };

        match &row.kind {
            RowKind::Folder { open, count } => base
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(i) = member {
                        this.ws_toggle_folder(i, &path, cx);
                        return;
                    }
                    if !this.expanded.remove(&path) {
                        this.expanded.insert(path.clone());
                    }
                    this.rebuild_rows(cx);
                    cx.notify();
                }))
                .child(crate::ui::icon(
                    if *open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    13.0,
                    p.c(p.faint),
                ))
                .child(crate::ui::icon(
                    if *open { "folder-open" } else { "folder" },
                    15.0,
                    p.c(p.muted),
                ))
                .child(label_el)
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(count.to_string()),
                )
                .into_any_element(),
            RowKind::Req { method } => base
                .on_click(cx.listener(move |this, _, window, cx| match member {
                    Some(i) => this.ws_open_request(i, &path, window, cx),
                    None => this.open_request(&path, window, cx),
                }))
                .child(method_badge(method, p, 36.))
                .child(label_el)
                .into_any_element(),
        }
    }

    // ---- operations ------------------------------------------------------------

    /// The folder new items go to by default: parent of the active request.
    pub fn default_folder(&self) -> String {
        self.tabs
            .get(self.active)
            .and_then(|t| t.src.as_deref())
            .and_then(|s| s.rsplit_once('/').map(|(p, _)| p.to_owned()))
            .unwrap_or_default()
    }

    fn next_seq(&self, folder: &str) -> u32 {
        let Some(ws) = &self.ws else { return 1 };
        fn find<'a>(
            f: &'a rigel_workspace::IndexFolder,
            path: &str,
        ) -> Option<&'a rigel_workspace::IndexFolder> {
            if f.path == path {
                return Some(f);
            }
            f.items.iter().find_map(|i| match i {
                IndexItem::Folder(s) => find(s, path),
                _ => None,
            })
        }
        // After everything already there: one more than the largest `seq`.
        find(&ws.index.root, folder)
            .map(|f| {
                f.items
                    .iter()
                    .map(|i| match i {
                        IndexItem::Folder(s) => s.seq,
                        IndexItem::Request(r) => r.seq,
                    })
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1)
            })
            .unwrap_or(1)
    }

    /// Create a request in `folder`, open it, and start renaming it.
    pub fn new_request_in(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_scratch() {
            self.new_blank_tab(window, cx);
            return;
        }
        // A project without top-level folders gets its first one (ADR 0035).
        let root = match self.ensure_folder(cx) {
            Ok(r) => r,
            Err(e) => {
                self.toast_error(e, cx);
                return;
            }
        };
        match ops::new_request(
            &root,
            folder,
            "New request",
            self.next_seq(folder),
            &self.default_url(),
        ) {
            Ok(path) => {
                if !folder.is_empty() {
                    self.expanded.insert(folder.to_owned());
                }
                self.pending_rename = Some(path.clone());
                self.open_request(&path, window, cx);
                self.revalidate(cx);
            }
            Err(e) => self.toast_error(e, cx),
        }
    }

    /// Create a folder in `parent` and start renaming it.
    pub fn new_folder_in(&mut self, parent: &str, cx: &mut Context<Self>) {
        if self.is_scratch() {
            self.toast(
                format!(
                    "Save your scratch requests to a project first ({}S)",
                    crate::ui::mod_key()
                ),
                cx,
            );
            return;
        }
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        match ops::new_folder(&root, parent, "New folder", self.next_seq(parent)) {
            Ok(path) => {
                self.expanded.insert(path.clone());
                if !parent.is_empty() {
                    self.expanded.insert(parent.to_owned());
                }
                self.pending_rename = Some(path);
                self.revalidate(cx);
            }
            Err(e) => self.toast_error(e, cx),
        }
    }

    /// Begin inline rename of the row at `path` (needs the row to be visible).
    pub fn start_rename(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.rows.iter().position(|r| r.path == path) else {
            return;
        };
        // A new row lands at the end of its folder, often below the fold: bring the field
        // into view so the user sees what they are typing.
        self.sidebar_scroll
            .scroll_to_item(self.sidebar_list_ix(ix), gpui::ScrollStrategy::Top);
        let row = &self.rows[ix];
        let is_folder = matches!(row.kind, RowKind::Folder { .. });
        let text = row.label.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |s, cx| s.focus(window, cx));
        // Select the whole default name so typing replaces it.
        // Select the text now (works when started during render) and again on the next
        // frame, when a field started from a click is first in the tree.
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        window.on_next_frame(|window, cx| {
            window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(cx),
            _ => {}
        });
        self.rename = Some(Rename {
            path: path.to_owned(),
            is_folder,
            input,
            tab: None,
            _sub: sub,
        });
        cx.notify();
    }

    /// Begin renaming the request shown in tab `id`, editing the name in the tab itself.
    /// Saved requests are renamed on disk; scratch tabs only change their title.
    pub fn start_tab_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let text = tab.title.clone();
        let path = tab.src.clone().unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |s, cx| s.focus(window, cx));
        // Select the text now (works when started during render) and again on the next
        // frame, when a field started from a click is first in the tree.
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        window.on_next_frame(|window, cx| {
            window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(cx),
            _ => {}
        });
        self.rename = Some(Rename {
            path,
            is_folder: false,
            input,
            tab: Some(id),
            _sub: sub,
        });
        cx.notify();
    }

    /// Drop the inline rename (Esc): the name stays as it was.
    pub fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    /// Apply the inline rename.
    pub fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.rename.take() else { return };
        let name = r.input.read(cx).value().trim().to_owned();
        if let Some(id) = r.tab {
            let current = self
                .tabs
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.title.clone());
            if name.is_empty() || current.as_deref() == Some(name.as_str()) {
                cx.notify();
                return;
            }
            if r.path.is_empty() {
                // Scratch request: only the title changes.
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.title = name.clone();
                    if let Some(l) = &t.live {
                        l.draft.update(cx, |d, _| d.request.name = name.clone());
                    }
                }
                cx.notify();
                return;
            }
        }
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        // Siblings: rows with the same parent, except the one being renamed.
        let parent = r.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let siblings: Vec<&str> = self
            .rows
            .iter()
            .filter(|o| {
                o.path != r.path && o.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("") == parent
            })
            .map(|o| o.label.as_str())
            .collect();
        let unchanged = self
            .rows
            .iter()
            .any(|o| o.path == r.path && o.label == name);
        if !unchanged && let Err(e) = ops::validate_name(&name, &siblings) {
            // Keep the field open on the same text so the user can fix it.
            self.rename = Some(r);
            self.toast_error(e, cx);
            return;
        }
        if unchanged {
            cx.notify();
            return;
        }
        let res = if r.is_folder {
            ops::rename_folder(&root, &r.path, &name)
        } else {
            ops::rename_request(&root, &r.path, &name)
        };
        match res {
            Ok(to) => {
                if !r.is_folder {
                    for t in self
                        .tabs
                        .iter_mut()
                        .filter(|t| t.src.as_deref() == Some(&r.path))
                    {
                        t.title = name.clone();
                        if let Some(l) = &t.live {
                            l.draft.update(cx, |d, _| d.request.name = name.clone());
                        }
                    }
                }
                // The file (or folder) now has the new name's slug: tabs, drafts and
                // saved references follow it (BUG-010).
                if let Err(e) = self.follow_move(&r.path, &to, cx) {
                    self.toast_error(e, cx);
                }
                self.revalidate(cx);
            }
            Err(e) => self.toast_error(e, cx),
        }
        cx.notify();
    }

    /// Duplicate a request and open the copy.
    pub fn duplicate(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        match ops::duplicate_request(&root, path) {
            Ok(new) => {
                self.open_request(&new, window, cx);
                self.revalidate(cx);
            }
            Err(e) => self.toast_error(e, cx),
        }
    }

    /// Ask before deleting.
    pub fn ask_delete(&mut self, path: &str, is_folder: bool, cx: &mut Context<Self>) {
        let label = path.rsplit('/').next().unwrap_or(path).to_owned();
        self.confirm = Some(Confirm::Delete {
            path: path.to_owned(),
            is_folder,
            label,
        });
        cx.notify();
    }

    /// Delete after confirmation and close affected tabs.
    pub fn do_delete(
        &mut self,
        path: &str,
        is_folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        match ops::delete(&root, path) {
            Ok(()) => {
                let prefix = format!("{path}/");
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .filter(|t| {
                        t.src
                            .as_deref()
                            .is_some_and(|s| s == path || (is_folder && s.starts_with(&prefix)))
                    })
                    .map(|t| t.id)
                    .collect();
                for id in ids {
                    if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
                        self.close_tab(ix, true, window, cx);
                    }
                }
                self.revalidate(cx);
            }
            Err(e) => self.toast_error(e, cx),
        }
    }

    /// Test hook: drop request `path` of the current folder onto request `target`.
    #[cfg(test)]
    pub(crate) fn drop_for_test(&mut self, path: &str, target: &str, cx: &mut Context<Self>) {
        if let Some(root) = self.root().map(|r| r.to_owned()) {
            let d = DragRow {
                root,
                path: path.to_owned(),
                is_folder: false,
                label: path.to_owned().into(),
            };
            self.drop_on(&d, target, false, cx);
        }
    }

    /// A row was dropped onto `target`.
    fn drop_on(
        &mut self,
        d: &DragRow,
        target: &str,
        target_is_folder: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        if d.root != root {
            // From another top-level folder: the file (or folder) moves across.
            let dest = if target_is_folder {
                target.to_owned()
            } else {
                target
                    .rsplit_once('/')
                    .map(|(a, _)| a.to_owned())
                    .unwrap_or_default()
            };
            self.move_across(&d.root, &d.path, &dest, cx);
            return;
        }
        if d.path == target {
            return;
        }
        let parent_of = |p: &str| {
            p.rsplit_once('/')
                .map(|(a, _)| a.to_owned())
                .unwrap_or_default()
        };
        let mut moved_to: Option<String> = None;
        let res: Result<(), String> = (|| {
            if target_is_folder {
                // Dropping on a folder moves into it.
                if parent_of(&d.path) != target {
                    moved_to = Some(ops::move_into(&root, &d.path, target)?);
                }
                return Ok(());
            }
            // Dropping on a request: place before it, moving into its folder first.
            let dest_parent = parent_of(target);
            let moved = if parent_of(&d.path) != dest_parent {
                let m = ops::move_into(&root, &d.path, &dest_parent)?;
                moved_to = Some(m.clone());
                m
            } else {
                d.path.clone()
            };
            let siblings = self.sibling_paths(&dest_parent);
            let order = ops::drop_order(siblings, &d.path, &moved, d.is_folder, target);
            let res = ops::reorder(&root, &order);
            // A `seq` rewrite keeps the file length; make sure the index re-reads it.
            if let Some(ws) = &mut self.ws {
                let paths: Vec<&str> = order.iter().map(|(p, _)| p.as_str()).collect();
                std::sync::Arc::make_mut(&mut ws.index).invalidate(&paths);
            }
            // Rigel's own `seq` rewrite is not an outside change for open tabs.
            let paths: Vec<String> = order.iter().map(|(p, _)| p.clone()).collect();
            self.note_disk_open_tabs(&paths);
            res
        })();
        // Open tabs and saved references follow the file (a failed reorder after a
        // move still moved it).
        if let Some(to) = moved_to
            && let Err(e) = self.follow_move(&d.path, &to, cx)
        {
            self.toast_error(e, cx);
        }
        match res {
            Ok(()) => self.revalidate(cx),
            Err(e) => self.toast_error(e, cx),
        }
    }

    /// Move `path` of the top-level folder `from` into folder `dest` of the current one.
    /// Its open tabs follow; references to it inside `from` are not rewritten.
    pub(crate) fn move_across(
        &mut self,
        from: &std::path::Path,
        path: &str,
        dest: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        let to = if dest.is_empty() {
            name.clone()
        } else {
            format!("{dest}/{name}")
        };
        let target = root.join(&to);
        if target.exists() {
            self.toast_error(format!("{to} already exists here"), cx);
            return;
        }
        if let Err(e) = std::fs::rename(from.join(path), &target) {
            self.toast_error(format!("Cannot move {name}: {e}"), cx);
            return;
        }
        let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        for t in self
            .tabs
            .iter_mut()
            .filter(|t| t.folder.as_deref() == Some(from))
        {
            if let (Some(old), Some(n)) = (
                t.src.clone(),
                t.src
                    .as_deref()
                    .and_then(|s| crate::model::remap_path(s, path, &to)),
            ) {
                moved.push((from.join(&old), root.join(&n)));
                t.src = Some(n);
                t.folder = Some(root.clone());
            }
        }
        // The bytes are the same: the version the tab was based on moves with the file.
        for (old, new) in moved {
            self.disk.move_seen(&old, new);
        }
        if !dest.is_empty() {
            self.expanded.insert(dest.to_owned());
        }
        self.schedule_session_save(cx);
        self.revalidate(cx);
    }

    fn sibling_paths(&self, parent: &str) -> Vec<ops::Sibling> {
        let Some(ws) = &self.ws else { return vec![] };
        fn find<'a>(
            f: &'a rigel_workspace::IndexFolder,
            path: &str,
        ) -> Option<&'a rigel_workspace::IndexFolder> {
            if f.path == path {
                return Some(f);
            }
            f.items.iter().find_map(|i| match i {
                IndexItem::Folder(s) => find(s, path),
                _ => None,
            })
        }
        find(&ws.index.root, parent)
            .map(|f| {
                f.items
                    .iter()
                    .map(|i| match i {
                        IndexItem::Folder(s) => (s.path.clone(), true),
                        IndexItem::Request(r) => (r.path.clone(), false),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A fixed-width method badge.
pub fn method_badge(method: &str, p: Palette, w: f32) -> impl IntoElement {
    div()
        // Width 0 means "as wide as the text" (a pinned tab): a zero width would wrap the
        // method one letter per line.
        .when(w > 0.0, |d| d.w(s(w)))
        .whitespace_nowrap()
        .flex_none()
        .text_size(s(10.))
        .font_family(font::MONO)
        .font_weight(FontWeight::BOLD)
        .text_color(p.c(p.method(method)))
        .child(short_method(method).to_owned())
}

/// `word` or `word` + "s" for `n` of them.
fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}
