//! The project tree (ADR 0035): the project is the root of the sidebar, its top-level
//! folders are what is on disk `collections/<service>/` (a collection each), with their
//! folders and requests below. There is no collection view and no "open collection" to
//! manage: the code still says "workspace" and "member" for the project and its
//! top-level folders.
//!
//! The open project (`AppView::ws`) holds every top-level folder: each member here has
//! its own index, loaded in the background (cached index, then a re-stat), several at a
//! time, never on the UI thread. The **current** folder is the folder of the active tab
//! (or of the last sidebar action); its index is mirrored in `AppView::ws` and its rows
//! are the ordinary sidebar rows (`AppView::rows`). Acting on a row of another folder
//! makes that folder current first ([`AppView::switch_folder`]): instant, no tab
//! closes, nothing is re-read. What is remembered per project (hidden folders, the last
//! current one) is in `settings.projects`.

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
use crate::model::WorkspacePref;
use crate::open_ui::folder_name;
use crate::sidebar_index::TreeIndex;
use crate::theme::{font, pal, radius, s};
use crate::ui::{icon, icon_btn, label};

/// Top-level folders indexed at the same time in the background.
const LOAD_PARALLEL: usize = 4;
/// Up to this many nodes over the other folders, the filter runs on the UI thread.
const SYNC_FILTER_NODES: usize = 5_000;
/// Directory name of the first top-level folder of a project that has none.
pub const FIRST_FOLDER: &str = "api";

/// One top-level folder of the project (on disk, a collection).
pub struct Member {
    /// Its root (canonical spelling).
    pub root: PathBuf,
    /// Path below the project root, `/`-separated.
    pub rel: String,
    /// Its name (from its manifest).
    pub name: String,
    /// Its index once loaded (the current folder's live one is `AppView::ws`).
    pub index: Option<Arc<WorkspaceIndex>>,
    /// Its flat sidebar index once loaded.
    pub tree: Option<Arc<TreeIndex>>,
    /// Its expanded folders (the current folder uses `AppView::expanded`).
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
            index: None,
            tree: None,
            expanded: HashSet::new(),
            loading: false,
            error: None,
        }
    }
}

/// The open project's tree.
pub struct WsView {
    /// The project root (canonical spelling).
    pub root: PathBuf,
    /// Its top-level folders (hidden ones left out), sorted by path.
    pub members: Vec<Member>,
    /// The search for top-level folders hit a limit (there may be more).
    pub truncated: bool,
    /// Expanded top-level folders (by root).
    pub open: HashSet<PathBuf>,
    /// Number of the newest membership (results for an older one are dropped).
    generation: u64,
}

impl WsView {
    /// Index of the member at `root`.
    pub fn member(&self, root: &Path) -> Option<usize> {
        self.members.iter().position(|m| m.root == root)
    }

    /// Display name of the project folder.
    pub fn name(&self) -> String {
        folder_name(&self.root)
    }
}

/// A line of the project tree.
pub enum WsItem {
    /// A top-level folder (member index).
    Coll(usize),
    /// Row `n` of the current folder (`AppView::rows`).
    Live(usize),
    /// A row of another top-level folder (member index, row).
    Row(usize, Row),
    /// A note under a top-level folder (loading, error, empty).
    Note(SharedString),
    /// A folder hidden from the tree, listed dimmed while hidden folders are shown.
    Hidden(PathBuf),
}

/// A project or top-level folder action of the tree (member index).
#[derive(Clone, Debug)]
pub enum WsAct {
    /// New request in it.
    NewRequest(usize),
    /// New folder in it.
    NewFolder(usize),
    /// Run it.
    Run(usize),
    /// Its settings (shared auth, base URL, scripts, variables).
    Settings(usize),
    /// Rename it (its manifest name; the directory keeps its name).
    Rename(usize),
    /// Show its directory in the file manager.
    Reveal(usize),
    /// Hide it from the tree (nothing is deleted).
    Hide(usize),
    /// Export it (the Export dialog).
    Export(usize),
    /// Export every top-level folder of the project.
    ExportWorkspace,
    /// Export one request of the current folder.
    ExportRequest(String),
    /// A new top-level folder of the project (named inline).
    NewTopFolder,
    /// Run the whole project.
    RunProject,
    /// The project settings.
    ProjectSettings,
    /// The list of folders hidden from the tree (show them one by one).
    HiddenFolders,
}

impl WsAct {
    /// Menu icon.
    pub fn icon(&self) -> &'static str {
        match self {
            WsAct::NewRequest(_) => "file-plus",
            WsAct::NewFolder(_) | WsAct::NewTopFolder => "folder-plus",
            WsAct::Run(_) | WsAct::RunProject => "play",
            WsAct::Settings(_) | WsAct::ProjectSettings => "settings",
            WsAct::Rename(_) => "pencil",
            WsAct::Reveal(_) => "external-link",
            WsAct::Hide(_) => "eye-off",
            WsAct::Export(_) | WsAct::ExportWorkspace | WsAct::ExportRequest(_) => "upload",
            WsAct::HiddenFolders => "eye",
        }
    }
}

