//! The project switcher in the title bar (ADR 0032, 0035): the open project's name; its
//! menu opens, creates, imports into or closes a project, and lists recent projects.
//!
//! There is one open project at a time and no "open collection" to manage: every
//! top-level folder of the project is in the sidebar tree (`ws_view.rs`). The project
//! open at quit (`settings.open_project`) opens again at startup; Close forgets it.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, Window, div};
use gpui_component::layer::deferred;

use crate::app::{AfterUnsaved, AppView, Confirm};
use crate::exec::runtime;
use crate::open_ui::folder_name;
use crate::theme::{font, pal, radius, s};
use crate::ui::{icon, label, menu_item, menu_sep, mod_key};

/// Widest the project switcher gets (unscaled px); longer names truncate.
pub const PROJECT_MAX_W: f32 = 260.0;
/// Recent projects offered in the project menu.
const MENU_RECENTS: usize = 8;

/// Transient UI state of the project switcher.
#[derive(Default)]
pub struct CollTabsUi {
    /// The project menu is open.
    pub menu_open: bool,
    /// Newest open request (an older one still resolving is dropped).
    switch_gen: u64,
}

impl AppView {
    /// A project opened: it opens again at the next start.
    pub(crate) fn project_opened(&mut self, project_root: &std::path::Path) {
        if !self.ephemeral && !self.is_scratch() {
            self.settings.open_project = Some(project_root.to_owned());
        }
    }

