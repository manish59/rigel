//! Open collections and the project switcher in the title bar (ADR 0026, its strip
//! replaced by the navigation rail in ADR 0032).
//!
//! Only one `Workspace` is ever live. The open collections are an ordered list of roots
//! (`settings.open_collections`, persisted like the recents, restored at startup);
//! switching goes through the ordinary open path (`AppView::open_workspace`), which saves
//! the current collection's tabs and drafts to its per-collection session file and
//! restores the target's from its own. The collections of the open project are all in
//! the sidebar tree (`ws_view.rs`); the title bar shows the project's name, whose menu
//! lists the open collections (switch, close), Open folder…, New collection…, templates
//! and recents. The active entry is derived: the collection being opened (or that
//! failed to open), else the open one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, Window, div};
use gpui_component::layer::deferred;

use crate::app::{AfterUnsaved, AppView, Confirm};
use crate::exec::runtime;
use crate::model::OpenCollection;
use crate::open_ui::{OpenState, folder_name};
use crate::theme::{font, pal, radius, s};
use crate::ui::{icon, label, menu_item, menu_sep, mod_key};

/// Widest the project switcher gets (unscaled px); longer names truncate.
pub const PROJECT_MAX_W: f32 = 260.0;
/// Recent collections offered in the project menu.
const MENU_RECENTS: usize = 8;

/// Transient UI state of the project switcher (the list itself lives in the settings).
#[derive(Default)]
pub struct CollTabsUi {
    /// The project menu is open.
    pub menu_open: bool,
    /// Roots whose last open failed (the switcher and the menu show a warning).
    pub failed: HashSet<PathBuf>,
    /// Newest activation (an older one still resolving is dropped).
    switch_gen: u64,
}

/// Position of `root` in the strip.
pub fn position(list: &[OpenCollection], root: &Path) -> Option<usize> {
    list.iter().position(|c| c.path == root)
}

/// The tab to activate after closing tab `closed` of `len` (indexes in the
/// shortened list): the right neighbour, else the left; `None` for the last.
pub fn after_close(len: usize, closed: usize) -> Option<usize> {
    (len > 1).then(|| closed.min(len - 2))
}

/// Index `dir` steps from `from` in a strip of `len`, wrapping around.
pub fn step(len: usize, from: usize, dir: i32) -> Option<usize> {
    (len > 0).then(|| (from as i64 + i64::from(dir)).rem_euclid(len as i64) as usize)
}

impl AppView {
    /// The highlighted tab: the collection being opened (or that failed to
    /// open), else the open collection.
    pub fn coll_active(&self) -> Option<usize> {
        let list = &self.settings.open_collections;
        if let Some(st @ (OpenState::Loading { .. } | OpenState::Failed { .. })) = &self.opening
            && let Some(i) = position(list, st.root())
        {
            return Some(i);
        }
        self.ws.as_ref().and_then(|w| position(list, &w.root))
    }

    /// A collection opened: add its tab (or keep its place) and make it active.
    pub(crate) fn coll_opened(&mut self, root: &Path, name: &str) {
        self.colls.failed.remove(root);
        let list = &mut self.settings.open_collections;
        let ix = match position(list, root) {
            Some(i) => {
                list[i].name = name.to_owned();
                i
            }
            None => {
                list.push(OpenCollection {
                    path: root.to_owned(),
                    name: name.to_owned(),
                });
                list.len() - 1
            }
        };
        self.settings.active_collection = ix;
    }

    /// Opening `root` failed: its tab (if any) shows a warning.
    pub(crate) fn coll_open_failed(&mut self, root: &Path) {
        if position(&self.settings.open_collections, root).is_some() {
            self.colls.failed.insert(root.to_owned());
        }
    }

    /// After an open that did not load: if the collection still on screen had
    /// its tab closed meanwhile, leave it (welcome screen) instead of showing it.
    pub(crate) fn coll_drop_closed(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = &self.ws
            && position(&self.settings.open_collections, &ws.root).is_none()
        {
            self.close_workspace(cx);
        }
    }

