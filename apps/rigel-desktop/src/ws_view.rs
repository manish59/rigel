//! Project view (ADR 0029, 0030): every collection of a project in one sidebar. The code
//! still says "workspace" for it; the window says "Project".
//!
//! A workspace is a folder holding collection folders (what the open-folder chooser
//! finds). In Workspace view the sidebar shows each collection as a top-level node
//! (name, request count) with its folders and requests below; Collection view is the
//! sidebar as it always was. The choice, the answer to the large-workspace prompt and
//! the collections removed from the view are remembered per workspace folder
//! (`settings.projects`).
//!
//! Only one `Workspace` (collection) is ever live, as with collection tabs: the open
//! collection's rows are the ordinary sidebar rows (`AppView::rows`); the other
//! collections show from their own index, loaded in the background (cached index,
//! then a re-stat), several at a time, never on the UI thread. Clicking a request of
//! another collection opens that collection through the ordinary open path
//! (`AppView::open_workspace`, the same as activating its title-bar tab: drafts are
//! parked in the session store or the Save all / Discard prompt appears), then the
//! request. Environments, connections, trust, variables and the session follow.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, MouseButton, MouseDownEvent,
    SharedString, Subscription, Window, div, px, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use rigel_workspace::{FoundCollection, WorkspaceIndex};

use crate::app::{AppView, CtxMenu, MenuTarget, Row, RowKind};
use crate::chrome::Act;
use crate::exec::runtime;
use crate::model::{SidebarView, WorkspacePref};
use crate::open_ui::folder_name;
use crate::sidebar_index::TreeIndex;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, icon_btn, label};

/// A workspace with more collections than this is "large".
pub const LARGE_COLLECTIONS: usize = 15;
/// A workspace with more requests in all than this is "large".
pub const LARGE_REQUESTS: usize = 3_000;
/// Collections indexed at the same time in the background.
const LOAD_PARALLEL: usize = 4;
/// Up to this many nodes over the other collections, the filter runs on the UI thread.
const SYNC_FILTER_NODES: usize = 5_000;

/// One collection of the workspace.
pub struct Member {
    /// Collection root (canonical spelling).
    pub root: PathBuf,
    /// Path below the workspace folder, `/`-separated.
    pub rel: String,
    /// Collection name (from its manifest).
    pub name: String,
    /// Its flat sidebar index once loaded (the open collection uses the live one).
    pub tree: Option<Arc<TreeIndex>>,
    /// Its expanded folders (the open collection uses `AppView::expanded`).
    pub expanded: HashSet<String>,
    /// Being indexed in the background.
    pub loading: bool,
    /// Indexing failed.
    pub error: Option<String>,
}

impl Member {
    fn new(f: &FoundCollection) -> Self {
        Self {
            root: f.root.clone(),
            rel: f.rel.clone(),
            name: f.name.clone(),
            tree: None,
            expanded: HashSet::new(),
            loading: false,
            error: None,
        }
    }
}

/// The open workspace.
pub struct WsView {
    /// The workspace folder (canonical spelling).
    pub root: PathBuf,
    /// Its collections (hidden ones left out), sorted by path.
    pub members: Vec<Member>,
    /// The search for collections hit a limit (there may be more).
    pub truncated: bool,
    /// Expanded collection nodes (by root).
    pub open: HashSet<PathBuf>,
    /// Number of the newest membership (results for an older one are dropped).
    generation: u64,
}

impl WsView {
    /// Index of the member at `root`.
    pub fn member(&self, root: &Path) -> Option<usize> {
        self.members.iter().position(|m| m.root == root)
    }

    /// Display name of the workspace folder.
    pub fn name(&self) -> String {
        folder_name(&self.root)
    }
}

/// A line of the workspace sidebar.
pub enum WsItem {
    /// A collection node (member index).
    Coll(usize),
    /// Row `n` of the open collection (`AppView::rows`).
    Live(usize),
    /// A row of another collection (member index, row).
    Row(usize, Row),
    /// A note under a collection node (loading, error, empty).
    Note(SharedString),
}

/// What to do once a collection has opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsAfter {
    /// Open this request.
    Open(String),
    /// New request at the top level.
    NewRequest,
    /// New folder at the top level.
    NewFolder,
    /// Collection settings.
    Settings,
    /// The collection runner.
    Run,
    /// The Export dialog for the collection.
    Export,
}

/// A collection node's context-menu action (member index).
#[derive(Clone, Debug)]
pub enum WsAct {
    /// Open the collection (it becomes the active one).
    Open(usize),
    /// New request in it.
    NewRequest(usize),
    /// New folder in it.
    NewFolder(usize),
    /// Run it.
    Run(usize),
    /// Its settings.
    Settings(usize),
    /// Rename it (its manifest name; the folder keeps its name).
    Rename(usize),
    /// Show its folder in the file manager.
    Reveal(usize),
    /// Remove it from the workspace view (nothing is deleted).
    Hide(usize),
    /// Export it (the Export dialog).
    Export(usize),
    /// Export every collection of the workspace.
    ExportWorkspace,
    /// Export one request of the open collection.
    ExportRequest(String),
}

impl WsAct {
    /// Menu icon.
    pub fn icon(&self) -> &'static str {
        match self {
            WsAct::Open(_) => "folder-open",
            WsAct::NewRequest(_) => "file-plus",
            WsAct::NewFolder(_) => "folder-plus",
            WsAct::Run(_) => "play",
            WsAct::Settings(_) => "settings",
            WsAct::Rename(_) => "pencil",
            WsAct::Reveal(_) => "external-link",
            WsAct::Hide(_) => "eye-off",
            WsAct::Export(_) | WsAct::ExportWorkspace | WsAct::ExportRequest(_) => "upload",
        }
    }
}

/// The filter over the other collections.
#[derive(Default)]
pub(crate) struct WsFilter {
    generation: u64,
    /// Normalized query of `matches`.
    query: String,
    /// Matching requests per member root, with the tree they index.
    matches: HashMap<PathBuf, (Arc<TreeIndex>, Arc<crate::sidebar_index::Matches>)>,
    task: Option<gpui::Task<()>>,
}

/// An inline rename of a collection node.
pub(crate) struct CollRename {
    root: PathBuf,
    input: Entity<InputState>,
    _sub: Subscription,
}