    /// Startup: open the project that was open at quit.
    pub(crate) fn restore_last_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(root) = self.settings.open_project.clone() {
            self.open_collection_root(root, window, cx);
        }
    }

    /// Open a project, or one of its top-level folders: the scratch request goes through
    /// "Just start" (which marks it as scratch); anything else through `open_workspace`.
    pub(crate) fn open_collection_root(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.colls.switch_gen += 1;
        let gen_ = self.colls.switch_gen;
        if crate::scratch::is_scratch_root(&root) {
            self.just_start(window, cx);
            return;
        }
        let r2 = root.clone();
        let job = runtime().spawn_blocking(move || {
            rigel_model::portable::canonicalize(&crate::scratch::scratch_root())
                .is_ok_and(|s| s == r2)
        });
        cx.spawn_in(window, async move |this, cx| {
            let scratch = job.await.unwrap_or(false);
            this.update_in(cx, |this, window, cx| {
                if this.colls.switch_gen != gen_ {
                    return;
                }
                if scratch {
                    this.just_start(window, cx);
                } else {
                    this.open_workspace(root, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Close the open project (asks first when unsaved drafts cannot be kept); its tabs
    /// and drafts stay in its session file and come back when it opens again.
    pub fn close_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.colls.menu_open = false;
        if self.ws.is_none() {
            return;
        }
        self.autosave_flush(cx);
        let count = self.dirty_count();
        if count > 0 && !self.is_scratch() && !self.drafts_parked(cx) {
            // The drafts could not be kept: ask, as when quitting.
            self.confirm = Some(Confirm::Unsaved {
                then: AfterUnsaved::Close,
                count,
            });
            cx.notify();
            return;
        }
        self.close_project_now(window, cx);
    }

    /// Close the open project now (no prompt; see [`Self::close_project`]).
    pub(crate) fn close_project_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.colls.switch_gen += 1;
        if self.opening.is_some() {
            self.dismiss_opening(window, cx);
        }
        self.close_workspace(cx);
        // The session's open database connections belong to the project: close them.
        crate::exec::evict_hubs();
        self.wsh.view = None;
        self.wsh.items.clear();
        self.restore_window_title(window);
        self.settings.open_project = None;
        self.save_settings();
        cx.notify();
    }

    /// The project switcher of the title bar: the open project's name; a click opens the
    /// menu. `None` on the welcome screen.
    pub fn render_project_switch(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name = self.project_name()?;
        let p = pal(cx);
        let menu = self.colls.menu_open.then(|| self.coll_menu(cx));
        let on = self.colls.menu_open;
        Some(
            div()
                .relative()
                .flex()
                .flex_shrink()
                .min_w_0()
                // Windows: clicks reach the button, not the drag area behind.
                .occlude()
                .child(
                    crate::qa::idiv("proj-switch")
                        .flex()
                        .flex_shrink()
                        .min_w_0()
                        .max_w(s(PROJECT_MAX_W))
                        .items_center()
                        .gap(s(6.))
                        .h(s(28.))
                        .pl(s(8.))
                        .pr(s(6.))
                        .rounded(s(radius::M))
                        .cursor_pointer()
                        .border_1()
                        .tab_index(0)
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .focus(move |h| h.border_color(p.c(p.accent)))
                        .map(|d| {
                            if on {
                                d.bg(p.c(p.raised)).border_color(p.c(p.border))
                            } else {
                                d.border_color(gpui::transparent_black())
                                    .hover(move |h| h.bg(p.c(p.raised)))
                            }
                        })
                        .tooltip(crate::ui::tip(format!(
                            "Project {name}: open another, create, import or close"
                        )))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.colls.menu_open = !this.colls.menu_open;
                            cx.notify();
                        }))
                        .child(div().min_w_0().truncate().child(name))
                        .child(icon("chevrons-up-down", 12.0, p.c(p.faint))),
                )
                .children(menu)
                .into_any_element(),
        )
    }

    /// The project menu: open, create, import, a new top-level folder, from a template,
    /// recent projects, Close.
    fn coll_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        // Recent projects other than this one (ADR 0033).
        let here = self.ws.as_ref().map(|w| w.project.project_root.clone());
        let recents: Vec<PathBuf> = self
            .settings
            .recent_projects
            .iter()
            .filter(|r| here.as_ref() != Some(*r))
            .take(MENU_RECENTS)
            .cloned()
            .collect();
        let close = |this: &mut AppView| this.colls.menu_open = false;
        let open_key = format!("{}O", mod_key());
        let in_project = self.ws_mode();
        let rows = div()
            .child(
                menu_item(
                    "coll-open",
                    Some("folder-open"),
                    "Open project…",
                    Some(&open_key),
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    close(this);
                    this.pick_folder(window, cx);
                })),
            )
            .child(
                menu_item(
                    "proj-new",
                    Some("folder-plus"),
                    "New project…",
                    None,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    close(this);
                    this.open_new_project(window, cx);
                })),
            )
            .child(
                menu_item("proj-import", Some("import"), "Import…", None, false, p).on_click(
                    cx.listener(move |this, _, window, cx| {
                        close(this);
                        this.toggle_tool(crate::panels::host::Tool::Import, window, cx);
                    }),
                ),
            )
            .when(in_project, |d| {
                d.child(
                    menu_item(
                        "coll-new",
                        Some("file-plus"),
                        "New folder from a template…",
                        None,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        close(this);
                        this.open_new_collection_from_template(window, cx);
                    })),
                )
                .child(
                    menu_item(
                        "proj-settings",
                        Some("settings"),
                        "Project settings…",
                        None,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        close(this);
                        this.open_project_settings(window, cx);
                    })),
                )
            })
            .when(!recents.is_empty(), |d| {
                d.child(menu_sep(p))
                    .child(div().px(s(8.)).py(s(4.)).child(label("Recent", p)))
                    .children(recents.into_iter().enumerate().map(|(i, r)| {
                        let name = folder_name(&r);
                        let full = r.display().to_string();
                        menu_item(("coll-recent", i), Some("history"), &name, None, false, p)
                            .tooltip(crate::ui::tip(full))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                close(this);
                                this.open_workspace_folder(r.clone(), window, cx);
                            }))
                    }))
            })
            .child(menu_sep(p))
            .child(
                menu_item("proj-close", Some("x"), "Close project", None, false, p).on_click(
                    cx.listener(move |this, _, window, cx| {
                        close(this);
                        this.close_project(window, cx);
                    }),
                ),
            );
        deferred(
            crate::qa::idiv("coll-menu")
                .absolute()
                .top(s(32.))
                .left(s(0.))
                .w(s(280.))
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.colls.menu_open = false;
                    cx.notify();
                }))
                .child(rows),
        )
        .with_priority(20)
        .into_any_element()
    }
}
