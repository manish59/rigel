//! "Just start": a blank request with no folder to choose.
//!
//! Scratch mode opens an empty, app-owned collection in the app data directory
//! (`<data dir>/scratch-project/collections/scratch`, a project of its own, never inside a
//! user folder) so environments and Send work exactly as in a collection. Scratch requests stay unsaved tabs:
//! they live in the session restore store and come back next launch. Save
//! (⌘S) moves them into a new collection (the "New collection" dialog) or an
//! existing one; nothing is written to a user folder before that.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gpui::prelude::*;
use gpui::{AnyElement, Context, PathPromptOptions, Window, div};
use rigel_model::Request;
use rigel_workspace::scaffold::{self, Template};

use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{font, pal, s};
use crate::ui::{BtnKind, BtnSize, button, kbd, mod_key};

/// Name of the scratch collection (sidebar title, window title).
pub const SCRATCH_NAME: &str = "Scratch";

/// The scratch project (app data, not a user folder): its environments and connections.
fn scratch_project() -> PathBuf {
    crate::paths::data_dir().join("scratch-project")
}

/// Where the scratch collection lives: `collections/scratch` of the scratch project.
pub fn scratch_root() -> PathBuf {
    scratch_project()
        .join(rigel_model::project::COLLECTIONS_DIR)
        .join(scaffold::collection_dir_name(SCRATCH_NAME))
}

fn canonical_root() -> &'static OnceLock<PathBuf> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    &ROOT
}

/// True when `root` is the scratch collection.
pub fn is_scratch_root(root: &Path) -> bool {
    root == scratch_root() || canonical_root().get().is_some_and(|r| r == root)
}