/// Workspace-view state of the window.
#[derive(Default)]
pub struct WsHost {
    /// The workspace of the open collection, if it belongs to one.
    pub view: Option<WsView>,
    /// The visible lines in Workspace view.
    pub items: Vec<WsItem>,
    /// A workspace about to be entered: (folder, its collections, truncated).
    want: Option<(PathBuf, Vec<FoundCollection>, bool)>,
    /// Something to do when this collection has opened.
    pending: Option<(PathBuf, WsAfter)>,
    pub(crate) filter: WsFilter,
    rename: Option<CollRename>,
    /// Remove this collection's title-bar tab once another one has opened.
    drop_tab: Option<PathBuf>,
    /// The bulk-import dialog (`bulk_import.rs`).
    pub(crate) bulk: Option<crate::bulk_import::BulkDialog>,
    /// The workspace / request export dialog (`ws_export.rs`).
    pub(crate) export: Option<crate::ws_export::ExportDialog>,
    next_gen: u64,
}

/// `n` `word`s.
fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// True when a workspace of `collections` holding `requests` is large.
pub fn is_large(collections: usize, requests: usize) -> bool {
    collections > LARGE_COLLECTIONS || requests > LARGE_REQUESTS
}

/// Context-menu items of collection node `i`.
pub(crate) fn coll_menu_items(i: usize, view: &AppView) -> Vec<(String, Act, bool)> {
    let active = view
        .wsh
        .view
        .as_ref()
        .and_then(|v| v.members.get(i))
        .zip(view.ws.as_ref())
        .is_some_and(|(m, w)| m.root == w.root);
    let mut v = Vec::new();
    if !active {
        v.push(("Open collection".into(), Act::Ws(WsAct::Open(i)), false));
    }
    v.extend([
        ("New request".into(), Act::Ws(WsAct::NewRequest(i)), false),
        ("New folder".into(), Act::Ws(WsAct::NewFolder(i)), false),
        ("Run collection…".into(), Act::Ws(WsAct::Run(i)), false),
    ]);
    // Checks on the tests themselves need the collection open.
    if active {
        v.extend(
            crate::assure_ui::menu_entries("")
                .into_iter()
                .map(|(l, a)| (l, Act::Assure(a), false)),
        );
    }
    v.extend([
        ("Settings…".into(), Act::Ws(WsAct::Settings(i)), false),
        (
            "Export collection…".into(),
            Act::Ws(WsAct::Export(i)),
            false,
        ),
        (
            "Export project…".into(),
            Act::Ws(WsAct::ExportWorkspace),
            false,
        ),
        ("Rename".into(), Act::Ws(WsAct::Rename(i)), false),
        (
            "Reveal in file manager".into(),
            Act::Ws(WsAct::Reveal(i)),
            false,
        ),
        (
            "Remove from project view".into(),
            Act::Ws(WsAct::Hide(i)),
            false,
        ),
    ]);
    v
}

impl AppView {
    // ---- state ----------------------------------------------------------------

    /// The sidebar shows the workspace (the open collection belongs to one and its
    /// view is Workspace).
    pub fn ws_mode(&self) -> bool {
        let (Some(v), Some(ws)) = (&self.wsh.view, &self.ws) else {
            return false;
        };
        v.member(&ws.root).is_some() && self.ws_pref_view(&v.root) == SidebarView::Workspace
    }

    fn ws_pref(&self, folder: &Path) -> Option<&WorkspacePref> {
        self.settings.projects.iter().find(|w| w.path == folder)
    }

    fn ws_pref_view(&self, folder: &Path) -> SidebarView {
        self.ws_pref(folder).map(|w| w.view).unwrap_or_default()
    }

    /// The open collection belongs to a workspace (the view toggle shows).
    pub fn in_workspace(&self) -> bool {
        match (&self.wsh.view, &self.ws) {
            (Some(v), Some(w)) => v.member(&w.root).is_some(),
            _ => false,
        }
    }

    /// The remembered state of `folder` (created, newest first).
    fn ws_pref_mut(&mut self, folder: &Path) -> &mut WorkspacePref {
        let list = &mut self.settings.projects;
        let ix = match list.iter().position(|w| w.path == folder) {
            Some(i) => i,
            None => {
                list.insert(
                    0,
                    WorkspacePref {
                        path: folder.to_owned(),
                        ..Default::default()
                    },
                );
                list.truncate(32);
                0
            }
        };
        &mut list[ix]
    }