/// The folder just hidden, with the project it was hidden from and the toast that offers Undo.
#[derive(Clone)]
pub(crate) struct UndoHide {
    /// The project root.
    pub project: PathBuf,
    /// The hidden top-level folder.
    pub folder: PathBuf,
    /// The toast text (Undo shows only while this toast is up).
    pub msg: String,
}

/// The filter over the other top-level folders.
#[derive(Default)]
pub(crate) struct WsFilter {
    generation: u64,
    /// Normalized query of `matches`.
    query: String,
    /// Matching requests per member root, with the tree they index.
    matches: HashMap<PathBuf, (Arc<TreeIndex>, Arc<crate::sidebar_index::Matches>)>,
    task: Option<gpui::Task<()>>,
}

/// An inline rename of a top-level folder.
pub(crate) struct CollRename {
    root: PathBuf,
    input: Entity<InputState>,
    _sub: Subscription,
}

/// Project-tree state of the window.
#[derive(Default)]
pub struct WsHost {
    /// The open project's tree.
    pub view: Option<WsView>,
    /// The visible lines.
    pub items: Vec<WsItem>,
    /// A project about to be entered: (root, its top-level folders, truncated).
    want: Option<(PathBuf, Vec<FoundCollection>, bool)>,
    pub(crate) filter: WsFilter,
    rename: Option<CollRename>,
    /// The bulk-import dialog (`bulk_import.rs`).
    pub(crate) bulk: Option<crate::bulk_import::BulkDialog>,
    /// The project / request export dialog (`ws_export.rs`).
    pub(crate) export: Option<crate::ws_export::ExportDialog>,
    /// The project settings dialog (`project_settings.rs`).
    pub(crate) project_settings: Option<crate::project_settings::ProjectSettings>,
    /// The folder just hidden and the toast text that offers Undo for it.
    pub(crate) undo_hide: Option<UndoHide>,
    /// The "Hidden folders" list is open.
    pub(crate) hidden_list: bool,
    /// Hidden folders are listed (dimmed, with Show) at the end of the tree.
    pub(crate) reveal_hidden: bool,
    next_gen: u64,
}