/// Create the scratch collection if missing (empty template, trusted) and
/// return its canonical root.
pub fn ensure_scratch() -> Result<PathBuf, String> {
    let root = scratch_root();
    if !root.join(rigel_model::fs::COLLECTION_FILE).exists() {
        // The scratch project with the collection in it (ADR 0030).
        match scaffold::create_collection(&scratch_project(), SCRATCH_NAME, Template::Empty) {
            // Created concurrently: fine.
            Ok(_) | Err(rigel_workspace::WorkspaceError::AlreadyCollection(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    crate::trust::WorkspaceTrust::trust_created(&root);
    let canon = rigel_model::portable::canonicalize(&root).unwrap_or(root);
    let _ = canonical_root().set(canon.clone());
    Ok(canon)
}

/// Write `reqs` as request files at the top of the collection `root`, with
/// free file names and sequence numbers after the existing top-level requests.
/// Returns their collection-relative paths.
pub fn write_requests(root: &Path, reqs: &[Request]) -> Result<Vec<String>, String> {
    if !root.join(rigel_model::fs::COLLECTION_FILE).exists() {
        return Err(format!(
            "{} is not a Rigel project (no rigel.toml)",
            root.display()
        ));
    }
    let existing = std::fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
        .count() as u32;
    let mut out = Vec::with_capacity(reqs.len());
    for (i, req) in reqs.iter().enumerate() {
        let mut req = req.clone();
        if req.name.trim().is_empty() {
            req.name = "Untitled".into();
        }
        req.seq = existing + i as u32 + 1;
        let slug = rigel_model::fs::slugify(&req.name);
        let mut file = format!("{slug}.req.toml");
        let mut n = 2;
        while root.join(&file).exists() {
            file = format!("{slug}-{n}.req.toml");
            n += 1;
        }
        rigel_model::fs::save_request(&root.join(&file), &req).map_err(|e| e.to_string())?;
        out.push(file);
    }
    Ok(out)
}

impl AppView {
    /// True when the open collection is the scratch collection.
    pub fn is_scratch(&self) -> bool {
        self.ws.as_ref().is_some_and(|w| is_scratch_root(&w.root))
    }

    /// Welcome → "Just start": open the scratch collection with a blank request
    /// (or the scratch requests kept from last time).
    pub fn just_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job = runtime().spawn_blocking(ensure_scratch);
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok(root) => {
                    this.welcome.scratch_saved = None;
                    this.welcome.fresh_root = Some(root.clone());
                    this.open_workspace(root, window, cx);
                }
                Err(e) => {
                    this.welcome.message = Some(format!("Cannot start: {e}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open a blank, unsaved "Untitled" request and focus its URL field.
    pub fn new_blank_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.push_tab_pub(None, Request::new("Untitled", "GET", ""), false);
        self.activate(ix, window, cx);
        self.url_input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Type picker in scratch mode: every choice becomes an unsaved tab.
    /// Returns `false` when the choice is not handled here.
    pub(crate) fn pick_scratch_type(
        &mut self,
        choice: crate::panels::protocols::picker::Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::panels::protocols::picker::Choice;
        match choice {
            Choice::Http => self.new_blank_tab(window, cx),
            Choice::GraphQl => {
                let mut r = crate::panels::protocols::picker::graphql_request(0);
                r.name = "Untitled".into();
                r.url.clear();
                let ix = self.push_tab_pub(None, r, true);
                self.activate(ix, window, cx);
            }
            other => match other.saved_kind() {
                Some((kind, source)) => self.new_scratch_kind(kind, source, window, cx),
                None => return false,
            },
        }
        true
    }

    /// Every scratch tab's request, in tab order.
    pub(crate) fn scratch_requests(&self, cx: &gpui::App) -> Vec<Request> {
        self.tabs
            .iter()
            .filter(|t| t.src.is_none())
            .filter_map(|t| match (&t.live, &t.pending) {
                (Some(l), _) => Some(match &l.proto {
                    Some(pr) => pr.view.to_request(&l.draft.read(cx).request, cx),
                    None => l.draft.read(cx).request.clone(),
                }),
                (None, Some(p)) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// ⌘S in scratch mode: ask which project to save into (a recent one, one picked, or a
    /// new one), or an existing collection (ADR 0033).
    pub fn save_scratch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scratch_requests(cx).is_empty() {
            self.toast("Nothing to save yet", cx);
            return;
        }
        self.open_new_collection(window, cx);
        if let Some(d) = self.welcome.new_collection.as_mut() {
            d.scratch = true;
            // Never into the scratch project: a new project, or one picked in the dialog.
            d.parent = crate::new_collection::default_parent();
        }
        cx.notify();
    }

    /// "Save to existing collection…": pick a collection folder and move the
    /// scratch requests into it.
    pub(crate) fn save_scratch_to_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save into this project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(root) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.move_scratch_into(root, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Write the scratch requests into the collection `root`, close them here
    /// and open `root` with them.
    pub(crate) fn move_scratch_into(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut reqs = self.scratch_requests(cx);
        if let Some(d) = self.welcome.new_collection.as_mut() {
            d.busy = true;
        }
        let r2 = root.clone();
        let from = self.ws.as_ref().map(|w| w.root.clone());
        let job = runtime().spawn_blocking(move || {
            // Database connections (and their environment values and keychain entries)
            // the requests use come along, so they work in the collection.
            let carried = match &from {
                Some(from) if r2.join(rigel_model::fs::COLLECTION_FILE).exists() => {
                    crate::panels::database::carry::carry_connections(
                        from,
                        &r2,
                        &mut reqs,
                        crate::panels::env::secrets::default_store().as_ref(),
                    )
                }
                _ => Default::default(),
            };
            write_requests(&r2, &reqs).map(|p| (p, carried))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok((paths, carried)) => {
                    crate::panels::database::connections_changed(cx);
                    for (old, new) in &carried.renamed {
                        this.toast(
                            format!(
                                "The project already has a different connection named {old}: \
                                 saved yours as {new}"
                            ),
                            cx,
                        );
                    }
                    for w in &carried.warnings {
                        this.toast(w.clone(), cx);
                    }
                    this.welcome.new_collection = None;
                    // The requests now live in `root`: drop them from scratch
                    // (the session store is rewritten on open).
                    this.close_all_protos(cx);
                    this.tabs.retain(|t| t.src.is_some());
                    this.active = 0;
                    let n = paths.len();
                    let root = rigel_model::portable::canonicalize(&root).unwrap_or(root);
                    this.welcome.fresh_root = Some(root.clone());
                    this.welcome.open_after = paths;
                    this.toast(
                        format!(
                            "Saved {n} scratch request{} to {}",
                            if n == 1 { "" } else { "s" },
                            root.display()
                        ),
                        cx,
                    );
                    this.open_workspace(root, window, cx);
                }
                Err(e) => {
                    if let Some(d) = this.welcome.new_collection.as_mut() {
                        d.busy = false;
                        d.error = Some(e.clone());
                    } else {
                        this.toast(format!("Save failed: {e}"), cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Scratch requests kept from the last session (read once for the welcome screen).
    pub(crate) fn scratch_saved_count(&mut self) -> usize {
        if let Some(n) = self.welcome.scratch_saved {
            return n;
        }
        // Sessions are per project (ADR 0035): the scratch project's.
        let root = scratch_project();
        let n = if root.exists() {
            let root = rigel_model::portable::canonicalize(&root).unwrap_or(root);
            let path = rigel_workspace::session_file(&self.cache_dir, &root);
            rigel_workspace::load_session(&path)
                .tabs
                .iter()
                .filter(|t| t.request_path.is_none() && t.draft.is_some())
                .count()
        } else {
            0
        };
        self.welcome.scratch_saved = Some(n);
        n
    }
}

/// Sidebar body in scratch mode.
pub fn scratch_sidebar_hint(cx: &mut Context<AppView>) -> AnyElement {
    let p = pal(cx);
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(s(8.))
        .p(s(16.))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child("Unsaved scratch requests"),
        )
        .child(div().text_align(gpui::TextAlign::Center).child(
            "Nothing is written to a folder until you save. They are kept for your next launch.",
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(s(4.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(kbd(&format!("{}S", mod_key()), p))
                .child("saves them to a folder"),
        )
        .child(
            // Every kind (HTTP, GraphQL, database, Kafka, messaging, WebSocket, gRPC…), not
            // only HTTP: the picker creates unsaved scratch tabs here.
            button(
                "sb-scratch-new",
                "New request…",
                Some("file-plus"),
                BtnKind::Secondary,
                BtnSize::Sm,
                false,
                p,
            )
            .tooltip(crate::ui::tip(format!(
                "HTTP, GraphQL, database, Kafka, messaging, WebSocket, gRPC ({}N)",
                mod_key()
            )))
            .on_click(cx.listener(|this, _, _window, cx| this.show_type_picker(String::new(), cx))),
        )
        .into_any_element()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn writes_requests_with_free_names_and_seq() {
        let dir = tempfile::tempdir().unwrap();
        let root = scaffold::create_collection_in(dir.path(), "Shop", Template::Empty).unwrap();
        let mut a = Request::new("Untitled", "GET", "http://127.0.0.1:1/a");
        a.seq = 9;
        let b = Request::new("", "POST", "http://127.0.0.1:1/b");
        let paths = write_requests(&root, &[a, b]).unwrap();
        assert_eq!(paths, ["untitled.req.toml", "untitled-2.req.toml"]);
        let c = rigel_model::fs::load_collection(&root).unwrap();
        assert_eq!(c.root.items.len(), 2);
        let again = write_requests(&root, &[Request::new("Untitled", "GET", "")]).unwrap();
        assert_eq!(again, ["untitled-3.req.toml"]);
        let r = rigel_workspace::load_request(&root.join(&again[0])).unwrap();
        assert_eq!(r.seq, 3);
    }

    /// Every scratch flow in one test: the scratch collection is shared by the
    /// test process.
    #[gpui::test]
    fn just_start_save_and_restore(cx: &mut gpui::TestAppContext) {
        use crate::e2e_tests::open_view;
        let _turn = scratch_turn();
        let (view, cx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));

        // Just start: scratch opens with one blank, focused request.
        cx.update(|window, app| view.update(app, |v, cx| v.just_start(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "scratch to open", |v| {
            v.is_scratch() && !v.tabs.is_empty()
        });
        view.read_with(cx, |v, cx| {
            let ws = v.ws.as_ref().unwrap();
            assert!(ws.index.requests().is_empty());
            // The scratch project's one environment, `local`, with only `base_url`.
            assert_eq!(ws.envs.len(), 1);
            assert_eq!(ws.envs[0].variables.len(), 1);
            assert_eq!(ws.envs[0].variables[0].key, "base_url");
            assert!(!v.settings.recent.iter().any(|r| is_scratch_root(r)));
            assert_eq!(v.tabs.len(), 1);
            assert!(v.tabs[0].src.is_none());
            let live = v.tabs[0].live.as_ref().unwrap();
            assert_eq!(live.draft.read(cx).request.url, "");
        });
        assert!(cx.update(|window, app| {
            let v = view.read(app);
            gpui::Focusable::focus_handle(v.url_input.read(app), app).is_focused(window)
        }));

        // Type a URL; the request is kept in the session store, quitting does not prompt.
        let url = "http://127.0.0.1:9/scratch";
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                let draft = v.tabs[0].live.as_ref().unwrap().draft.clone();
                draft.update(cx, |d, cx| d.set_url_text(url, cx));
                v.tabs[0].dirty = true;
                assert!(v.should_close(cx));
                assert!(v.confirm.is_none());
            })
        });
        // Nothing was written into the scratch folder.
        let root = view.read_with(cx, |v, _| v.ws.as_ref().unwrap().root.clone());
        assert!(
            rigel_model::fs::load_collection(&root)
                .unwrap()
                .root
                .items
                .is_empty()
        );

        // Back to the welcome screen and "Just start" again: the request comes back.
        cx.update(|_, app| view.update(app, |v, cx| v.close_workspace(cx)));
        assert_eq!(view.update(cx, |v, _| v.scratch_saved_count()), 1);
        cx.update(|window, app| view.update(app, |v, cx| v.just_start(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "scratch to reopen", |v| {
            v.is_scratch() && !v.tabs.is_empty()
        });
        cx.update(|window, app| view.update(app, |v, cx| v.activate(0, window, cx)));
        view.read_with(cx, |v, cx| {
            assert_eq!(v.tabs.len(), 1);
            let live = v.tabs[0].live.as_ref().unwrap();
            assert_eq!(live.draft.read(cx).request.url, url);
        });

        // Save (Cmd-S) asks where; a new collection receives the request.
        let parent = tempfile::tempdir().unwrap();
        let p2 = parent.path().to_owned();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.save(window, cx);
                let d = v.welcome.new_collection.as_mut().expect("save dialog");
                assert!(d.scratch);
                d.parent = p2;
                v.create_new_collection(window, cx);
            })
        });
        crate::e2e_tests::wait_until(cx, "the new folder to open", |c| {
            view.read_with(c, |v, _| {
                v.ws.as_ref().is_some_and(|w| !is_scratch_root(&w.root))
                    && v.tabs.iter().any(|t| t.src.is_some())
            })
        });
        // Outside a project the new folder becomes one, the collection below it.
        let new_root =
            rigel_model::portable::canonicalize(&parent.path().join("my-api/collections/my-api"))
                .unwrap();
        view.read_with(cx, |v, _| {
            assert_eq!(v.ws.as_ref().unwrap().root, new_root);
            assert_eq!(v.tabs.len(), 1);
            assert_eq!(v.tabs[0].src.as_deref(), Some("untitled.req.toml"));
        });
        let saved = rigel_workspace::load_request(&new_root.join("untitled.req.toml")).unwrap();
        assert_eq!(saved.url, url);
        // Scratch is empty now.
        cx.update(|_, app| view.update(app, |v, cx| v.close_workspace(cx)));
        assert_eq!(view.update(cx, |v, _| v.scratch_saved_count()), 0);
    }

    #[test]
    fn refuses_a_folder_that_is_not_a_collection() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_requests(dir.path(), &[Request::new("x", "GET", "")]).unwrap_err();
        assert!(err.contains("not a Rigel project"), "{err}");
    }

    #[test]
    fn scratch_lives_in_app_data_and_is_empty() {
        let _turn = scratch_turn();
        let root = ensure_scratch().unwrap();
        assert!(is_scratch_root(&root));
        assert!(
            root.starts_with(
                rigel_model::portable::canonicalize(&crate::paths::data_dir()).unwrap()
            )
        );
        let c = rigel_model::fs::load_collection(&root).unwrap();
        assert_eq!(c.meta.name, SCRATCH_NAME);
        // The scratch project starts with `local`, holding only `base_url` (ADR 0033).
        assert_eq!(c.environments.len(), 1);
        assert_eq!(c.environments[0].variables.len(), 1);
        assert!(!crate::trust::WorkspaceTrust::open(&root).show_banner());
    }

    /// The scratch sidebar's "New request…" offers every kind: a database tab can be made
    /// without the command palette.
    #[gpui::test]
    fn scratch_new_request_offers_every_kind(cx: &mut gpui::TestAppContext) {
        use crate::e2e_tests::open_view;
        use crate::panels::protocols::picker::Choice;
        let _turn = scratch_turn();
        let (view, cx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));
        cx.update(|window, app| view.update(app, |v, cx| v.just_start(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "scratch to open", |v| {
            v.is_scratch() && !v.tabs.is_empty()
        });
        view.update(cx, |v, cx| v.show_type_picker(String::new(), cx));
        assert!(view.read_with(cx, |v, _| v.tools.protocols.picker.is_some()));
        view.update_in(cx, |v, w, cx| v.pick_type(Choice::Database, w, cx));
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            assert!(v.tools.protocols.picker.is_none());
            assert!(
                v.scratch_requests(cx)
                    .iter()
                    .any(|r| r.kind == rigel_model::RequestKind::Db),
                "a database scratch tab was created"
            );
        });
        // Leave no saved scratch tabs behind for the other scratch tests (they restore
        // them): drop the tabs first so nothing is saved again when the view goes away.
        let session = view.update(cx, |v, _| {
            v.tabs.clear();
            let root = v.ws.as_ref().unwrap().project.project_root.clone();
            rigel_workspace::session_file(&v.cache_dir, &root)
        });
        cx.run_until_parked();
        let _ = std::fs::remove_file(session);
    }

    /// The scratch collection is one folder per process: `cargo test` runs tests on threads
    /// of one process, so scratch tests take turns (nextest runs each in its own process).
    pub(crate) fn scratch_turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }
}