    /// Show Workspace or Collection view for the current workspace.
    pub fn set_sidebar_view(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) else {
            return;
        };
        self.ws_pref_mut(&folder).view = view;
        self.save_settings();
        self.rebuild_rows(cx);
        self.ws_filter_changed(cx);
        cx.notify();
    }

    /// Index into the drawn sidebar list of row `ix` of the open collection.
    pub fn sidebar_list_ix(&self, ix: usize) -> usize {
        if !self.ws_mode() {
            return ix;
        }
        self.wsh
            .items
            .iter()
            .position(|it| matches!(it, WsItem::Live(n) if *n == ix))
            .unwrap_or(ix)
    }

    // ---- entering and leaving ---------------------------------------------------

    /// Open `folder` (holding `found`) as a workspace: its last active collection
    /// (else the first) opens, and the sidebar shows them all.
    pub fn open_as_workspace(
        &mut self,
        folder: PathBuf,
        found: Vec<FoundCollection>,
        truncated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (folder, found) = canonical(folder, found);
        let pref = self.ws_pref(&folder);
        let hidden: Vec<PathBuf> = pref.map(|p| p.hidden.clone()).unwrap_or_default();
        let last = pref.and_then(|p| p.last_active.clone());
        let visible: Vec<&FoundCollection> =
            found.iter().filter(|f| !hidden.contains(&f.root)).collect();
        let target = last
            .filter(|l| visible.iter().any(|f| &f.root == l))
            .or_else(|| visible.first().map(|f| f.root.clone()))
            .or_else(|| found.first().map(|f| f.root.clone()));
        let Some(target) = target else {
            return;
        };
        self.ws_pref_mut(&folder);
        self.save_settings();
        self.wsh.want = Some((folder, found, truncated));
        if self.opening.is_none() && self.ws.as_ref().is_some_and(|w| w.root == target) {
            // Already open: only the sidebar changes.
            self.ws_entered(&target, cx);
            self.rebuild_rows(cx);
            cx.notify();
            return;
        }
        self.open_workspace(target, window, cx);
    }

    /// A collection picked in the open-folder chooser: it opens in its folder's
    /// workspace view.
    pub(crate) fn pick_from_chooser(
        &mut self,
        target: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(crate::open_ui::OpenState::Choose {
            root,
            found,
            truncated,
        }) = self.opening.take()
        {
            let (folder, found) = canonical(root, found);
            self.ws_pref_mut(&folder);
            self.save_settings();
            self.wsh.want = Some((folder, found, truncated));
        }
        self.open_workspace(target, window, cx);
    }

    /// Search `folder` for collections (bounded, off the UI thread), then open it as a
    /// workspace; a folder without any shows the usual message.
    pub fn open_workspace_folder(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f2 = folder.clone();
        let job = runtime().spawn_blocking(move || {
            rigel_workspace::find_collections(
                &f2,
                rigel_workspace::FindLimits::default(),
                &AtomicBool::new(false),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(found) = job.await else { return };
            this.update_in(cx, |this, window, cx| {
                if found.found.is_empty() {
                    this.open_workspace(folder, window, cx);
                } else {
                    this.open_as_workspace(folder, found.found, found.truncated, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Before the open collection is replaced: it keeps its tree and folders.
    pub(crate) fn ws_leaving(&mut self) {
        let (Some(v), Some(ws)) = (&mut self.wsh.view, &self.ws) else {
            return;
        };
        if let Some(i) = v.member(&ws.root) {
            let m = &mut v.members[i];
            m.tree = Some(ws.tree.clone());
            m.expanded = self.expanded.clone();
            m.name = ws.index.collection_name.clone();
        }
    }

    /// `root` has just opened (its rows not built yet): decide which workspace it
    /// belongs to, if any.
    pub(crate) fn ws_entered(&mut self, root: &Path, cx: &mut Context<Self>) {
        if let Some(gone) = self.wsh.drop_tab.take()
            && gone != root
            && let Some(ix) = crate::coll_tabs::position(&self.settings.open_collections, &gone)
        {
            self.settings.open_collections.remove(ix);
            if let Some(a) = self.coll_active() {
                self.settings.active_collection = a;
            }
        }
        let want = self.wsh.want.take();
        let known_member = self
            .wsh
            .view
            .as_ref()
            .is_some_and(|v| v.member(root).is_some());
        if let Some((folder, found, truncated)) =
            want.filter(|(_, f, _)| f.iter().any(|c| c.root == root))
        {
            self.ws_set_members(folder, &found, truncated, root);
        } else if !known_member {
            // A collection inside a folder opened as a workspace before (a restart,
            // a recent, a title-bar tab) is shown in it again.
            let folder = self
                .settings
                .projects
                .iter()
                .map(|w| w.path.clone())
                .filter(|w| root.starts_with(w) && root != w)
                .max_by_key(|w| w.components().count())
                // A collection of a project shows in its project (ADR 0030).
                .or_else(|| {
                    self.ws
                        .as_ref()
                        .map(|w| w.project.project_root.clone())
                        .filter(|p| p != root)
                });
            match folder {
                Some(folder) => {
                    let me = FoundCollection {
                        root: root.to_owned(),
                        rel: root
                            .strip_prefix(&folder)
                            .map(|r| r.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default(),
                        name: self
                            .ws
                            .as_ref()
                            .map(|w| w.index.collection_name.clone())
                            .unwrap_or_default(),
                    };
                    self.ws_set_members(folder.clone(), &[me], false, root);
                    self.ws_rescan(folder, cx);
                }
                None => {
                    self.wsh.view = None;
                    self.wsh.items.clear();
                    return;
                }
            }
        }
        let Some(v) = &mut self.wsh.view else { return };
        v.open.insert(root.to_owned());
        let folder = v.root.clone();
        if let Some(i) = v.member(root) {
            let m = &mut v.members[i];
            if let Some(ws) = &self.ws {
                m.tree = Some(ws.tree.clone());
                m.name = ws.index.collection_name.clone();
            }
            m.error = None;
            // The folders it had open in this workspace come back.
            if !m.expanded.is_empty() {
                self.expanded = std::mem::take(&mut m.expanded);
            }
        }
        let pref = self.ws_pref_mut(&folder);
        pref.last_active = Some(root.to_owned());
        pref.hidden.retain(|h| h != root);
        self.save_settings();
        self.ws_load_members(cx);
    }

    /// Replace the members by `found` (hidden ones left out, `active` always in),
    /// keeping what is known about collections that stay.
    fn ws_set_members(
        &mut self,
        folder: PathBuf,
        found: &[FoundCollection],
        truncated: bool,
        active: &Path,
    ) {
        let hidden: Vec<PathBuf> = self
            .ws_pref(&folder)
            .map(|p| p.hidden.clone())
            .unwrap_or_default();
        let mut old: HashMap<PathBuf, Member> = HashMap::new();
        let mut open = HashSet::new();
        if let Some(v) = self.wsh.view.take()
            && v.root == folder
        {
            open = v.open;
            old = v.members.into_iter().map(|m| (m.root.clone(), m)).collect();
        }
        let members: Vec<Member> = found
            .iter()
            .filter(|f| f.root == active || !hidden.contains(&f.root))
            .map(|f| match old.remove(&f.root) {
                Some(mut m) => {
                    m.rel = f.rel.clone();
                    m
                }
                None => Member::new(f),
            })
            .collect();
        self.wsh.next_gen += 1;
        self.wsh.view = Some(WsView {
            root: folder,
            members,
            truncated,
            open,
            generation: self.wsh.next_gen,
        });
        self.wsh.filter.matches.clear();
    }

    /// Search the workspace folder again (bounded, background) and update the members.
    fn ws_rescan(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let f2 = folder.clone();
        let job = runtime().spawn_blocking(move || {
            let mut r = rigel_workspace::find_collections(
                &f2,
                rigel_workspace::FindLimits::default(),
                &AtomicBool::new(false),
            );
            for f in &mut r.found {
                f.root = rigel_model::portable::canonicalize(&f.root).unwrap_or(f.root.clone());
            }
            r
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = job.await else { return };
            this.update(cx, |this, cx| {
                let Some(active) = this.ws.as_ref().map(|w| w.root.clone()) else {
                    return;
                };
                if this.wsh.view.as_ref().map(|v| &v.root) != Some(&folder) {
                    return;
                }
                let mut list = found.found;
                if !list.iter().any(|f| f.root == active) {
                    // Deeper than the search goes: keep the open one anyway.
                    if let Some(me) = this
                        .wsh
                        .view
                        .as_ref()
                        .and_then(|v| v.members.iter().find(|m| m.root == active))
                    {
                        list.push(FoundCollection {
                            root: me.root.clone(),
                            rel: me.rel.clone(),
                            name: me.name.clone(),
                        });
                    }
                }
                this.ws_set_members(folder.clone(), &list, found.truncated, &active);
                if let Some(v) = &mut this.wsh.view {
                    v.open.insert(active.clone());
                    if let (Some(i), Some(ws)) = (v.member(&active), &this.ws) {
                        v.members[i].tree = Some(ws.tree.clone());
                    }
                }
                this.ws_load_members(cx);
                this.rebuild_rows(cx);
                this.ws_filter_changed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Index every member without a tree, a few at a time, off the UI thread.
    fn ws_load_members(&mut self, cx: &mut Context<Self>) {
        let cache_dir = self.cache_dir.clone();
        let Some(v) = &mut self.wsh.view else { return };
        let generation = v.generation;
        let sem = Arc::new(tokio::sync::Semaphore::new(LOAD_PARALLEL));
        for m in v
            .members
            .iter_mut()
            .filter(|m| m.tree.is_none() && !m.loading)
        {
            m.loading = true;
            let root = m.root.clone();
            let cache_dir = cache_dir.clone();
            let sem = sem.clone();
            cx.spawn(async move |this, cx| {
                let permit = sem.acquire_owned().await;
                let r2 = root.clone();
                let job = runtime().spawn_blocking(move || load_member(&r2, &cache_dir));
                let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
                drop(permit);
                this.update(cx, |this, cx| {
                    this.ws_member_loaded(generation, root, res, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    fn ws_member_loaded(
        &mut self,
        generation: u64,
        root: PathBuf,
        res: Result<(Arc<TreeIndex>, String), String>,
        cx: &mut Context<Self>,
    ) {
        let q = self.wsh.filter.query.clone();
        let Some(v) = &mut self.wsh.view else { return };
        let Some(i) = v.member(&root) else { return };
        let m = &mut v.members[i];
        m.loading = false;
        if v.generation != generation && m.tree.is_some() {
            return;
        }
        match res {
            Ok((tree, name)) => {
                if !q.is_empty() {
                    let hits = Arc::new(tree.filter(&q, None));
                    self.wsh
                        .filter
                        .matches
                        .insert(root.clone(), (tree.clone(), hits));
                }
                m.tree = Some(tree);
                if !name.is_empty() {
                    m.name = name;
                }
                m.error = None;
            }
            Err(e) => m.error = Some(e),
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// After the open collection's session came back: do what was asked for it.
    pub(crate) fn ws_after_open(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((target, after)) = self.wsh.pending.take() else {
            return;
        };
        if target != root {
            return; // the user went elsewhere meanwhile
        }
        self.ws_run_after(after, window, cx);
    }

    fn ws_run_after(&mut self, after: WsAfter, window: &mut Window, cx: &mut Context<Self>) {
        match after {
            WsAfter::Open(path) => self.open_request(&path, window, cx),
            WsAfter::NewRequest => self.show_type_picker(String::new(), cx),
            WsAfter::NewFolder => self.new_folder_in("", cx),
            WsAfter::Settings => self.open_coll_settings(
                crate::panels::coll_settings::model::Target::Collection,
                window,
                cx,
            ),
            WsAfter::Run => self.open_runner(None, window, cx),
            WsAfter::Export => {
                if self.tools.open != Some(crate::panels::host::Tool::Export) {
                    self.toggle_tool(crate::panels::host::Tool::Export, window, cx);
                }
            }
        }
    }

    /// Make member `i` the open collection (the title-bar tab switch), then `after`.
    pub fn ws_switch_then(
        &mut self,
        i: usize,
        after: Option<WsAfter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .wsh
            .view
            .as_ref()
            .and_then(|v| v.members.get(i))
            .map(|m| m.root.clone())
        else {
            return;
        };
        if self.opening.is_none() && self.ws.as_ref().is_some_and(|w| w.root == root) {
            if let Some(a) = after {
                self.ws_run_after(a, window, cx);
            }
            return;
        }
        self.wsh.pending = after.map(|a| (root.clone(), a));
        self.open_workspace(root, window, cx);
    }

    /// Open request `path` of member `i`.
    pub fn ws_open_request(
        &mut self,
        i: usize,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ws_switch_then(i, Some(WsAfter::Open(path.to_owned())), window, cx);
    }

    /// Expand or collapse collection node `i`.
    pub fn ws_toggle_coll(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(v) = &mut self.wsh.view else { return };
        let Some(root) = v.members.get(i).map(|m| m.root.clone()) else {
            return;
        };
        if !v.open.remove(&root) {
            v.open.insert(root);
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Expand or collapse folder `path` of member `i` (not the open collection).
    pub fn ws_toggle_folder(&mut self, i: usize, path: &str, cx: &mut Context<Self>) {
        let Some(m) = self.wsh.view.as_mut().and_then(|v| v.members.get_mut(i)) else {
            return;
        };
        if !m.expanded.remove(path) {
            m.expanded.insert(path.to_owned());
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Run a collection node's menu action.
    pub(crate) fn run_ws_act(&mut self, act: WsAct, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            WsAct::Open(i) => self.ws_switch_then(i, None, window, cx),
            WsAct::NewRequest(i) => self.ws_switch_then(i, Some(WsAfter::NewRequest), window, cx),
            WsAct::NewFolder(i) => self.ws_switch_then(i, Some(WsAfter::NewFolder), window, cx),
            WsAct::Run(i) => self.ws_switch_then(i, Some(WsAfter::Run), window, cx),
            WsAct::Settings(i) => self.ws_switch_then(i, Some(WsAfter::Settings), window, cx),
            WsAct::Rename(i) => self.ws_start_rename(i, window, cx),
            WsAct::Reveal(i) => {
                if let Some(root) = self.ws_member_root(i) {
                    self.reveal_in_file_manager(root, cx);
                }
            }
            WsAct::Hide(i) => self.ws_hide(i, window, cx),
            WsAct::Export(i) => self.ws_switch_then(i, Some(WsAfter::Export), window, cx),
            WsAct::ExportWorkspace => {
                self.open_export_dialog(crate::ws_export::ExportTarget::Workspace, cx)
            }
            WsAct::ExportRequest(path) => {
                self.open_export_dialog(crate::ws_export::ExportTarget::Request(path), cx)
            }
        }
    }

    fn ws_member_root(&self, i: usize) -> Option<PathBuf> {
        self.wsh
            .view
            .as_ref()
            .and_then(|v| v.members.get(i))
            .map(|m| m.root.clone())
    }

    /// Remove member `i` from the workspace view (and close its title-bar tab).
    /// Its files stay; "Show all" brings it back. The open collection hands over to
    /// a neighbour first (its drafts are parked, as when switching).
    pub fn ws_hide(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = &self.wsh.view else { return };
        if v.members.len() <= 1 {
            self.toast("The last collection of a project stays in its view", cx);
            return;
        }
        let Some(root) = v.members.get(i).map(|m| m.root.clone()) else {
            return;
        };
        let folder = v.root.clone();
        let is_open = self.ws.as_ref().is_some_and(|w| w.root == root);
        if is_open {
            let next = if i + 1 < v.members.len() {
                i + 1
            } else {
                i - 1
            };
            if self.dirty_count() > 0 && !self.is_scratch() && !self.drafts_parked(cx) {
                self.toast("Save or discard the unsaved changes first", cx);
                return;
            }
            self.ws_switch_then(next, None, window, cx);
        }
        let pref = self.ws_pref_mut(&folder);
        if !pref.hidden.contains(&root) {
            pref.hidden.push(root.clone());
        }
        if let Some(v) = &mut self.wsh.view {
            v.members.retain(|m| m.root != root);
            v.open.remove(&root);
        }
        self.wsh.filter.matches.remove(&root);
        if let Some(ix) = crate::coll_tabs::position(&self.settings.open_collections, &root)
            && !is_open
        {
            self.settings.open_collections.remove(ix);
            if let Some(a) = self.coll_active() {
                self.settings.active_collection = a;
            }
        } else if is_open {
            // Its tab goes once the neighbour has opened (`close_collection_now`
            // would open a neighbour of its own).
            self.wsh.drop_tab = Some(root);
        }
        self.save_settings();
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Bring back the collections removed from the view.
    pub fn ws_show_hidden(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) else {
            return;
        };
        self.ws_pref_mut(&folder).hidden.clear();
        self.save_settings();
        self.ws_rescan(folder, cx);
    }

    /// Number of collections removed from the current workspace's view.
    pub fn ws_hidden_count(&self) -> usize {
        self.wsh
            .view
            .as_ref()
            .and_then(|v| self.ws_pref(&v.root))
            .map_or(0, |p| p.hidden.len())
    }

    // ---- rename ---------------------------------------------------------------

    fn ws_start_rename(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root, name)) = self
            .wsh
            .view
            .as_ref()
            .and_then(|v| v.members.get(i))
            .map(|m| (m.root.clone(), m.name.clone()))
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        window.on_next_frame(|window, cx| {
            window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.ws_commit_rename(cx),
            _ => {}
        });
        self.wsh.rename = Some(CollRename {
            root,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    /// Write the new name into the collection's `rigel.toml`.
    pub(crate) fn ws_commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.wsh.rename.take() else {
            return;
        };
        let name = r.input.read(cx).value().trim().to_owned();
        let unchanged = self
            .wsh
            .view
            .as_ref()
            .and_then(|v| v.members.iter().find(|m| m.root == r.root))
            .is_some_and(|m| m.name == name);
        if name.is_empty() || unchanged {
            cx.notify();
            return;
        }
        match rename_collection(&r.root, &name) {
            Ok(()) => {
                if let Some(m) = self
                    .wsh
                    .view
                    .as_mut()
                    .and_then(|v| v.members.iter_mut().find(|m| m.root == r.root))
                {
                    m.name = name.clone();
                }
                if let Some(c) = self
                    .settings
                    .open_collections
                    .iter_mut()
                    .find(|c| c.path == r.root)
                {
                    c.name = name;
                }
                self.save_settings();
                if self.ws.as_ref().is_some_and(|w| w.root == r.root) {
                    self.revalidate(cx);
                }
            }
            Err(e) => self.toast_error(format!("Cannot rename the collection: {e}"), cx),
        }
        cx.notify();
    }

    fn ws_cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wsh.rename.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    // ---- large-workspace prompt -----------------------------------------------

    /// Requests in all collections whose index is known.
    pub fn ws_request_total(&self) -> usize {
        let Some(v) = &self.wsh.view else { return 0 };
        v.members
            .iter()
            .map(|m| self.ws_member_count(m).unwrap_or(0))
            .sum()
    }

    fn ws_member_count(&self, m: &Member) -> Option<usize> {
        match &self.ws {
            Some(ws) if ws.root == m.root => Some(ws.tree.request_count()),
            _ => m.tree.as_ref().map(|t| t.request_count()),
        }
    }

    /// Show the large-workspace prompt.
    pub fn ws_large_prompt(&self) -> bool {
        let Some(v) = &self.wsh.view else {
            return false;
        };
        self.settings.ask_large_workspace
            && !self.ws_pref(&v.root).is_some_and(|p| p.large_answered)
            && is_large(v.members.len(), self.ws_request_total())
    }

    /// Answer the prompt: `Some(view)` switches to it (or keeps Workspace view) for
    /// this workspace; `None` never asks again, for any workspace.
    pub fn ws_answer_large(&mut self, answer: Option<SidebarView>, cx: &mut Context<Self>) {
        let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) else {
            return;
        };
        match answer {
            Some(view) => {
                let p = self.ws_pref_mut(&folder);
                p.large_answered = true;
                p.view = view;
            }
            None => self.settings.ask_large_workspace = false,
        }
        self.save_settings();
        self.rebuild_rows(cx);
        cx.notify();
    }

    // ---- rows -------------------------------------------------------------------

    /// Rebuild the workspace lines from the open collection's rows, the other
    /// collections' indexes, the expansion state and the filter result.
    pub fn ws_rebuild_items(&mut self, cx: &App) {
        let mut items = std::mem::take(&mut self.wsh.items);
        items.clear();
        if !self.ws_mode() {
            self.wsh.items = items;
            return;
        }
        let q = crate::sidebar_index::normalize_query(&self.filter.read(cx).value());
        let (Some(v), Some(ws)) = (&self.wsh.view, &self.ws) else {
            self.wsh.items = items;
            return;
        };
        let live = self.rows.len();
        for (i, m) in v.members.iter().enumerate() {
            let active = m.root == ws.root;
            if !q.is_empty() {
                if active {
                    if live > 0 {
                        items.push(WsItem::Coll(i));
                        items.extend((0..live).map(WsItem::Live));
                    }
                    continue;
                }
                let hit = self
                    .wsh
                    .filter
                    .matches
                    .get(&m.root)
                    .filter(|(t, _)| {
                        self.wsh.filter.query == q
                            && m.tree.as_ref().is_some_and(|mt| Arc::ptr_eq(mt, t))
                    })
                    .filter(|(_, hits)| !hits.ids.is_empty());
                if let Some((t, hits)) = hit {
                    items.push(WsItem::Coll(i));
                    items.extend(
                        t.rows(&m.expanded, Some(hits))
                            .into_iter()
                            .map(|r| WsItem::Row(i, r)),
                    );
                }
                continue;
            }
            items.push(WsItem::Coll(i));
            if !v.open.contains(&m.root) {
                continue;
            }
            if active {
                if live == 0 {
                    items.push(WsItem::Note("No requests yet".into()));
                }
                items.extend((0..live).map(WsItem::Live));
                continue;
            }
            match (&m.tree, &m.error) {
                (Some(t), _) => {
                    if t.len() == 0 {
                        items.push(WsItem::Note("No requests yet".into()));
                    }
                    items.extend(
                        t.rows(&m.expanded, None)
                            .into_iter()
                            .map(|r| WsItem::Row(i, r)),
                    );
                }
                (None, Some(e)) => items.push(WsItem::Note(format!("Cannot read: {e}").into())),
                (None, None) => items.push(WsItem::Note("Loading…".into())),
            }
        }
        self.wsh.items = items;
    }

    /// The filter text changed: filter the other collections (off the UI thread when
    /// they are large). The open collection is filtered by `filter_changed`.
    pub(crate) fn ws_filter_changed(&mut self, cx: &mut Context<Self>) {
        let f = &mut self.wsh.filter;
        f.generation += 1;
        let generation = f.generation;
        let q = crate::sidebar_index::normalize_query(&self.filter.read(cx).value());
        if q.is_empty() || !self.ws_mode() {
            let f = &mut self.wsh.filter;
            f.task = None;
            f.matches.clear();
            f.query.clear();
            return;
        }
        let active = self.ws.as_ref().map(|w| w.root.clone());
        let trees: Vec<(PathBuf, Arc<TreeIndex>)> = self
            .wsh
            .view
            .iter()
            .flat_map(|v| v.members.iter())
            .filter(|m| Some(&m.root) != active.as_ref())
            .filter_map(|m| m.tree.clone().map(|t| (m.root.clone(), t)))
            .collect();
        let nodes: usize = trees.iter().map(|(_, t)| t.len()).sum();
        let run = move |q: &str, trees: Vec<(PathBuf, Arc<TreeIndex>)>| {
            trees
                .into_iter()
                .map(|(r, t)| {
                    let hits = Arc::new(t.filter(q, None));
                    (r, (t, hits))
                })
                .collect::<HashMap<_, _>>()
        };
        if nodes <= SYNC_FILTER_NODES {
            let matches = run(&q, trees);
            self.ws_apply_filter(generation, q, matches, cx);
            return;
        }
        let job = cx.background_executor().spawn(async move {
            let m = run(&q, trees);
            (q, m)
        });
        self.wsh.filter.task = Some(cx.spawn(async move |this, cx| {
            let (q, m) = job.await;
            this.update(cx, |this, cx| this.ws_apply_filter(generation, q, m, cx))
                .ok();
        }));
    }

    fn ws_apply_filter(
        &mut self,
        generation: u64,
        q: String,
        matches: HashMap<PathBuf, (Arc<TreeIndex>, Arc<crate::sidebar_index::Matches>)>,
        cx: &mut Context<Self>,
    ) {
        let f = &mut self.wsh.filter;
        if f.generation != generation {
            return;
        }
        f.task = None;
        f.query = q;
        f.matches = matches;
        self.rebuild_rows(cx);
        cx.notify();
    }

    // ---- rendering --------------------------------------------------------------

    /// The Workspace | Collection switch (`None` outside a workspace).
    pub fn view_toggle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let v = self.wsh.view.as_ref()?;
        let in_ws = self
            .ws
            .as_ref()
            .is_some_and(|w| v.member(&w.root).is_some());
        if !in_ws {
            return None;
        }
        let p = pal(cx);
        let current = self.ws_pref_view(&v.root);
        let seg = |id: &'static str, text: &'static str, view: SidebarView, ic: &'static str| {
            let on = current == view;
            crate::qa::idiv(id)
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(s(5.))
                .h(s(22.))
                .rounded(s(radius::S))
                .cursor_pointer()
                .text_size(s(font::S))
                .map(|d| {
                    if on {
                        d.bg(p.c(p.panel))
                            .text_color(p.c(p.text))
                            .font_weight(FontWeight::MEDIUM)
                            .shadow_sm()
                    } else {
                        d.text_color(p.c(p.muted))
                            .hover(move |h| h.text_color(p.c(p.text)))
                    }
                })
                .child(icon(
                    ic,
                    12.0,
                    if on { p.c(p.accent) } else { p.c(p.faint) },
                ))
                .child(text)
                .on_click(cx.listener(move |this, _, _, cx| this.set_sidebar_view(view, cx)))
        };
        Some(
            div()
                .px(s(10.))
                .pb(s(6.))
                .child(
                    crate::qa::idiv("sb-view")
                        .flex()
                        .gap(s(2.))
                        .p(s(2.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.raised))
                        .border_1()
                        .border_color(p.c(p.hairline))
                        .tooltip(crate::ui::tip(format!(
                            "Project {}: all its collections, or only the open one",
                            v.name()
                        )))
                        .child(seg(
                            "sb-view-ws",
                            "Project",
                            SidebarView::Workspace,
                            "layers",
                        ))
                        .child(seg(
                            "sb-view-coll",
                            "Collection",
                            SidebarView::Collection,
                            "folder",
                        )),
                )
                .into_any_element(),
        )
    }

    /// The large-workspace prompt, shown in the sidebar (never blocks anything).
    fn ws_large_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.ws_large_prompt() {
            return None;
        }
        let p = pal(cx);
        Some(
            div()
                .px(s(10.))
                .pb(s(6.))
                .child(
                    crate::qa::idiv("ws-large")
                        .flex()
                        .flex_col()
                        .gap(s(6.))
                        .p(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.info).opacity(0.10))
                        .border_1()
                        .border_color(p.c(p.info).opacity(0.35))
                        .child(
                            div()
                                .flex()
                                .gap(s(6.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(div().flex_none().pt(s(1.)).child(icon(
                                    "info",
                                    13.0,
                                    p.c(p.info),
                                )))
                                .child(div().flex_1().min_w_0().child(
                                    "This project is large. Switch to Collection view for a \
                                     focused sidebar?",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(s(4.))
                                .child(
                                    button(
                                        "ws-large-switch",
                                        "Switch",
                                        None,
                                        BtnKind::Primary,
                                        BtnSize::Sm,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.ws_answer_large(Some(SidebarView::Collection), cx)
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "ws-large-keep",
                                        "Keep project view",
                                        None,
                                        BtnKind::Secondary,
                                        BtnSize::Sm,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.ws_answer_large(Some(SidebarView::Workspace), cx)
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "ws-large-never",
                                        "Don't ask again",
                                        None,
                                        BtnKind::Ghost,
                                        BtnSize::Sm,
                                        false,
                                        p,
                                    )
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.ws_answer_large(None, cx)
                                        }),
                                    ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The sidebar in Workspace view.
    pub fn render_ws_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(v) = &self.wsh.view else {
            return div().into_any_element();
        };
        let ws_name = self.project_name().unwrap_or_else(|| v.name());
        let colls = v.members.len();
        let truncated = v.truncated;
        let total = self.ws_request_total();
        let hidden = self.ws_hidden_count();
        let active_src = self
            .tabs
            .get(self.active)
            .and_then(|t| t.src.clone())
            .unwrap_or_default();
        let query = self.filter.read(cx).value().trim().to_owned();
        let filtering = !query.is_empty();
        let shown = self
            .wsh
            .items
            .iter()
            .filter(|it| match it {
                WsItem::Live(n) => matches!(
                    self.rows.get(*n).map(|r| &r.kind),
                    Some(RowKind::Req { .. })
                ),
                WsItem::Row(_, r) => matches!(r.kind, RowKind::Req { .. }),
                _ => false,
            })
            .count();
        let pending = filtering && (self.filter_pending() || self.wsh.filter.task.is_some());
        let list = uniform_list(
            "ws-sidebar-rows",
            self.wsh.items.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .map(|ix| this.ws_item(ix, &active_src, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.sidebar_scroll.clone())
        .size_full();
        let footer = if filtering {
            format!(
                "{shown} of {} across {}",
                count(total, "request"),
                count(colls, "collection")
            )
        } else {
            format!(
                "{} · {}{}",
                count(colls, "collection"),
                count(total, "request"),
                if truncated { " (search limited)" } else { "" }
            )
        };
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
                        div()
                            .flex()
                            .flex_col()
                            .flex_grow()
                            .flex_basis(s(110.))
                            .max_w_full()
                            .min_w(s(110.))
                            .child(label("Collections", p).whitespace_nowrap())
                            .child(
                                crate::qa::idiv("ws-name")
                                    .truncate()
                                    .text_size(s(font::M))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.c(p.text))
                                    .child(ws_name),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(s(2.))
                            .child(
                                icon_btn(
                                    "ws-export",
                                    "@upload",
                                    "Export every collection of the project",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.open_export_dialog(
                                            crate::ws_export::ExportTarget::Workspace,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                icon_btn(
                                    "sb-import",
                                    "@import",
                                    "Import collections into this project (⇧⌘I)",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_tool(
                                            crate::panels::host::Tool::Import,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                icon_btn(
                                    "sb-settings",
                                    "@settings",
                                    "Settings of the open collection",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_tool(
                                            crate::panels::host::Tool::Settings,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                icon_btn(
                                    "sb-new-req",
                                    "@file-plus",
                                    "New request in the open collection (⌘N)",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _window, cx| {
                                        let f = this.default_folder();
                                        this.show_type_picker(f, cx)
                                    },
                                )),
                            )
                            .child(
                                icon_btn(
                                    "sb-new-folder",
                                    "@folder-plus",
                                    "New folder in the open collection (⇧⌘N)",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        let f = this.default_folder();
                                        this.new_folder_in(&f, cx)
                                    },
                                )),
                            ),
                    ),
            )
            .children(self.view_toggle(cx))
            .children(self.ws_large_banner(cx))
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
                    .when(filtering && shown == 0 && !pending, |d| {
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
                                .child(format!(
                                    "No requests in this project match \u{201c}{query}\u{201d}"
                                ))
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
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .px(s(14.))
                    .py(s(6.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(div().flex_1().min_w_0().truncate().child(footer))
                    .when(hidden > 0, |d| {
                        d.child(
                            crate::qa::idiv("ws-show-hidden")
                                .flex_none()
                                .cursor_pointer()
                                .text_color(p.c(p.accent))
                                .hover(|h| h.underline())
                                .tooltip(crate::ui::tip(
                                    "Collections removed from this view (their files are kept)",
                                ))
                                .on_click(cx.listener(|this, _, _, cx| this.ws_show_hidden(cx)))
                                .child(format!("{hidden} hidden · Show")),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Line `ix` of the workspace sidebar.
    fn ws_item(&self, ix: usize, active_src: &str, cx: &mut Context<Self>) -> AnyElement {
        match self.wsh.items.get(ix) {
            Some(WsItem::Coll(i)) => self.ws_coll_row(*i, cx),
            Some(WsItem::Live(n)) => self.sidebar_row(*n, active_src, 1, cx),
            Some(WsItem::Row(i, r)) => self.ws_foreign_row(ix, *i, r, cx),
            Some(WsItem::Note(text)) => {
                let p = pal(cx);
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .h(s(crate::theme::row_h()))
                    .pl(s(6. + 14. + 8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .when(text.starts_with("Loading"), |d| {
                        d.child(crate::open_ui::spinner("ws-load", 12.0, p.c(p.faint)))
                    })
                    .child(text.clone())
                    .into_any_element()
            }
            None => div().into_any_element(),
        }
    }

    /// A collection node.
    fn ws_coll_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(v) = &self.wsh.view else {
            return div().into_any_element();
        };
        let Some(m) = v.members.get(i) else {
            return div().into_any_element();
        };
        let active = self.ws.as_ref().is_some_and(|w| w.root == m.root);
        let filtering = !self.filter.read(cx).value().trim().is_empty();
        let open = filtering || v.open.contains(&m.root);
        let name = if active {
            self.ws
                .as_ref()
                .map(|w| w.index.collection_name.clone())
                .unwrap_or_else(|| m.name.clone())
        } else {
            m.name.clone()
        };
        let n = self.ws_member_count(m);
        let loading = n.is_none() && m.loading;
        let menu_target = matches!(
            self.menu.as_ref().map(|m| &m.target),
            Some(MenuTarget::Coll(t)) if *t == i
        );
        let renaming = self
            .wsh
            .rename
            .as_ref()
            .filter(|r| r.root == m.root)
            .map(|r| r.input.clone());
        let tip = format!(
            "{name} — {}{}",
            m.root.display(),
            if active { " (open)" } else { "" }
        );
        let label_el: AnyElement = match renaming {
            Some(input) => div()
                .on_action(
                    cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                        this.ws_cancel_rename(window, cx)
                    }),
                )
                .flex_1()
                .min_w(s(120.))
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
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(name)
                .into_any_element(),
        };
        crate::qa::idiv(("ws-coll", i))
            .group("ws-coll")
            .flex()
            .items_center()
            .h(s(crate::theme::row_h()))
            .pl(s(6.))
            .pr(s(4.))
            .gap(s(6.))
            .mt(s(if i == 0 { 0. } else { 2. }))
            .rounded(s(radius::M))
            .cursor_pointer()
            .text_size(s(font::M))
            .border_1()
            .border_color(gpui::Hsla::transparent_black())
            .relative()
            .when(active, |d| {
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
            .when(menu_target, |d| {
                d.bg(p.c(p.raised)).border_color(p.c(p.accent))
            })
            .hover(move |d| d.bg(p.c(p.raised)))
            .tooltip(crate::ui::tip(tip))
            .on_click(cx.listener(move |this, _, _, cx| this.ws_toggle_coll(i, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.menu = Some(CtxMenu {
                        pos: e.position,
                        target: MenuTarget::Coll(i),
                    });
                    cx.notify();
                }),
            )
            .child(icon(
                if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                13.0,
                p.c(p.faint),
            ))
            .child(icon(
                "layers",
                14.0,
                if active { p.c(p.accent) } else { p.c(p.muted) },
            ))
            .child(label_el)
            .map(|d| {
                if loading {
                    d.child(crate::open_ui::spinner("ws-count", 11.0, p.c(p.faint)))
                } else {
                    d.child(
                        div()
                            .flex_none()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(n.map(|n| n.to_string()).unwrap_or_default()),
                    )
                }
            })
            // Collection settings, one click away on every collection (ADR 0032): another
            // collection opens first, then its settings.
            .child(
                crate::qa::idiv(("ws-coll-settings", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(20.))
                    .rounded(s(radius::S))
                    .invisible()
                    .group_hover("ws-coll", |d| d.visible())
                    .when(active || menu_target, |d| d.visible())
                    .hover(move |h| h.bg(p.c(p.border)))
                    .tooltip(crate::ui::tip(format!("Settings of {}", m.name)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.run_ws_act(WsAct::Settings(i), window, cx);
                    }))
                    .child(icon("settings", 13.0, p.c(p.muted))),
            )
            .child(
                crate::qa::idiv(("ws-coll-menu", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(20.))
                    .rounded(s(radius::S))
                    .invisible()
                    .group_hover("ws-coll", |d| d.visible())
                    .when(menu_target, |d| d.visible())
                    .hover(move |h| h.bg(p.c(p.border)))
                    .tooltip(crate::ui::tip("Collection actions"))
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.menu = Some(CtxMenu {
                            pos: e.position(),
                            target: MenuTarget::Coll(i),
                        });
                        cx.notify();
                    }))
                    .child(icon("ellipsis", 13.0, p.c(p.muted))),
            )
            .into_any_element()
    }

    /// A folder or request of a collection that is not the open one.
    fn ws_foreign_row(&self, ix: usize, i: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let depth = row.depth + 1;
        let path = row.path.to_string();
        let base = crate::qa::idiv(("ws-row", ix))
            .flex()
            .items_center()
            .h(s(crate::theme::row_h()))
            .pl(s(6. + depth as f32 * 14.))
            .pr(s(8.))
            .gap(s(6.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .text_size(s(font::M))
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
            .hover(move |d| d.bg(p.c(p.raised)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    // The collection's own menu: its rows act once it is open.
                    cx.stop_propagation();
                    this.menu = Some(CtxMenu {
                        pos: e.position,
                        target: MenuTarget::Coll(i),
                    });
                    cx.notify();
                }),
            );
        match &row.kind {
            RowKind::Folder { open, count } => base
                .on_click(cx.listener(move |this, _, _, cx| this.ws_toggle_folder(i, &path, cx)))
                .child(icon(
                    if *open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    13.0,
                    p.c(p.faint),
                ))
                .child(icon(
                    if *open { "folder-open" } else { "folder" },
                    15.0,
                    p.c(p.muted),
                ))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.c(p.text))
                        .child(row.label.clone()),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(count.to_string()),
                )
                .into_any_element(),
            RowKind::Req { method } => base
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ws_open_request(i, &path, window, cx)
                }))
                .child(crate::sidebar::method_badge(method, p, 36.))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(p.c(p.muted))
                        .child(row.label.clone()),
                )
                .into_any_element(),
        }
    }
}

/// `folder` and the collection roots in their canonical spelling (as opened).
fn canonical(folder: PathBuf, found: Vec<FoundCollection>) -> (PathBuf, Vec<FoundCollection>) {
    let folder = rigel_model::portable::canonicalize(&folder).unwrap_or(folder);
    let found = found
        .into_iter()
        .map(|mut f| {
            f.root = rigel_model::portable::canonicalize(&f.root).unwrap_or(f.root);
            f
        })
        .collect();
    (folder, found)
}

/// Index one collection (cached index, then a re-stat), off the UI thread.
fn load_member(root: &Path, cache_dir: &Path) -> Result<(Arc<TreeIndex>, String), String> {
    let (idx, fresh) = WorkspaceIndex::open(root, cache_dir).map_err(|e| e.to_string())?;
    let idx = if fresh == rigel_workspace::Freshness::Cached {
        match idx.revalidate(root) {
            Ok((new, delta)) => {
                if !delta.is_empty() {
                    let _ = new.save(cache_dir);
                }
                new
            }
            Err(_) => idx,
        }
    } else {
        idx
    };
    Ok((
        Arc::new(TreeIndex::build(&idx)),
        idx.collection_name.clone(),
    ))
}

/// Set the name in `root/rigel.toml`, keeping every other field.
fn rename_collection(root: &Path, name: &str) -> Result<(), String> {
    let file = root.join(rigel_model::fs::COLLECTION_FILE);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut meta: rigel_model::CollectionMeta =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    meta.name = name.to_owned();
    rigel_model::fs::save_collection_meta(root, &meta).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_thresholds() {
        assert!(!is_large(LARGE_COLLECTIONS, LARGE_REQUESTS));
        assert!(is_large(LARGE_COLLECTIONS + 1, 0));
        assert!(is_large(1, LARGE_REQUESTS + 1));
    }

    #[test]
    fn rename_keeps_other_fields() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(
            t.path().join("rigel.toml"),
            "name = \"Old\"\nformat = 1\ndescription = \"keep me\"\n",
        )
        .unwrap();
        rename_collection(t.path(), "New name").unwrap();
        let text = std::fs::read_to_string(t.path().join("rigel.toml")).unwrap();
        assert!(
            text.contains("New name") && text.contains("keep me"),
            "{text}"
        );
        assert!(rename_collection(&t.path().join("missing"), "x").is_err());
    }
}