/// `n` `word`s.
fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Context-menu items of the project root (the tree's background).
pub(crate) fn project_menu_items() -> Vec<(String, Act, bool)> {
    vec![
        ("New request".into(), Act::NewRequest(String::new()), false),
        ("New folder".into(), Act::Ws(WsAct::NewTopFolder), false),
        ("Run project…".into(), Act::Ws(WsAct::RunProject), false),
        (
            "Requirements…".into(),
            Act::Tool(crate::panels::host::Tool::Requirements),
            false,
        ),
        (
            "Project settings…".into(),
            Act::Ws(WsAct::ProjectSettings),
            false,
        ),
        (
            "Hidden folders…".into(),
            Act::Ws(WsAct::HiddenFolders),
            false,
        ),
        (
            crate::ui::plat("Import…  (Shift+Cmd+I)"),
            Act::Tool(crate::panels::host::Tool::Import),
            false,
        ),
        (
            "Export project…".into(),
            Act::Ws(WsAct::ExportWorkspace),
            false,
        ),
    ]
}

/// Context-menu items of top-level folder `i`.
pub(crate) fn coll_menu_items(i: usize, view: &AppView) -> Vec<(String, Act, bool)> {
    let current = view
        .wsh
        .view
        .as_ref()
        .and_then(|v| v.members.get(i))
        .zip(view.ws.as_ref())
        .is_some_and(|(m, w)| m.root == w.root);
    let mut v = vec![
        ("New request".into(), Act::Ws(WsAct::NewRequest(i)), false),
        ("New folder".into(), Act::Ws(WsAct::NewFolder(i)), false),
        ("Run folder…".into(), Act::Ws(WsAct::Run(i)), false),
    ];
    // Checks on the tests themselves read the current folder (one click makes it so).
    if current {
        v.extend(
            crate::assure_ui::menu_entries("")
                .into_iter()
                .map(|(l, a)| (l, Act::Assure(a), false)),
        );
    }
    v.extend([
        ("Settings…".into(), Act::Ws(WsAct::Settings(i)), false),
        ("Export folder…".into(), Act::Ws(WsAct::Export(i)), false),
        ("Rename".into(), Act::Ws(WsAct::Rename(i)), false),
        (
            "Reveal in file manager".into(),
            Act::Ws(WsAct::Reveal(i)),
            false,
        ),
        ("Hide (only for you)".into(), Act::Ws(WsAct::Hide(i)), false),
    ]);
    v
}

impl AppView {
    // ---- state ----------------------------------------------------------------

    /// The sidebar shows the project tree (a project is open; the scratch request
    /// has its own sidebar).
    pub fn ws_mode(&self) -> bool {
        self.ws.is_some() && self.wsh.view.is_some() && !self.is_scratch()
    }

    /// A project is open (with or without top-level folders).
    pub fn in_workspace(&self) -> bool {
        self.ws_mode()
    }

    /// The project has a current top-level folder (false while it has none).
    pub fn has_folder(&self) -> bool {
        match &self.ws {
            Some(w) if self.is_scratch() => !w.root.as_os_str().is_empty(),
            Some(w) => self.ws_member_ix(&w.root).is_some(),
            None => false,
        }
    }

    /// Index of the top-level folder at `root`.
    pub fn ws_member_ix(&self, root: &Path) -> Option<usize> {
        self.wsh.view.as_ref().and_then(|v| v.member(root))
    }

    fn ws_pref(&self, folder: &Path) -> Option<&WorkspacePref> {
        self.settings.projects.iter().find(|w| w.path == folder)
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

    /// Index into the drawn sidebar list of row `ix` of the current folder.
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

    // ---- the current top-level folder -------------------------------------------

    /// Make the top-level folder at `root` the current one: instant, no tab closes and
    /// nothing is re-read (a folder not indexed yet shows once its index has loaded).
    pub fn switch_folder(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.ws else { return };
        if ws.root == root {
            return;
        }
        let Some(v) = &mut self.wsh.view else { return };
        let Some(i) = v.member(root) else { return };
        // The folder being left keeps its index, tree and open folders.
        if let Some(j) = v.member(&ws.root) {
            let m = &mut v.members[j];
            m.index = Some(ws.index.clone());
            m.tree = Some(ws.tree.clone());
            m.expanded = std::mem::take(&mut self.expanded);
            m.name = ws.index.collection_name.clone();
        } else {
            self.expanded.clear();
        }
        let m = &mut v.members[i];
        let (index, tree) = match (&m.index, &m.tree) {
            (Some(ix), Some(t)) => (ix.clone(), t.clone()),
            _ => {
                let ix = Arc::new(WorkspaceIndex::empty(root, &m.name));
                let t = Arc::new(TreeIndex::build(&ix));
                (ix, t)
            }
        };
        self.expanded = std::mem::take(&mut m.expanded);
        v.open.insert(root.to_owned());
        let project = v.root.clone();
        ws.root = root.to_owned();
        ws.index = index;
        ws.tree = tree;
        // A re-scan of the folder left behind is dropped (it re-scans as a member).
        self.reval_bump();
        self.ws_pref_mut(&project).last_active = Some(root.to_owned());
        self.save_settings();
        self.filtering.matches = None;
        self.filter_changed(cx);
        self.rebuild_rows(cx);
        self.sync_agent_activity_requests(cx);
        self.ws_load_members(cx);
    }

    /// Make member `i` current, then run `f` (a sidebar action on that folder).
    pub(crate) fn with_member(&mut self, i: usize, cx: &mut Context<Self>) -> Option<PathBuf> {
        let root = self.ws_member_root(i)?;
        self.switch_folder(&root, cx);
        Some(root)
    }

    /// The current top-level folder, made first when the project has none: a new
    /// project's first request or import lands in `collections/api` (ADR 0035).
    pub fn ensure_folder(&mut self, cx: &mut Context<Self>) -> Result<PathBuf, String> {
        if self.has_folder() || self.is_scratch() {
            return self
                .ws
                .as_ref()
                .map(|w| w.root.clone())
                .ok_or_else(|| "Open a project first".to_owned());
        }
        let project = self
            .ws
            .as_ref()
            .map(|w| w.project.project_root.clone())
            .ok_or("Open a project first")?;
        let root = create_top_folder(&project, FIRST_FOLDER)?;
        self.ws_adopt(&root, FIRST_FOLDER, cx);
        Ok(root)
    }

    /// A new top-level folder of the project, then its name is edited in place.
    pub fn new_top_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.ws.as_ref().map(|w| w.project.project_root.clone()) else {
            return;
        };
        match create_top_folder(&project, "New folder") {
            Ok(root) => {
                self.ws_adopt(&root, "New folder", cx);
                if let Some(i) = self.ws_member_ix(&root) {
                    self.ws_start_rename(i, window, cx);
                }
            }
            Err(e) => self.toast_error(format!("Cannot create the folder: {e}"), cx),
        }
    }

    /// A top-level folder that just appeared in the open project (created, imported):
    /// add it to the tree and make it current.
    pub(crate) fn ws_adopt(&mut self, root: &Path, name: &str, cx: &mut Context<Self>) {
        let root = rigel_model::portable::canonicalize(root).unwrap_or(root.to_owned());
        let Some(v) = &mut self.wsh.view else { return };
        if v.member(&root).is_none() {
            let rel = root
                .strip_prefix(&v.root)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let mut m = Member::new(&FoundCollection {
                root: root.clone(),
                rel,
                name: name.to_owned(),
            });
            m.index = Some(Arc::new(WorkspaceIndex::empty(&root, name)));
            m.tree = m.index.as_ref().map(|ix| Arc::new(TreeIndex::build(ix)));
            v.members.push(m);
            v.members.sort_by(|a, b| a.rel.cmp(&b.rel));
        }
        self.switch_folder(&root, cx);
        self.revalidate(cx);
        cx.notify();
    }

    // ---- entering and leaving ---------------------------------------------------

    /// Open the project at `folder` (holding `found`) on its last current top-level
    /// folder (else the first; a project without any opens as it is).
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
        self.open_workspace(target, window, cx);
    }

    /// A collection picked in the open-folder chooser: its project opens on it.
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
    /// project; a folder without any shows the usual message.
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

    /// The project of `root` has just opened on it (its rows not built yet; `root` is
    /// the project root when it has no top-level folder): build its tree.
    pub(crate) fn ws_entered(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(project) = self.ws.as_ref().map(|w| w.project.project_root.clone()) else {
            return;
        };
        let project = rigel_model::portable::canonicalize(&project).unwrap_or(project);
        if self.is_scratch() {
            self.wsh.view = None;
            self.wsh.items.clear();
            return;
        }
        let want = self.wsh.want.take();
        match want.filter(|(f, _, _)| *f == project) {
            Some((folder, found, truncated)) => {
                self.ws_set_members(folder, &found, truncated, root);
            }
            None => {
                // The project's folders come from a bounded search in the background;
                // the one that opened shows right away.
                let me: Vec<FoundCollection> =
                    if root == project && !rigel_workspace::is_collection(root) {
                        Vec::new()
                    } else {
                        vec![FoundCollection {
                            root: root.to_owned(),
                            rel: root
                                .strip_prefix(&project)
                                .map(|r| r.to_string_lossy().replace('\\', "/"))
                                .unwrap_or_default(),
                            name: self
                                .ws
                                .as_ref()
                                .map(|w| w.index.collection_name.clone())
                                .unwrap_or_default(),
                        }]
                    };
                self.ws_set_members(project.clone(), &me, false, root);
                self.ws_rescan(project.clone(), cx);
            }
        }
        let Some(v) = &mut self.wsh.view else { return };
        v.open.insert(root.to_owned());
        let folder = v.root.clone();
        let is_member = v.member(root).is_some();
        if let Some(i) = v.member(root) {
            let m = &mut v.members[i];
            if let Some(ws) = &self.ws {
                m.index = Some(ws.index.clone());
                m.tree = Some(ws.tree.clone());
                m.name = ws.index.collection_name.clone();
            }
            m.error = None;
        }
        let pref = self.ws_pref_mut(&folder);
        if is_member {
            pref.last_active = Some(root.to_owned());
            pref.hidden.retain(|h| h != root);
        }
        self.save_settings();
        self.ws_load_members(cx);
    }

    /// Replace the members by `found` (hidden ones left out, `active` always in),
    /// keeping what is known about folders that stay.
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
        // An Undo offered for another project is void.
        if self
            .wsh
            .undo_hide
            .as_ref()
            .is_some_and(|u| u.project != folder)
        {
            self.wsh.undo_hide = None;
        }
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

    /// Search the project again (bounded, background), update the members, then
    /// re-scan the ones already indexed.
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
                    // Deeper than the search goes: keep the current one anyway.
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
                let had_folder = this.has_folder();
                this.ws_set_members(folder.clone(), &list, found.truncated, &active);
                if let Some(v) = &mut this.wsh.view {
                    v.open.insert(active.clone());
                    if let (Some(i), Some(ws)) = (v.member(&active), &this.ws) {
                        v.members[i].index = Some(ws.index.clone());
                        v.members[i].tree = Some(ws.tree.clone());
                    }
                }
                // Folders made outside the app in a project that had none: the first
                // becomes current.
                if !had_folder
                    && let Some(first) = this
                        .wsh
                        .view
                        .as_ref()
                        .and_then(|v| v.members.first())
                        .map(|m| m.root.clone())
                {
                    this.switch_folder(&first, cx);
                }
                this.ws_load_members(cx);
                this.ws_revalidate_members(cx);
                this.rebuild_rows(cx);
                this.ws_filter_changed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The project's top-level folders are looked for again and each re-scanned in
    /// the background (window activation, after saves): files changed outside the app
    /// show in every folder, and their open tabs follow.
    pub(crate) fn ws_refresh_members(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) {
            self.ws_rescan(folder, cx);
        }
    }

    /// Re-stat every indexed folder but the current one (that one has its own
    /// revalidation), a few at a time, off the UI thread.
    fn ws_revalidate_members(&mut self, cx: &mut Context<Self>) {
        let cache_dir = self.cache_dir.clone();
        let current = self.ws.as_ref().map(|w| w.root.clone());
        let Some(v) = &mut self.wsh.view else { return };
        let generation = v.generation;
        let sem = Arc::new(tokio::sync::Semaphore::new(LOAD_PARALLEL));
        for m in v
            .members
            .iter_mut()
            .filter(|m| Some(&m.root) != current.as_ref() && !m.loading)
        {
            let Some(index) = m.index.clone() else {
                continue;
            };
            m.loading = true;
            let root = m.root.clone();
            let cache_dir = cache_dir.clone();
            let sem = sem.clone();
            cx.spawn(async move |this, cx| {
                let permit = sem.acquire_owned().await;
                let r2 = root.clone();
                let job = runtime().spawn_blocking(move || {
                    let (new, delta) = index.revalidate(&r2).map_err(|e| e.to_string())?;
                    let removed = crate::model::confirmed_removed(&r2, delta.removed.clone());
                    if delta.is_empty() {
                        return Ok(None);
                    }
                    let _ = new.save(&cache_dir);
                    let changed: Vec<String> =
                        delta.changed.iter().map(|r| r.path.clone()).collect();
                    let tree = Arc::new(TreeIndex::build(&new));
                    Ok(Some((Arc::new(new), tree, changed, removed)))
                });
                let res: Result<_, String> = job.await.map_err(|e| e.to_string()).and_then(|r| r);
                drop(permit);
                this.update(cx, |this, cx| {
                    this.ws_member_revalidated(generation, root, res, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    #[allow(clippy::type_complexity)]
    fn ws_member_revalidated(
        &mut self,
        generation: u64,
        root: PathBuf,
        res: Result<
            Option<(
                Arc<WorkspaceIndex>,
                Arc<TreeIndex>,
                Vec<String>,
                Vec<String>,
            )>,
            String,
        >,
        cx: &mut Context<Self>,
    ) {
        let current = self.ws.as_ref().is_some_and(|w| w.root == root);
        let Some(v) = &mut self.wsh.view else { return };
        let Some(i) = v.member(&root) else { return };
        let m = &mut v.members[i];
        m.loading = false;
        if v.generation != generation || current {
            return;
        }
        let Ok(Some((index, tree, changed, removed))) = res else {
            return;
        };
        m.index = Some(index.clone());
        m.tree = Some(tree);
        m.name = index.collection_name.clone();
        self.folder_files_changed(&root, &changed, &removed, cx);
        self.sync_tab_titles(&root, &index);
        self.ws_filter_changed(cx);
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Index every member without one, a few at a time, off the UI thread.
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
        res: Result<(Arc<WorkspaceIndex>, Arc<TreeIndex>), String>,
        cx: &mut Context<Self>,
    ) {
        let q = self.wsh.filter.query.clone();
        let current = self.ws.as_ref().is_some_and(|w| w.root == root);
        let Some(v) = &mut self.wsh.view else { return };
        let Some(i) = v.member(&root) else { return };
        let m = &mut v.members[i];
        m.loading = false;
        if v.generation != generation && m.tree.is_some() {
            return;
        }
        match res {
            Ok((index, tree)) => {
                if !q.is_empty() {
                    let hits = Arc::new(tree.filter(&q, None));
                    self.wsh
                        .filter
                        .matches
                        .insert(root.clone(), (tree.clone(), hits));
                }
                if !index.collection_name.is_empty() {
                    m.name = index.collection_name.clone();
                }
                m.index = Some(index.clone());
                m.tree = Some(tree.clone());
                m.error = None;
                if current && let Some(ws) = &mut self.ws {
                    // The current folder was switched to before its index had loaded.
                    ws.index = index.clone();
                    ws.tree = tree;
                    for r in &index.root.items {
                        if let rigel_workspace::IndexItem::Folder(f) = r {
                            self.expanded.insert(f.path.clone());
                        }
                    }
                    self.filter_changed(cx);
                }
                self.sync_tab_titles(&root, &index);
            }
            Err(e) => m.error = Some(e),
        }
        self.rebuild_rows(cx);
        self.sync_agent_activity_requests(cx);
        cx.notify();
    }

    /// Open request `path` of member `i`.
    pub fn ws_open_request(
        &mut self,
        i: usize,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.with_member(i, cx).is_some() {
            self.open_request(path, window, cx);
        }
    }

    /// Expand or collapse top-level folder `i`.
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

    /// Expand or collapse folder `path` of member `i` (not the current folder).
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

    /// Run a project or top-level folder action.
    pub(crate) fn run_ws_act(&mut self, act: WsAct, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panels::coll_settings::model::Target;
        match act {
            WsAct::NewRequest(i) => {
                if self.with_member(i, cx).is_some() {
                    self.show_type_picker(String::new(), cx);
                }
            }
            WsAct::NewFolder(i) => {
                if self.with_member(i, cx).is_some() {
                    self.new_folder_in("", cx);
                }
            }
            WsAct::Run(i) => {
                if let Some(root) = self.ws_member_root(i) {
                    self.open_runner_on(crate::panels::runner::Target::folder(root), window, cx);
                }
            }
            WsAct::Settings(i) => {
                if self.with_member(i, cx).is_some() {
                    self.open_coll_settings(Target::Collection, window, cx);
                }
            }
            WsAct::Rename(i) => self.ws_start_rename(i, window, cx),
            WsAct::Reveal(i) => {
                if let Some(root) = self.ws_member_root(i) {
                    self.reveal_in_file_manager(root, cx);
                }
            }
            WsAct::Hide(i) => self.ws_hide(i, cx),
            WsAct::Export(i) => {
                if self.with_member(i, cx).is_some()
                    && self.tools.open != Some(crate::panels::host::Tool::Export)
                {
                    self.toggle_tool(crate::panels::host::Tool::Export, window, cx);
                }
            }
            WsAct::ExportWorkspace => {
                self.open_export_dialog(crate::ws_export::ExportTarget::Workspace, cx)
            }
            WsAct::ExportRequest(path) => {
                self.open_export_dialog(crate::ws_export::ExportTarget::Request(path), cx)
            }
            WsAct::NewTopFolder => self.new_top_folder(window, cx),
            WsAct::RunProject => {
                self.open_runner_on(crate::panels::runner::Target::Project, window, cx)
            }
            WsAct::ProjectSettings => self.open_project_settings(window, cx),
            WsAct::HiddenFolders => self.open_hidden_folders(cx),
        }
    }

    pub(crate) fn ws_member_root(&self, i: usize) -> Option<PathBuf> {
        self.wsh
            .view
            .as_ref()
            .and_then(|v| v.members.get(i))
            .map(|m| m.root.clone())
    }

    /// Hide member `i` from the tree. Its files stay; "Show" brings it back. When it is
    /// the current folder, a neighbour becomes current (no tab closes).
    pub fn ws_hide(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(v) = &self.wsh.view else { return };
        if v.members.len() <= 1 {
            self.toast("The last folder of a project stays in its tree", cx);
            return;
        }
        let Some((root, name)) = v.members.get(i).map(|m| (m.root.clone(), m.name.clone())) else {
            return;
        };
        let folder = v.root.clone();
        if self.ws.as_ref().is_some_and(|w| w.root == root) {
            let next = if i + 1 < v.members.len() {
                i + 1
            } else {
                i - 1
            };
            self.with_member(next, cx);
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
        self.save_settings();
        self.rebuild_rows(cx);
        let msg = format!("{name} hidden from the tree");
        self.wsh.undo_hide = Some(UndoHide {
            project: folder.clone(),
            folder: root,
            msg: msg.clone(),
        });
        self.toast(msg, cx);
        cx.notify();
    }

    /// Bring back one folder hidden from the tree.
    pub fn ws_unhide(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) else {
            return;
        };
        self.ws_pref_mut(&folder).hidden.retain(|h| h != root);
        if self.ws_pref(&folder).is_none_or(|p| p.hidden.is_empty()) {
            self.wsh.reveal_hidden = false;
        }
        self.wsh.undo_hide = None;
        self.save_settings();
        self.ws_rescan(folder, cx);
    }

    /// Show or stop showing the hidden folders in the tree (dimmed, each with Show).
    pub fn ws_toggle_reveal_hidden(&mut self, cx: &mut Context<Self>) {
        self.wsh.reveal_hidden = !self.wsh.reveal_hidden && self.ws_hidden_count() > 0;
        self.ws_rebuild_items(cx);
        cx.notify();
    }

    /// The folders hidden from the current project's tree.
    pub fn ws_hidden_list(&self) -> Vec<PathBuf> {
        self.wsh
            .view
            .as_ref()
            .and_then(|v| self.ws_pref(&v.root))
            .map(|p| p.hidden.clone())
            .unwrap_or_default()
    }

    /// Open the "Hidden folders" list.
    pub fn open_hidden_folders(&mut self, cx: &mut Context<Self>) {
        if !self.ws_mode() {
            self.toast("Open a project first", cx);
            return;
        }
        if self.ws_hidden_count() == 0 {
            self.toast("No folders are hidden from the tree", cx);
            return;
        }
        self.menu = None;
        self.wsh.hidden_list = true;
        cx.notify();
    }

    /// Close the "Hidden folders" list.
    pub fn close_hidden_folders(&mut self, cx: &mut Context<Self>) -> bool {
        let was = std::mem::take(&mut self.wsh.hidden_list);
        if was {
            cx.notify();
        }
        was
    }

    /// The Undo link of the "hidden from the tree" toast (`None` for other toasts).
    pub fn hide_undo_link(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let u = self.wsh.undo_hide.clone()?;
        let same_project = self.wsh.view.as_ref().is_some_and(|v| v.root == u.project);
        if !same_project || self.toast.as_deref() != Some(u.msg.as_str()) {
            return None;
        }
        let root = u.folder;
        let p = pal(cx);
        Some(
            crate::qa::idiv("toast-undo-hide")
                .flex_none()
                .cursor_pointer()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(p.c(p.accent))
                .hover(|h| h.underline())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ws_unhide(&root, cx);
                    this.toast = None;
                }))
                .child("Undo")
                .into_any_element(),
        )
    }

    /// The "Hidden folders" dialog, as an overlay (`None` when closed).
    pub fn render_hidden_folders(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.wsh.hidden_list {
            return None;
        }
        let hidden = self.ws_hidden_list();
        if hidden.is_empty() {
            self.wsh.hidden_list = false;
            return None;
        }
        let p = pal(cx);
        let rows: Vec<gpui::AnyElement> = hidden
            .into_iter()
            .enumerate()
            .map(|(n, root)| {
                let name = folder_name(&root);
                let path = root.display().to_string();
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(name))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.muted))
                                    .child(path),
                            ),
                    )
                    .child(
                        crate::ui::button(
                            ("hidden-show", n),
                            "Show",
                            Some("eye"),
                            crate::ui::BtnKind::Secondary,
                            crate::ui::BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.ws_unhide(&root, cx))),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            gpui_component::layer::deferred(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_hidden_folders(cx);
                        }),
                    )
                    .child(
                        crate::qa::idiv("hidden-folders")
                            .flex()
                            .flex_col()
                            .gap(s(10.))
                            .w(s(460.))
                            .max_w_full()
                            .p(s(18.))
                            .rounded(s(radius::L))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .shadow_lg()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(
                                div()
                                    .text_size(s(font::L))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Hidden folders"),
                            )
                            .child(
                                div().text_size(s(font::XS)).text_color(p.c(p.muted)).child(
                                    "Hidden from this project's tree. Their files are kept.",
                                ),
                            )
                            .children(rows)
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(s(8.))
                                    .child(
                                        crate::ui::button(
                                            "hidden-show-all",
                                            "Show all",
                                            None,
                                            crate::ui::BtnKind::Secondary,
                                            crate::ui::BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.wsh.undo_hide = None;
                                                this.ws_show_hidden(cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        crate::ui::button(
                                            "hidden-close",
                                            "Close",
                                            None,
                                            crate::ui::BtnKind::Primary,
                                            crate::ui::BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_hidden_folders(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
            .with_priority(80)
            .into_any_element(),
        )
    }

    /// Bring back the folders hidden from the tree.
    pub fn ws_show_hidden(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.wsh.view.as_ref().map(|v| v.root.clone()) else {
            return;
        };
        self.ws_pref_mut(&folder).hidden.clear();
        self.wsh.reveal_hidden = false;
        self.save_settings();
        self.ws_rescan(folder, cx);
    }

    /// Number of folders hidden from the current project's tree.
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

    /// Write the new name into the folder's `rigel.toml`.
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
                    m.name = name;
                }
                if self.ws.as_ref().is_some_and(|w| w.root == r.root) {
                    self.revalidate(cx);
                }
            }
            Err(e) => self.toast_error(format!("Cannot rename the folder: {e}"), cx),
        }
        cx.notify();
    }

    fn ws_cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wsh.rename.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    /// Requests in all top-level folders whose index is known.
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
                if live == 0 && v.members.len() != 1 {
                    items.push(WsItem::Note("No requests yet".into()));
                }
                items.extend((0..live).map(WsItem::Live));
                continue;
            }
            match (&m.tree, &m.error) {
                (Some(t), _) => {
                    if t.len() == 0 && v.members.len() != 1 {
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
        if self.wsh.reveal_hidden && q.is_empty() {
            items.extend(self.ws_hidden_list().into_iter().map(WsItem::Hidden));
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

    /// The project tree sidebar.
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
                count(colls, "folder")
            )
        } else {
            format!(
                "{} · {}{}",
                count(colls, "folder"),
                count(total, "request"),
                if truncated { " (search limited)" } else { "" }
            )
        };
        // A project without requests (no folder, or one empty folder): what to do first,
        // not an error card. Under the one folder's node, never over it.
        let one_empty = colls == 1 && total == 0 && self.has_folder() && self.rows.is_empty();
        // Laid over the list, below its rows (the one folder's node), so it never pushes past
        // the sidebar into the footer.
        let hint_top = if colls == 0 { 0 } else { self.wsh.items.len() };
        let empty_hint = ((colls == 0 || one_empty) && !filtering).then(|| {
            let lead = if colls == 0 {
                "Nothing here yet."
            } else {
                "No requests yet."
            };
            empty_project_hint(hint_top, lead, cx)
        });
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
                            .child(label("Project", p).whitespace_nowrap())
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
                            .when(hidden > 0, |d| {
                                let tip = if self.wsh.reveal_hidden {
                                    "Stop showing hidden folders".to_owned()
                                } else {
                                    format!("Show hidden folders ({hidden})")
                                };
                                d.child(
                                    icon_btn(
                                        "ws-reveal-hidden",
                                        if self.wsh.reveal_hidden {
                                            "@eye-off"
                                        } else {
                                            "@eye"
                                        },
                                        tip,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| this.ws_toggle_reveal_hidden(cx),
                                    )),
                                )
                            })
                            .child(
                                icon_btn("ws-export", "@upload", "Export the project", p).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.open_export_dialog(
                                            crate::ws_export::ExportTarget::Workspace,
                                            cx,
                                        )
                                    }),
                                ),
                            )
                            .child(
                                icon_btn(
                                    "sb-import",
                                    "@import",
                                    "Import into this project (⇧⌘I)",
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
                                icon_btn("sb-settings", "@settings", "Project settings", p)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_project_settings(window, cx)
                                    })),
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.has_folder() {
                                            let f = this.default_folder();
                                            this.new_folder_in(&f, cx)
                                        } else {
                                            this.new_top_folder(window, cx)
                                        }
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
                    .overflow_hidden()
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
                                .flex()
                                .items_center()
                                .gap(s(4.))
                                .px(s(6.))
                                .h(s(20.))
                                .rounded(s(radius::M))
                                .border_1()
                                .border_color(p.c(p.border))
                                .cursor_pointer()
                                .text_color(p.c(p.accent))
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .tooltip(crate::ui::tip(
                                    "Folders hidden from the tree (their files are kept)",
                                ))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.ws_toggle_reveal_hidden(cx)),
                                )
                                .child(icon("eye", 12.0, p.c(p.accent)))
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
            Some(WsItem::Row(i, r)) => {
                self.tree_row(("ws-row", ix), r, Some(*i), active_src, 1, cx)
            }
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
            Some(WsItem::Hidden(root)) => self.ws_hidden_row(ix, root.clone(), cx),
            None => div().into_any_element(),
        }
    }

    /// A hidden folder shown dimmed in the tree, with Show to bring it back.
    fn ws_hidden_row(&self, ix: usize, root: PathBuf, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let name = folder_name(&root);
        crate::qa::idiv(("ws-hidden-row", ix))
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(crate::theme::row_h()))
            .px(s(6.))
            .text_size(s(font::S))
            .text_color(p.c(p.faint))
            .tooltip(crate::ui::tip(format!(
                "{name} is hidden from your tree; its files are kept — {}",
                root.display()
            )))
            .child(icon("folder", 14.0, p.c(p.faint)))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(div().flex_none().text_size(s(font::XS)).child("hidden"))
            .child(
                crate::qa::idiv(("ws-unhide", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(4.))
                    .px(s(6.))
                    .h(s(20.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_color(p.c(p.accent))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.ws_unhide(&root, cx)
                    }))
                    .child(icon("eye", 12.0, p.c(p.accent)))
                    .child("Show"),
            )
            .into_any_element()
    }

    /// A top-level folder.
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
        let tip = format!("{name} — {}", m.root.display());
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
            // The folder's settings (shared auth, base URL, scripts), one click away.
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
                    .tooltip(crate::ui::tip("Folder actions"))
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
fn load_member(
    root: &Path,
    cache_dir: &Path,
) -> Result<(Arc<WorkspaceIndex>, Arc<TreeIndex>), String> {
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
    let tree = Arc::new(TreeIndex::build(&idx));
    Ok((Arc::new(idx), tree))
}