    /// Startup: open the active tab of the last run.
    pub(crate) fn restore_collection_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.settings.open_collections;
        let ix = self
            .settings
            .active_collection
            .min(list.len().saturating_sub(1));
        if let Some(root) = list.get(ix).map(|c| c.path.clone()) {
            self.open_collection_root(root, window, cx);
        }
    }

    /// Activate tab `ix` (the ordinary open path; nothing when already open).
    pub fn switch_collection(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.colls.menu_open = false;
        let Some(root) = self
            .settings
            .open_collections
            .get(ix)
            .map(|c| c.path.clone())
        else {
            return;
        };
        if self.opening.is_none() && self.ws.as_ref().is_some_and(|w| w.root == root) {
            cx.notify();
            return;
        }
        self.open_collection_root(root, window, cx);
    }

    /// Next (`dir` 1) or previous (-1) collection tab.
    pub fn step_collection(&mut self, dir: i32, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.settings.open_collections.len();
        let from = self.coll_active().unwrap_or(0);
        if len > 1
            && let Some(ix) = step(len, from, dir)
        {
            self.switch_collection(ix, window, cx);
        }
    }

    /// Open a strip root: the scratch collection goes through "Just start"
    /// (which marks it as scratch); anything else through `open_workspace`.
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

    /// Close tab `ix`. Closing the open collection activates its neighbour
    /// (or shows the welcome screen); its drafts stay in its session file.
    pub fn close_collection(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.colls.menu_open = false;
        let Some(root) = self
            .settings
            .open_collections
            .get(ix)
            .map(|c| c.path.clone())
        else {
            return;
        };
        let is_open = self.ws.as_ref().is_some_and(|w| w.root == root);
        let count = self.dirty_count();
        if is_open && count > 0 && !self.is_scratch() && !self.drafts_parked(cx) {
            // The drafts could not be kept: ask, as when quitting.
            self.confirm = Some(Confirm::Unsaved {
                then: AfterUnsaved::Close(root),
                count,
            });
            cx.notify();
            return;
        }
        self.close_collection_now(&root, window, cx);
    }

    /// Remove `root`'s tab (no prompt; see [`Self::close_collection`]).
    pub(crate) fn close_collection_now(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = position(&self.settings.open_collections, root) else {
            return;
        };
        let is_open = self.ws.as_ref().is_some_and(|w| w.root == root);
        let is_target = self.opening.as_ref().is_some_and(|o| o.root() == root);
        let len = self.settings.open_collections.len();
        self.settings.open_collections.remove(ix);
        self.colls.failed.remove(root);
        if is_target {
            self.dismiss_opening(window, cx);
        }
        if is_open {
            match after_close(len, ix) {
                Some(next) => {
                    // The closed collection stays on screen until the neighbour
                    // has loaded (no flash of the welcome screen).
                    self.flush_session(cx);
                    let next_root = self.settings.open_collections[next].path.clone();
                    self.open_collection_root(next_root, window, cx);
                }
                None => {
                    self.colls.switch_gen += 1;
                    self.close_workspace(cx);
                    self.restore_window_title(window);
                }
            }
        }
        if let Some(i) = self.coll_active() {
            self.settings.active_collection = i;
        }
        self.save_settings();
        cx.notify();
    }

    /// The label of an open collection: its live name when open, else the stored one.
    fn coll_label(&self, c: &OpenCollection) -> String {
        match &self.ws {
            Some(ws) if ws.root == c.path => ws.index.collection_name.clone(),
            _ if !c.name.is_empty() => c.name.clone(),
            _ => folder_name(&c.path),
        }
    }

    /// The project switcher of the title bar (ADR 0032): the open project's name; a click
    /// opens the menu of open collections, Open folder…, New collection…, templates,
    /// recents and Close. `None` on the welcome screen.
    pub fn render_project_switch(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name = self.project_name()?;
        let p = pal(cx);
        let menu = self.colls.menu_open.then(|| self.coll_menu(cx));
        let failed = self
            .coll_active()
            .and_then(|i| self.settings.open_collections.get(i))
            .is_some_and(|c| self.colls.failed.contains(&c.path));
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
                            "Project {name}: switch, open or close\nNext collection {}, previous {}",
                            crate::actions::collection_keys_label(true),
                            crate::actions::collection_keys_label(false),
                        )))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.colls.menu_open = !this.colls.menu_open;
                            cx.notify();
                        }))
                        .children(failed.then(|| icon("triangle-alert", 12.0, p.c(p.err))))
                        .child(div().min_w_0().truncate().child(name))
                        .child(icon("chevrons-up-down", 12.0, p.c(p.faint))),
                )
                .children(menu)
                .into_any_element(),
        )
    }

    /// The project menu: open collections (switch, close), open, create, from a
    /// template, recent folders not open, Close.
    fn coll_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let open = &self.settings.open_collections;
        let active = self.coll_active();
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
        let opened: Vec<AnyElement> = open
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let on = active == Some(i);
                let failed = self.colls.failed.contains(&c.path);
                let name = self.coll_label(c);
                crate::qa::idiv(("coll-tab", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(28.))
                    .pl(s(8.))
                    .pr(s(4.))
                    .rounded(s(radius::S + 1.0))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                    .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    .tooltip(crate::ui::tip(c.path.display().to_string()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.switch_collection(i, window, cx);
                    }))
                    .child(div().w(s(14.)).flex_none().map(|d| {
                        if failed {
                            d.child(icon("triangle-alert", 13.0, p.c(p.err)))
                        } else {
                            d.children(on.then(|| icon("check", 14.0, p.c(p.accent))))
                        }
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        crate::qa::idiv(("coll-close", i))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(s(20.))
                            .rounded(s(radius::S))
                            .hover(move |h| h.bg(p.c(p.border)))
                            .tooltip(crate::ui::tip("Close"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_collection(i, window, cx);
                            }))
                            .child(icon("x", 12.0, p.c(p.faint))),
                    )
                    .into_any_element()
            })
            .collect();
        let rows = div()
            .when(!opened.is_empty(), |d| {
                d.child(div().px(s(8.)).py(s(4.)).child(label("Open", p)))
                    .children(opened)
                    .child(menu_sep(p))
            })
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
            .child(
                menu_item(
                    "coll-new",
                    Some("file-plus"),
                    "New collection…",
                    None,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    close(this);
                    this.open_new_collection(window, cx);
                })),
            )
            .child(
                menu_item(
                    "coll-template",
                    Some("layers"),
                    "Start from a template…",
                    None,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    close(this);
                    this.open_new_collection_from_template(window, cx);
                })),
            )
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
            .when_some(active, |d, i| {
                d.child(menu_sep(p)).child(
                    menu_item("proj-close", Some("x"), "Close", None, false, p).on_click(
                        cx.listener(move |this, _, window, cx| {
                            close(this);
                            this.close_collection(i, window, cx);
                        }),
                    ),
                )
            });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn list(n: usize) -> Vec<OpenCollection> {
        (0..n)
            .map(|i| OpenCollection {
                path: PathBuf::from(format!("/c/{i}")),
                name: format!("c{i}"),
            })
            .collect()
    }

    #[test]
    fn closing_picks_the_right_neighbour_then_the_left() {
        assert_eq!(after_close(1, 0), None);
        assert_eq!(after_close(3, 0), Some(0));
        assert_eq!(after_close(3, 1), Some(1));
        assert_eq!(after_close(3, 2), Some(1));
    }

    #[test]
    fn stepping_wraps_around() {
        assert_eq!(step(0, 0, 1), None);
        assert_eq!(step(3, 2, 1), Some(0));
        assert_eq!(step(3, 0, -1), Some(2));
        assert_eq!(step(3, 1, 1), Some(2));
    }

    #[test]
    fn position_finds_roots() {
        let l = list(3);
        assert_eq!(position(&l, Path::new("/c/2")), Some(2));
        assert_eq!(position(&l, Path::new("/c/9")), None);
    }

    #[test]
    fn open_tabs_survive_a_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.toml");
        let s = crate::model::Settings {
            open_collections: list(3),
            active_collection: 2,
            ..Default::default()
        };
        s.save(&p);
        let back = crate::model::Settings::load(&p);
        assert_eq!(back.open_collections, list(3));
        assert_eq!(back.active_collection, 2);
    }

    // ---- the strip in a real window -------------------------------------------

    use gpui::{Entity, TestAppContext, VisualTestContext};

    use crate::e2e_tests::{Collection, open_view, wait_until};

    /// A collection with one request; returns it, its canonical root and the request path.
    fn coll(name: &str) -> (Collection, PathBuf, String) {
        let mut c = Collection::new();
        let rel = c.request(name, "GET", "/x", "", "");
        let root = rigel_model::portable::canonicalize(&c.dir).unwrap();
        (c, root, rel)
    }

    /// A window with no collection; `keep` persists settings and sessions (not a demo run).
    fn app(cx: &mut TestAppContext, keep: bool) -> (Entity<AppView>, &mut VisualTestContext) {
        if keep {
            // This thread's own settings file: start from nothing.
            let _ = std::fs::remove_file(crate::model::settings_path());
        }
        open_view(cx, move |window, cx| AppView::new(window, cx, None, !keep))
    }

    fn open(view: &Entity<AppView>, cx: &mut VisualTestContext, root: &Path) {
        let r = root.to_owned();
        cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(r, window, cx)));
    }

    fn ws_is(view: &Entity<AppView>, cx: &mut VisualTestContext, root: &Path, what: &str) {
        wait_until(cx, what, |c| {
            view.read_with(c, |v, _| {
                v.ws.as_ref().is_some_and(|w| w.root == root) && v.opening.is_none()
            })
        });
    }

    fn roots(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        view.read_with(cx, |v, _| {
            v.settings
                .open_collections
                .iter()
                .map(|c| c.path.clone())
                .collect()
        })
    }

    /// Open A, edit a request without saving, open B, switch back: A's tabs and the
    /// draft come back (no prompt), the file on disk is untouched; reopening A does
    /// not duplicate its tab; closing tabs activates the neighbour, then the welcome
    /// screen; the strip survives in the settings for a new window.
    #[gpui::test]
    fn switching_keeps_tabs_and_drafts(cx: &mut TestAppContext) {
        let (view, cx) = app(cx, true);
        let (a, ra, rel_a) = coll("Alpha");
        let (_b, rb, _) = coll("Beta");

        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A to open");
        let rel = rel_a.clone();
        cx.update(|window, app| view.update(app, |v, cx| v.open_request(&rel, window, cx)));
        let edited = "http://127.0.0.1:9/edited";
        view.update(cx, |v, cx| {
            let draft = v.tabs[0].live.as_ref().unwrap().draft.clone();
            draft.update(cx, |d, cx| d.set_url_text(edited, cx));
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.tabs[0].dirty));
        let on_disk = std::fs::read_to_string(a.dir.join(&rel_a)).unwrap();

        // Open B: no prompt, two tabs, B active.
        open(&view, cx, &rb);
        assert!(view.read_with(cx, |v, _| v.confirm.is_none()), "no prompt");
        ws_is(&view, cx, &rb, "B to open");
        assert_eq!(roots(&view, cx), vec![ra.clone(), rb.clone()]);
        assert_eq!(view.read_with(cx, |v, _| v.coll_active()), Some(1));

        // Back to A: its request tab and the draft are restored.
        cx.update(|window, app| view.update(app, |v, cx| v.switch_collection(0, window, cx)));
        ws_is(&view, cx, &ra, "A to reopen");
        cx.update(|window, app| view.update(app, |v, cx| v.activate(0, window, cx)));
        view.read_with(cx, |v, cx| {
            assert_eq!(v.coll_active(), Some(0));
            assert_eq!(v.tabs.len(), 1);
            assert_eq!(v.tabs[0].src.as_deref(), Some(rel_a.as_str()));
            assert!(v.tabs[0].dirty, "still unsaved");
            let d = v.tabs[0].live.as_ref().unwrap().draft.read(cx);
            assert_eq!(d.request.url, edited);
        });
        assert_eq!(
            std::fs::read_to_string(a.dir.join(&rel_a)).unwrap(),
            on_disk,
            "the draft was not written into the collection"
        );

        // Opening A again only activates its tab.
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A again");
        assert_eq!(roots(&view, cx).len(), 2);

        // The strip is persisted: a new window brings it back.
        let saved = crate::model::Settings::load(&crate::model::settings_path());
        assert_eq!(
            saved
                .open_collections
                .iter()
                .map(|c| c.path.clone())
                .collect::<Vec<_>>(),
            vec![ra.clone(), rb.clone()]
        );
        assert_eq!(saved.open_collections[0].name, "e2e");

        // Close the active tab (A, with its draft): B becomes active, no prompt.
        cx.update(|window, app| view.update(app, |v, cx| v.close_collection(0, window, cx)));
        assert!(view.read_with(cx, |v, _| v.confirm.is_none()), "no prompt");
        ws_is(&view, cx, &rb, "B after closing A");
        assert_eq!(roots(&view, cx), vec![rb.clone()]);

        // Close the last tab: the welcome screen.
        cx.update(|window, app| view.update(app, |v, cx| v.close_collection(0, window, cx)));
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(v.ws.is_none());
            assert!(v.settings.open_collections.is_empty());
        });

        // A's draft was kept in its session through all of that.
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A from the welcome screen");
        cx.update(|window, app| view.update(app, |v, cx| v.activate(0, window, cx)));
        view.read_with(cx, |v, cx| {
            let d = v.tabs[0].live.as_ref().unwrap().draft.read(cx);
            assert_eq!(d.request.url, edited);
        });

        // A new window restores the strip and opens its active tab.
        open(&view, cx, &rb);
        ws_is(&view, cx, &rb, "B again");
        let base: &mut TestAppContext = cx;
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<AppView>>>> = Default::default();
        let s2 = slot.clone();
        let window = base.add_window(move |window, cx| {
            let v = cx.new(|cx| AppView::new(window, cx, None, false));
            *s2.borrow_mut() = Some(v.clone());
            gpui_component::Root::new(v, window, cx)
        });
        let view2 = slot.borrow().clone().unwrap();
        let cx2 = VisualTestContext::from_window(window.into(), base).into_mut();
        assert_eq!(roots(&view2, cx2), vec![ra.clone(), rb.clone()]);
        cx2.update(|window, app| view2.update(app, |v, cx| v.restore_collection_tabs(window, cx)));
        ws_is(&view2, cx2, &rb, "the active tab after a restart");
        let _ = std::fs::remove_file(crate::model::settings_path());
    }

    /// A demo run keeps no session: leaving or closing a collection with unsaved
    /// edits asks first, as before collection tabs.
    #[gpui::test]
    fn without_a_session_store_it_still_asks(cx: &mut TestAppContext) {
        let (view, cx) = app(cx, false);
        let (a, ra, rel_a) = coll("Alpha");
        let (_b, rb, _) = coll("Beta");
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A to open");
        cx.update(|window, app| view.update(app, |v, cx| v.open_request(&rel_a, window, cx)));
        view.update(cx, |v, cx| {
            let draft = v.tabs[0].live.as_ref().unwrap().draft.clone();
            draft.update(cx, |d, cx| d.set_url_text("http://127.0.0.1:9/e", cx));
        });
        cx.run_until_parked();
        open(&view, cx, &rb);
        view.read_with(cx, |v, _| {
            assert!(matches!(
                v.confirm,
                Some(Confirm::Unsaved {
                    then: AfterUnsaved::Open(_),
                    count: 1
                })
            ));
            assert_eq!(v.ws.as_ref().unwrap().root, ra);
        });
        view.update(cx, |v, cx| {
            v.confirm = None;
            cx.notify();
        });
        cx.update(|window, app| view.update(app, |v, cx| v.close_collection(0, window, cx)));
        view.read_with(cx, |v, _| {
            assert!(matches!(
                v.confirm,
                Some(Confirm::Unsaved {
                    then: AfterUnsaved::Close(_),
                    ..
                })
            ));
            assert_eq!(v.settings.open_collections.len(), 1, "nothing closed yet");
        });
    }

    /// A tab whose folder was deleted shows the failed card and can be closed from it.
    #[gpui::test]
    fn a_deleted_collection_fails_in_place_and_closes(cx: &mut TestAppContext) {
        let (view, cx) = app(cx, false);
        let (a, ra, _) = coll("Alpha");
        let (_b, rb, _) = coll("Beta");
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A to open");
        open(&view, cx, &rb);
        ws_is(&view, cx, &rb, "B to open");
        std::fs::remove_dir_all(&a.dir).unwrap();

        cx.update(|window, app| view.update(app, |v, cx| v.switch_collection(0, window, cx)));
        wait_until(cx, "the failed card", |c| {
            view.read_with(c, |v, _| {
                matches!(v.opening, Some(OpenState::Failed { .. }))
            })
        });
        view.read_with(cx, |v, _| {
            assert_eq!(v.coll_active(), Some(0), "the failed tab is highlighted");
            assert!(v.colls.failed.contains(&ra));
            assert_eq!(v.ws.as_ref().unwrap().root, rb, "B stays loaded");
        });
        cx.update(|window, app| view.update(app, |v, cx| v.close_collection_now(&ra, window, cx)));
        view.read_with(cx, |v, _| {
            assert!(v.opening.is_none());
            assert_eq!(v.ws.as_ref().unwrap().root, rb);
            assert_eq!(v.coll_active(), Some(0));
            assert_eq!(v.settings.open_collections.len(), 1);
        });
    }

    /// "Just start" gets a tab labelled Scratch, and switching to it opens scratch mode.
    #[gpui::test]
    fn scratch_has_a_tab(cx: &mut TestAppContext) {
        let _turn = crate::scratch::tests::scratch_turn();
        let (view, cx) = app(cx, false);
        let (a, ra, _) = coll("Alpha");
        cx.update(|window, app| view.update(app, |v, cx| v.just_start(window, cx)));
        wait_until(cx, "scratch to open", |c| {
            view.read_with(c, |v, _| v.is_scratch())
        });
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A to open");
        view.read_with(cx, |v, _| {
            let c = &v.settings.open_collections;
            assert_eq!(c.len(), 2);
            assert_eq!(c[0].name, crate::scratch::SCRATCH_NAME);
        });
        cx.update(|window, app| view.update(app, |v, cx| v.step_collection(-1, window, cx)));
        wait_until(cx, "scratch again", |c| {
            view.read_with(c, |v, _| v.is_scratch() && v.opening.is_none())
        });
        assert_eq!(view.read_with(cx, |v, _| v.coll_active()), Some(0));
    }

    /// The project switcher opens its menu on a click at its drawn bounds, the menu lists
    /// the open collections and switches on a click, and Escape closes it (QA A3.2).
    #[gpui::test]
    fn escape_closes_the_collection_menu(cx: &mut TestAppContext) {
        let (view, cx) = app(cx, false);
        let (a, ra, _) = coll("Alpha");
        let (b, rb, _) = coll("Beta");
        open(&view, cx, &a.dir);
        ws_is(&view, cx, &ra, "A to open");
        open(&view, cx, &b.dir);
        ws_is(&view, cx, &rb, "B to open");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let sw = cx.debug_bounds("proj-switch").expect("switcher drawn");
        cx.simulate_click(sw.center(), gpui::Modifiers::none());
        assert!(
            view.read_with(cx, |v, _| v.colls.menu_open),
            "the switcher opens the menu"
        );
        cx.simulate_keystrokes("escape");
        assert!(
            view.read_with(cx, |v, _| !v.colls.menu_open),
            "Escape closes the menu"
        );
        // Open it again and switch to Alpha from its row.
        cx.simulate_click(sw.center(), gpui::Modifiers::none());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let row = cx.debug_bounds("coll-tab-0").expect("Alpha listed");
        assert!(cx.debug_bounds("coll-tab-1").is_some(), "Beta listed");
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        ws_is(&view, cx, &ra, "Alpha from the menu");
        assert!(view.read_with(cx, |v, _| !v.colls.menu_open));
    }

    /// ⌃⌘] / ⌃⌘[ (Ctrl+Alt+] / Ctrl+Alt+[ elsewhere) step through the collection tabs
    /// and wrap around; the palette shows the same keys, the tab tooltip names them, and
    /// nothing else is bound to them.
    #[gpui::test]
    fn shortcuts_step_through_collections(cx: &mut TestAppContext) {
        let (view, cx) = app(cx, false);
        let colls: Vec<_> = ["Alpha", "Beta", "Gamma"].map(coll).into_iter().collect();
        for (c, root, _) in &colls {
            open(&view, cx, &c.dir);
            ws_is(&view, cx, root, "a collection to open");
        }
        let (next, prev) = if cfg!(target_os = "macos") {
            ("ctrl-cmd-]", "ctrl-cmd-[")
        } else {
            ("ctrl-alt-]", "ctrl-alt-[")
        };
        cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
        // Gamma (2) → wraps to Alpha (0) → Beta (1); then back: Alpha (0) → Gamma (2).
        for (keys, want) in [(next, 0), (next, 1), (prev, 0), (prev, 2)] {
            cx.simulate_keystrokes(keys);
            ws_is(
                &view,
                cx,
                &colls[want].1,
                &format!("{keys} to open #{want}"),
            );
            assert_eq!(view.read_with(cx, |v, _| v.coll_active()), Some(want));
        }
        // The keys work while a text field has focus (the sidebar filter).
        cx.update(|w, a| view.update(a, |v, cx| v.filter.update(cx, |s, cx| s.focus(w, cx))));
        cx.simulate_keystrokes(next);
        ws_is(&view, cx, &colls[0].1, "the shortcut from a text field");
        // One binding each, and the palette shows the same keys.
        cx.update(|w, _| {
            assert_eq!(
                w.bindings_for_action(&crate::actions::NextCollection).len(),
                1
            );
            assert_eq!(
                w.bindings_for_action(&crate::actions::PrevCollection).len(),
                1
            );
            for b in w.bindings_for_action(&crate::actions::NextCollection) {
                let got: Vec<String> = b.keystrokes().iter().map(|k| k.unparse()).collect();
                assert_eq!(got, [next]);
            }
        });
        for (title, keys) in [
            ("Next collection", crate::actions::NEXT_COLLECTION_KEYS),
            ("Previous collection", crate::actions::PREV_COLLECTION_KEYS),
        ] {
            let cmd = crate::palette::COMMANDS
                .iter()
                .find(|c| c.title == title)
                .unwrap();
            assert_eq!(cmd.keys, keys);
        }
        // No other action answers the same keystrokes.
        for keys in [next, prev] {
            let ks = gpui::Keystroke::parse(keys).unwrap();
            let n = cx.update(|_, a| {
                a.key_bindings()
                    .borrow()
                    .bindings()
                    .filter(|b| {
                        b.keystrokes().len() == 1 && b.keystrokes()[0].unparse() == ks.unparse()
                    })
                    .count()
            });
            assert_eq!(n, 1, "{keys} is bound once");
        }
        let label = crate::actions::collection_keys_label(true);
        assert!(
            label.ends_with(']') && crate::actions::collection_keys_label(false).ends_with('[')
        );
    }

    /// At the minimum window width with several collections open and a long project name,
    /// the switcher truncates and the title-bar controls stay inside the window; no
    /// collection tabs are drawn (ADR 0032).
    #[gpui::test]
    fn a_long_project_name_in_a_narrow_window_never_pushes_the_controls_out(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = app(cx, false);
        cx.simulate_resize(gpui::size(gpui::px(760.), gpui::px(600.)));
        let colls: Vec<_> = (0..4)
            .map(|i| coll(&format!("A collection with a very long name number {i}")))
            .collect();
        for (c, root, _) in &colls {
            open(&view, cx, &c.dir);
            ws_is(&view, cx, root, "a collection to open");
        }
        assert_eq!(roots(&view, cx).len(), 4);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let palette = cx
            .debug_bounds("open-palette")
            .expect("palette button drawn");
        let sw = cx.debug_bounds("proj-switch").expect("switcher drawn");
        let width = gpui::px(760.);
        assert!(palette.right() <= width, "palette button at {palette:?}");
        assert!(sw.right() <= palette.left(), "switcher before the controls");
        assert!(sw.size.width <= gpui::px(PROJECT_MAX_W + 1.));
        assert!(cx.debug_bounds("coll-strip").is_none(), "no tab strip");
        assert!(
            cx.debug_bounds("coll-tab-0").is_none(),
            "no tabs in the title bar"
        );
    }
}