/// Make a new top-level folder `name` of the project at `project`
/// (`collections/<slug>/rigel.toml`, a free directory name) and return its root.
pub(crate) fn create_top_folder(project: &Path, name: &str) -> Result<PathBuf, String> {
    let base = project.join(rigel_model::project::COLLECTIONS_DIR);
    let slug = rigel_model::fs::slugify(name);
    let mut dir = base.join(&slug);
    let mut n = 2;
    while dir.exists() {
        dir = base.join(format!("{slug}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let root = rigel_workspace::scaffold::create_collection(
        &dir,
        name,
        rigel_workspace::scaffold::Template::Empty,
    )
    .map_err(|e| e.to_string())?;
    Ok(rigel_model::portable::canonicalize(&root).unwrap_or(root))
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

/// The one quiet line over the empty tree of a project without requests (ADR 0035), laid
/// over the list below its first `rows` rows: "<lead> New request (\u{2318}N) \u{b7} Import", the
/// two actions as small inline links (the header has New folder).
fn empty_project_hint(rows: usize, lead: &'static str, cx: &mut Context<AppView>) -> AnyElement {
    let p = pal(cx);
    let link = |id: &'static str, text: String| {
        crate::qa::idiv(id)
            .cursor_pointer()
            .text_color(p.c(p.accent))
            .hover(|d| d.underline())
            .tab_index(0)
            .focus(|d| d.underline())
            .child(text)
    };
    crate::qa::idiv("ws-empty")
        .absolute()
        .top(s(rows as f32 * crate::theme::row_h()))
        .left_0()
        .right_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(s(4.))
        .px(s(28.))
        .py(s(4.))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child(lead)
        .child(
            link(
                "ws-empty-request",
                crate::ui::plat("New request (\u{2318}N)"),
            )
            .on_click(cx.listener(|this, _, window, cx| this.new_request_in("", window, cx))),
        )
        .child("\u{b7}")
        .child(
            link("ws-empty-import", "Import".into()).on_click(cx.listener(
                |this, _, window, cx| {
                    this.toggle_tool(crate::panels::host::Tool::Import, window, cx)
                },
            )),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_say_folder_and_project() {
        let all: Vec<String> = project_menu_items()
            .into_iter()
            .map(|(l, _, _)| l)
            .collect();
        assert!(
            all.iter().all(|l| !l.to_lowercase().contains("collection")),
            "{all:?}"
        );
        assert!(all.iter().any(|l| l == "Project settings…"));
        assert!(all.iter().any(|l| l == "Run project…"));
    }

    #[test]
    fn a_new_top_folder_is_named_and_numbered() {
        let t = tempfile::tempdir().unwrap();
        crate::test_project::make_bare(t.path());
        let a = create_top_folder(t.path(), FIRST_FOLDER).unwrap();
        assert!(a.ends_with("collections/api") && a.join("rigel.toml").is_file());
        let b = create_top_folder(t.path(), FIRST_FOLDER).unwrap();
        assert!(b.ends_with("collections/api-2"), "{}", b.display());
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
