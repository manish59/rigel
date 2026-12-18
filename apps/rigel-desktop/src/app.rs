//! `AppView`: the root view. State and logic live here; rendering is split
//! across `render.rs`, `sidebar.rs`, `tabbar.rs`, `request_bar.rs`,
//! `chrome.rs`, `palette.rs` and `welcome.rs` (all `impl AppView`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use gpui::Focusable as _;
use gpui::{
    AnyView, App, AppContext as _, Bounds, Context, Entity, FocusHandle, Pixels, Point,
    SharedString, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use rigel_engine::HttpClient;
use rigel_engine::auth::TokenCache;
use rigel_model::{Auth, Environment, Request, Variable};
use rigel_script::VariableScopes;
use rigel_workspace::{
    ResponseCache, ResponseMeta, ResponseRef, SessionState, SessionWriter, TabState,
    WorkspaceIndex, session_file,
};

use crate::exec::{self, Resp, RespState, runtime};
use crate::model::{
    Draft, DraftEvent, Inflight, Settings, base_dir_for, confirmed_removed, move_item,
    pin_boundary, remap_path,
};
use crate::panels::request::{PANELS, PanelCtx};
use crate::panels::response::ResponseView;
use crate::{ops, theme};

/// Process start (startup measurement).
pub static T0: OnceLock<Instant> = OnceLock::new();
/// Milliseconds from process start to the first presented frame.
pub static STARTUP_MS: OnceLock<f64> = OnceLock::new();
/// Trees up to this many nodes are filtered inline (well under a millisecond).
const SYNC_FILTER_NODES: usize = 5_000;
/// Number of root renders (diagnostics for the idle benchmark).
pub static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The open project (ADR 0035): its environments, connections, trust and run values,
/// and the **current top-level folder** (on disk a collection, `collections/<service>/`).
///
/// Every top-level folder of the project is in the sidebar tree (`wsh.view.members`,
/// `ws_view.rs`), each with its own index. The current one is the folder of the active
/// tab (or of the last sidebar action); its index is mirrored here so request, send and
/// panel code can keep reading `root`/`index`/`tree`. Switching it is instant
/// ([`AppView::switch_folder`]): no tab closes and nothing is re-read.
pub struct Workspace {
    /// Root of the current top-level folder; the project root while the project has none.
    pub root: PathBuf,
    /// Sidebar index of the current folder (shared: revalidation reads it without a copy).
    pub index: Arc<WorkspaceIndex>,
    /// Flat search index of `index` for the sidebar rows and filter.
    pub tree: Arc<crate::sidebar_index::TreeIndex>,
    /// Environments: the project's shared `environments/`, or the collection's own
    /// (ADR 0030). Personal `.local/` values are not in here (they are never saved).
    pub envs: Vec<Environment>,
    /// Selected environment. Always set in a project with environments; a collection that
    /// is in no project may have none selected, as in beta.1.
    pub active_env: Option<usize>,
    /// Where environments and connections come from, and the keychain scope.
    pub project: rigel_model::project::ProjectContext,
    /// Personal values per environment name (`environments/.local/<env>.toml`), applied
    /// on top of the environment when sending and running, never written by a save.
    pub overlays: HashMap<String, Vec<Variable>>,
    /// Run values: what extract rules, "Set as variable" and scripts set this session.
    /// Highest precedence, in memory only (ADR 0030).
    pub run: Vec<Variable>,
    /// Git branch, if the root is in a repository.
    pub branch: Option<String>,
    /// Trust of the project (restricted until the user trusts it; covers every folder).
    pub trust: crate::trust::WorkspaceTrust,
}

/// Live (materialized) state of a tab; created when it first becomes active.
pub struct Live {
    /// The editable request.
    pub draft: Entity<Draft>,
    /// Request panel entities, created lazily.
    pub panels: Vec<Option<AnyView>>,
    /// Hosted protocol state (WebSocket, gRPC, Kafka, messaging, database tabs).
    pub proto: Option<crate::proto_tab::ProtoLive>,
    /// Active request panel.
    pub panel_ix: usize,
    /// The editor of a manual step (replaces the request bar and panels).
    pub manual: Option<Entity<crate::panels::manual::ManualEditor>>,
    /// Response section.
    pub resp: Entity<ResponseView>,
    /// The in-flight request (generation-checked, see [`Inflight`]).
    pub inflight: Inflight<exec::Cancel>,
    /// This tab's own URL input (never `set_value`d while unfocused: that
    /// restarts the caret blink loop and burns idle CPU).
    pub url: Entity<InputState>,
    _url_sub: Subscription,
    _subs: Vec<Subscription>,
}

/// A tab is a small struct; only the active one renders.
pub struct Tab {
    /// Unique id.
    pub id: u64,
    /// Request path inside its top-level folder (`None` for scratch requests).
    pub src: Option<String>,
    /// Root of the top-level folder `src` belongs to (`None` for scratch requests).
    pub folder: Option<PathBuf>,
    /// Display title.
    pub title: String,
    /// Method for the badge.
    pub method: String,
    /// Pinned tabs sit left and have no close button.
    pub pinned: bool,
    /// Unsaved edits.
    pub dirty: bool,
    /// Request waiting to be materialized (restored draft or scratch).
    pub pending: Option<Request>,
    /// Materialized state.
    pub live: Option<Live>,
    /// Cached last response (for session restore).
    pub resp_ref: Option<ResponseRef>,
}

/// Sidebar row.
pub struct Row {
    /// Nesting depth.
    pub depth: usize,
    /// Label.
    pub label: SharedString,
    /// Collection-relative path.
    pub path: SharedString,
    /// Folder or request.
    pub kind: RowKind,
}

/// Folder or request row.
pub enum RowKind {
    /// A folder.
    Folder {
        /// Expanded.
        open: bool,
        /// Direct children.
        count: usize,
    },
    /// A request.
    Req {
        /// HTTP method.
        method: SharedString,
    },
}

impl RowKind {
    /// A folder row.
    pub fn folder(open: bool, count: usize) -> Self {
        RowKind::Folder { open, count }
    }

    /// A request row.
    pub fn req(method: &SharedString) -> Self {
        RowKind::Req {
            method: method.clone(),
        }
    }
}

/// Matching requests and the tree they index into.
pub type FilterMatches = (
    Arc<crate::sidebar_index::TreeIndex>,
    Arc<crate::sidebar_index::Matches>,
);

/// The sidebar filter's current result.
#[derive(Default)]
pub struct FilterState {
    /// Bumped on every query change; a result for an older one is dropped.
    pub generation: u64,
    /// Normalized query the matches belong to (empty: no filter).
    pub query: String,
    /// Matching requests, when a filter is applied.
    pub matches: Option<FilterMatches>,
    /// The filter running in the background, if any.
    pub task: Option<gpui::Task<()>>,
}

/// What a context menu acts on.
#[derive(Clone)]
pub enum MenuTarget {
    /// A sidebar row.
    Row { path: String, is_folder: bool },
    /// The sidebar background (root).
    Root,
    /// A collection node of the workspace view (member index, `ws_view.rs`).
    Coll(usize),
    /// A tab by id.
    Tab(u64),
}

/// An open context menu.
pub struct CtxMenu {
    /// Window position.
    pub pos: Point<Pixels>,
    /// Target.
    pub target: MenuTarget,
}

/// A pending destructive confirmation.
pub enum Confirm {
    /// Delete a request or folder.
    Delete {
        /// Path.
        path: String,
        /// Folder or request.
        is_folder: bool,
        /// Name for the prompt.
        label: String,
    },
    /// Close a tab with unsaved changes.
    CloseDirty {
        /// Tab id.
        id: u64,
        /// Title.
        label: String,
    },
    /// "Save as": a `folder/name` text field.
    SaveAs {
        /// The path input.
        input: Entity<InputState>,
        _sub: Subscription,
    },
    /// Dirty tabs stand in the way of quitting or opening another collection.
    Unsaved {
        /// What to do once resolved.
        then: AfterUnsaved,
        /// Number of tabs with unsaved changes.
        count: usize,
    },
}

/// What happens after the unsaved-changes prompt is resolved.
#[derive(Clone, Debug)]
pub enum AfterUnsaved {
    /// Quit the app.
    Quit,
    /// Open another collection.
    Open(PathBuf),
    /// Close the project (see `coll_tabs.rs`).
    Close,
}

/// Inline rename state.
pub struct Rename {
    /// Path being renamed.
    pub path: String,
    /// Folder or request.
    pub is_folder: bool,
    /// Text input.
    pub input: Entity<InputState>,
    /// Tab whose title shows the field (`None`: the sidebar row shows it).
    pub tab: Option<u64>,
    pub(crate) _sub: Subscription,
}

/// What a splitter drag is resizing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DragKind {
    /// Sidebar width.
    Sidebar,
    /// Request/response split.
    Split,
}

/// Welcome-screen status line.
#[derive(Default)]
pub struct WelcomeState {
    /// Message (progress or error).
    pub message: Option<String>,
    /// A long operation is running.
    pub busy: bool,
    // ---- new collection (see `new_collection.rs`) ----
    /// Open "New collection" dialog.
    pub new_collection: Option<crate::new_collection::Dialog>,
    /// Root of a collection just created here, until it has opened.
    pub fresh_root: Option<PathBuf>,
    /// Requests (collection-relative) to open once `fresh_root` has opened.
    pub open_after: Vec<String>,
    /// Scratch requests kept from the last session (`None`: not read yet).
    pub scratch_saved: Option<usize>,
}

/// The root view.
pub struct AppView {
    /// Open collection.
    pub ws: Option<Workspace>,
    /// Visible sidebar rows.
    pub rows: Vec<Row>,
    /// Expanded folder paths.
    pub expanded: HashSet<String>,
    /// Sidebar filter input.
    pub filter: Entity<InputState>,
    /// Sidebar filter result (computed off the UI thread for large trees).
    pub filtering: FilterState,
    /// Focus taken away while the window is in the background (restored on return).
    pub parked_focus: Option<FocusHandle>,
    /// Open tabs.
    pub tabs: Vec<Tab>,
    /// Active tab index.
    pub active: usize,
    pub(crate) next_id: u64,
    /// Shared URL input.
    pub url_input: Entity<InputState>,
    /// Custom-method input in the method dropdown.
    pub method_input: Entity<InputState>,
    /// Settings (persisted).
    pub settings: Settings,
    /// HTTP client shared by all requests.
    pub client: HttpClient,
    pub(crate) tokens: Arc<TokenCache>,
    /// Root focus handle.
    pub focus: FocusHandle,
    /// Sidebar visible.
    pub sidebar_open: bool,
    /// Method dropdown open.
    pub method_open: bool,
    /// Environment popover open.
    pub env_open: bool,
    /// Environment previewed in the popover.
    pub env_preview: Option<usize>,
    /// The environment chosen per project root this session (the picker writes it to
    /// `rigel-project.toml` in the background; opening another collection of the project
    /// reads this first).
    pub project_envs: HashMap<PathBuf, String>,
    /// Context menu.
    pub menu: Option<CtxMenu>,
    /// Confirmation dialog.
    pub confirm: Option<Confirm>,
    /// Inline rename.
    pub rename: Option<Rename>,
    pub(crate) pending_rename: Option<String>,
    /// Command palette.
    pub palette: Option<crate::palette::PaletteState>,
    /// Git drawer (palette: "Git: toggle panel").
    pub git_panel: Option<Entity<crate::panels::git::GitPanel>>,
    /// Cookie manager drawer (palette: "Cookies: manage").
    pub cookie_panel: Option<Entity<crate::panels::cookies::CookiePanel>>,
    /// Compare drawer (palette: "Compare: responses and requests").
    pub compare_panel: Option<Entity<crate::panels::compare::ComparePanel>>,
    /// GitHub sign-in sheet (palette: "GitHub: sign in").
    pub gh_signin: Option<Entity<crate::panels::github::view::SignInSheet>>,
    /// GitHub repo browser (palette: "GitHub: browse repositories").
    pub gh_repos: Option<Entity<crate::panels::github::view::RepoSheet>>,
    /// Splitter being dragged.
    pub drag: Option<DragKind>,
    pub(crate) center_bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Transient message.
    pub toast: Option<String>,
    /// The toast shown is an error, with its error-log entry ("Details").
    pub toast_err: Option<u64>,
    /// Welcome screen state.
    pub welcome: WelcomeState,
    /// Clone-URL input on the welcome screen.
    pub clone_input: Entity<InputState>,
    pub(crate) cache: ResponseCache,
    pub(crate) cache_dir: PathBuf,
    pub(crate) tab_scroll: gpui::ScrollHandle,
    pub(crate) sidebar_scroll: gpui::UniformListScrollHandle,
    startup_hooked: bool,
    /// Demo/bench run: never touch the user's settings, recents or session.
    pub(crate) ephemeral: bool,
    /// Scroll the active tab into view on the next render.
    pub(crate) reveal_tab: bool,
    /// The "all tabs" overflow list is open.
    pub(crate) tab_menu_open: bool,
    /// The open `{{variable}}` popover.
    pub(crate) var_pop: Option<crate::varpop::VarPop>,
    /// The `{{` autocomplete popup of this window.
    pub var_complete: Entity<crate::widgets::var_complete::VarComplete>,
    /// Environment editor, color bar and production guard.
    pub env_panel: crate::panels::env::EnvHost,
    /// Tool windows (runner, history, console, import, export, codegen).
    pub tools: crate::panels::host::Tools,
    /// Update checks, downloads and installs (Settings > Updates, status bar).
    pub updater: Entity<crate::updater::Updater>,
    /// "Report a problem" sheet and the crash banner.
    pub report: crate::panels::report::ReportHost,
    /// The open "About Rigel" dialog.
    pub about: Option<crate::about::AboutState>,
    /// Sent-request history (in memory, this session).
    pub history: rigel_app_core::state::history::History,
    /// Background session writer (debounced, off the UI thread).
    pub(crate) writer: SessionWriter,
    session_timer: bool,
    /// Autosave: per tab, a counter bumped by each edit (a timer saves only if still current).
    pub(crate) autosave_gen: HashMap<u64, u64>,
    /// Tabs whose last autosave failed (the error was shown once).
    pub(crate) autosave_failed: HashSet<u64>,
    /// Tabs edited this session (a restored draft is not saved until the user edits it).
    pub(crate) autosave_edited: HashSet<u64>,
    /// How long a tab stays unchanged before "After a pause" saves it.
    pub(crate) autosave_delay: std::time::Duration,
    open_gen: u64,
    reval_gen: u64,
    /// The open flow: loading card, collection chooser, errors (`open_ui.rs`).
    pub(crate) opening: Option<crate::open_ui::OpenState>,
    /// The background re-scan in flight (its number), if any.
    reval_running: Option<u64>,
    /// A slow background re-scan is running ("Refreshing" in the status bar).
    pub(crate) reval_shown: bool,
    /// The project switcher in the title bar: transient UI state.
    pub(crate) colls: crate::coll_tabs::CollTabsUi,
    /// The navigation rail and its sidebar sections (`rail.rs`, ADR 0032).
    pub(crate) nav: crate::rail::NavState,
    /// Workspace view: every collection of a folder in one sidebar (`ws_view.rs`).
    pub(crate) wsh: crate::ws_view::WsHost,
    /// Open tabs whose files changed on disk (`disk_conflict.rs`).
    pub(crate) disk: crate::disk_conflict::DiskWatch,
    /// "What this tests", prove, coverage and the cross-test wizard (`assure_ui.rs`).
    pub(crate) assure: crate::assure_ui::AssureHost,
    _subs: Vec<Subscription>,
}

use std::rc::Rc;

impl AppView {
    /// Build the view. Does no disk I/O besides reading settings; the
    /// workspace opens in the background after the first frame.
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        root: Option<PathBuf>,
        ephemeral: bool,
    ) -> Self {
        let mut settings = if ephemeral {
            Settings::default()
        } else {
            Settings::load(&crate::model::settings_path())
        };
        if ephemeral || crate::qa::active() {
            // Demo/bench/screenshot runs may force a theme.
            match std::env::var("RIGEL_THEME").as_deref() {
                Ok("light") => settings.theme = crate::model::ThemeMode::Light,
                Ok("dark") => settings.theme = crate::model::ThemeMode::Dark,
                _ => {}
            }
        }
        theme::set_ui_scale(settings.ui_scale);
        theme::set_editor_px(settings.editor_px);
        crate::outside_files::set_ephemeral(ephemeral);
        cx.set_global(crate::outside_files::OutsideFilesPref(
            settings.outside_files,
        ));
        crate::panels::request::scripts::set_default_lang(settings.default_script_lang);

        // Before any field is created: fields attach to it as they are built.
        let var_complete = crate::widgets::var_complete::VarComplete::install(cx);
        let me = cx.entity().downgrade();
        var_complete.update(cx, |v, _| {
            v.set_source(move |cx| {
                me.upgrade()
                    .map(|app| app.read(cx).var_complete_source())
                    .unwrap_or_default()
            })
        });
        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Enter URL, e.g. {{base_url}}/users")
        });
        crate::widgets::var_complete::attach_input(&url_input, window, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter requests"));
        let method_input = cx.new(|cx| InputState::new(window, cx).placeholder("Custom method"));
        let clone_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("github.com/owner/repo or URL"));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &filter,
            window,
            |this: &mut Self, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.filter_changed(cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &method_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let m = input.read(cx).value().trim().to_uppercase();
                    if !m.is_empty()
                        && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                        && let Some(live) = this.tabs.get(this.active).and_then(|t| t.live.as_ref())
                    {
                        live.draft.update(cx, |d, cx| d.set_method(m, cx));
                        this.method_open = false;
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &var_complete,
            window,
            |this: &mut Self,
             _,
             ev: &crate::widgets::var_complete::VarCompleteEvent,
             window,
             cx| match ev {
                crate::widgets::var_complete::VarCompleteEvent::Create(name) => {
                    this.create_variable(name, window, cx)
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &clone_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.clone_from_input(window, cx);
                }
            },
        ));
        // Follow the system appearance when the mode is System.
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            this.apply_theme(window, cx);
        }));

        let cache_dir = crate::paths::cache_dir();
        let cache = ResponseCache::new(cache_dir.join("responses"), 512 * 1024 * 1024);
        let upd_user = settings.updates.clone();
        let updater = cx
            .new(|cx| crate::updater::Updater::new(upd_user, ephemeral || crate::qa::active(), cx));
        subs.push(cx.subscribe(
            &updater,
            |this: &mut Self, _, ev: &crate::updater::UpdaterEvent, cx| match ev {
                crate::updater::UpdaterEvent::Persist(u) => {
                    this.settings.updates = u.clone();
                    this.save_settings();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.observe(&updater, |_, _, cx| cx.notify()));
        // "Files outside the collection" changed (Settings, or "Remember my choice").
        subs.push(cx.observe_global::<crate::outside_files::OutsideFilesPref>(
            |this: &mut Self, cx| {
                let mode = cx.global::<crate::outside_files::OutsideFilesPref>().0;
                if this.settings.outside_files != mode {
                    this.settings.outside_files = mode;
                    this.save_settings();
                }
            },
        ));
        subs.push(
            cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                this.window_activation_changed(window, cx)
            }),
        );
        let focus = cx.focus_handle();
        window.focus(&focus);

        let mut this = Self {
            ws: None,
            rows: Vec::new(),
            expanded: HashSet::new(),
            filter,
            filtering: FilterState::default(),
            parked_focus: None,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            url_input,
            method_input,
            settings,
            client: HttpClient::with_cookie_store(
                None,
                crate::panels::cookies::store::shared().clone(),
            ),
            tokens: Arc::new(TokenCache::default()),
            focus,
            sidebar_open: true,
            method_open: false,
            env_open: false,
            env_preview: None,
            project_envs: HashMap::new(),
            menu: None,
            confirm: None,
            rename: None,
            pending_rename: None,
            palette: None,
            git_panel: None,
            cookie_panel: None,
            compare_panel: None,
            gh_signin: None,
            gh_repos: None,
            drag: None,
            center_bounds: Rc::new(std::cell::Cell::new(Bounds::default())),
            toast: None,
            toast_err: None,
            welcome: WelcomeState::default(),
            clone_input,
            cache,
            cache_dir,
            tab_scroll: gpui::ScrollHandle::new(),
            sidebar_scroll: gpui::UniformListScrollHandle::new(),
            startup_hooked: false,
            ephemeral,
            reveal_tab: false,
            tab_menu_open: false,
            var_pop: None,
            var_complete,
            env_panel: Default::default(),
            tools: crate::panels::host::Tools::new(window, cx),
            updater,
            report: crate::panels::report::ReportHost::load(),
            about: None,
            history: crate::panels::host::new_history(),
            writer: SessionWriter::new(std::time::Duration::from_millis(250)),
            session_timer: false,
            autosave_gen: HashMap::new(),
            autosave_failed: HashSet::new(),
            autosave_edited: HashSet::new(),
            autosave_delay: crate::autosave::PAUSE,
            open_gen: 0,
            reval_gen: 0,
            opening: None,
            reval_running: None,
            reval_shown: false,
            colls: Default::default(),
            nav: Default::default(),
            wsh: Default::default(),
            disk: Default::default(),
            assure: Default::default(),
            _subs: subs,
        };
        // Last chance: write the session synchronously when the app quits.
        let quit_sub = cx.on_app_quit(|this: &mut Self, cx| {
            this.autosave_flush(cx);
            this.flush_session(cx);
            async {}
        });
        this._subs.push(quit_sub);
        if !ephemeral {
            let prefs = crate::panels::app_settings::prefs::NetPrefs::load(
                &crate::panels::app_settings::prefs::path(),
            );
            this.client.set_network(prefs.to_network());
            crate::panels::app_settings::prefs::set_current(prefs);
        }
        this.apply_theme(window, cx);
        if let Some(root) = root {
            this.open_workspace(root, window, cx);
        } else if !ephemeral && !cfg!(test) {
            // The project open at quit opens again.
            // (Tests call `restore_last_project` themselves.)
            this.restore_last_project(window, cx);
        }
        this
    }

    /// Apply the chosen theme mode (System follows the OS) instantly.
    pub fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sys = matches!(
            window.appearance(),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        );
        theme::set_dark(cx, self.settings.theme.is_dark(sys));
        cx.notify();
    }

    /// Cycle System, Light, Dark.
    pub fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.theme = self.settings.theme.next();
        self.save_settings();
        self.apply_theme(window, cx);
        let name = match self.settings.theme {
            crate::model::ThemeMode::System => "System",
            crate::model::ThemeMode::Light => "Light",
            crate::model::ThemeMode::Dark => "Dark",
        };
        self.toast(format!("Theme: {name}"), cx);
    }

    /// Called once per render: records time to first frame.
    pub(crate) fn hook_startup(&mut self, window: &mut Window) {
        if !self.startup_hooked {
            self.startup_hooked = true;
            window.on_next_frame(|_, _| {
                if let Some(t0) = T0.get() {
                    let _ = STARTUP_MS.set(t0.elapsed().as_secs_f64() * 1000.0);
                }
            });
        }
    }

    // ---- toasts ------------------------------------------------------------

    /// Show a transient message in the status bar.
    pub fn toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        let err = crate::ui::is_error_msg(&msg);
        self.show_toast(msg, err, cx);
    }

    /// A toast that is an error whatever its wording (a raw I/O or parse message): red,
    /// with Copy and Details, recorded in the error log.
    pub fn toast_error(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast(msg.into(), true, cx);
    }

    fn show_toast(&mut self, msg: String, err: bool, cx: &mut Context<Self>) {
        self.toast_err = None;
        if err {
            // Local, scrubbed log; feeds "last error" in a problem report.
            rigel_diag::log::error(&msg);
            // The app-wide error log (Console → Errors), with what was open.
            let context = self
                .ws
                .as_ref()
                .map(|w| w.index.collection_name.clone())
                .unwrap_or_default();
            self.toast_err = Some(crate::widgets::errors::record(
                cx,
                crate::widgets::errors::source_of(&msg),
                &msg,
                &context,
            ));
        }
        self.toast = Some(msg.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _ = runtime()
                .spawn(async { tokio::time::sleep(std::time::Duration::from_secs(4)).await })
                .await;
            this.update(cx, |this, cx| {
                if this.toast.as_deref() == Some(msg.as_str()) {
                    this.toast = None;
                    this.toast_err = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // ---- workspace ---------------------------------------------------------

    /// Open a project, given its root or one of its top-level folders: index from cache,
    /// session restore, background revalidation. The window has already painted.
    ///
    /// A top-level folder of the project already open only becomes the current folder
    /// (instant, nothing closes). Another project asks first when tabs have unsaved
    /// changes (Save all / Discard / Cancel), unless their drafts are safely in the
    /// session store (they come back when the project opens again).
    pub fn open_workspace(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening.is_none() && self.ws.is_some() {
            let canon = rigel_model::portable::canonicalize(&root).unwrap_or(root.clone());
            if self.ws_member_ix(&canon).is_some() {
                self.switch_folder(&canon, cx);
                self.after_open_new_collection(&canon, window, cx);
                cx.notify();
                return;
            }
            // A top-level folder just made in this project (import, new folder): it
            // joins the tree.
            let project = self.ws.as_ref().map(|w| w.project.project_root.clone());
            if !self.is_scratch()
                && project.is_some_and(|p| canon.starts_with(&p) && canon != p)
                && rigel_workspace::is_collection(&canon)
            {
                let name = std::fs::read_to_string(canon.join(rigel_model::fs::COLLECTION_FILE))
                    .ok()
                    .and_then(|t| toml::from_str::<rigel_model::CollectionMeta>(&t).ok())
                    .map(|m| m.name)
                    .unwrap_or_default();
                self.ws_adopt(&canon, &name, cx);
                self.after_open_new_collection(&canon, window, cx);
                return;
            }
            if self
                .ws
                .as_ref()
                .is_some_and(|w| w.project.project_root == canon)
            {
                return;
            }
        }
        self.autosave_flush(cx);
        let count = self.dirty_count();
        // Scratch tabs are kept in the session store, so leaving needs no prompt.
        if self.ws.is_some() && count > 0 && !self.is_scratch() && !self.drafts_parked(cx) {
            self.confirm = Some(Confirm::Unsaved {
                then: AfterUnsaved::Open(root),
                count,
            });
            cx.notify();
            return;
        }
        self.open_workspace_now(root, window, cx);
    }

    /// Make a running re-scan of the current folder stale (its result is ignored).
    pub(crate) fn reval_bump(&mut self) {
        self.reval_gen += 1;
    }

    /// Make any running open stale (its result is then ignored).
    pub(crate) fn bump_open_gen(&mut self) -> u64 {
        self.open_gen += 1;
        self.open_gen
    }

    /// The number of the newest open (see [`Self::bump_open_gen`]).
    pub(crate) fn open_gen(&self) -> u64 {
        self.open_gen
    }

    fn open_workspace_now(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Keep the collection we are leaving restorable.
        self.flush_session(cx);
        self.forget_secrets();
        // Idle pooled database connections belong to the project we are leaving.
        crate::exec::evict_hubs();
        // Windows: `C:\…`, not `\\?\C:\…`, in titles, recents and session keys.
        let root = rigel_model::portable::canonicalize(&root).unwrap_or(root);
        let cache_dir = self.cache_dir.clone();
        let r2 = root.clone();
        self.open_gen += 1;
        let gen_ = self.open_gen;
        let ephemeral = self.ephemeral;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel2 = cancel.clone();
        let job = runtime().spawn_blocking(move || {
            if !r2.is_dir() {
                return Opened::Failed(if r2.exists() {
                    "This is a file, not a folder.".into()
                } else {
                    "The folder does not exist (moved or deleted?).".into()
                });
            }
            // A folder that holds collections (or none): a bounded search,
            // never a walk of the whole tree.
            if !rigel_workspace::is_collection(&r2) {
                let found = rigel_workspace::find_collections(
                    &r2,
                    rigel_workspace::FindLimits::default(),
                    &cancel2,
                );
                // A project without any top-level folder yet opens as it is: an empty
                // tree with "New folder", "New request" and "Import…" (ADR 0035).
                if found.found.is_empty()
                    && let Some(pr) = rigel_model::project::find_project(&r2)
                {
                    let same =
                        pr == r2 || rigel_model::portable::canonicalize(&pr).is_ok_and(|p| p == r2);
                    if same {
                        return load_project(&r2, false, &cache_dir, ephemeral);
                    }
                    // A folder inside a project with nothing in it: the project opens.
                    return Opened::Project(pr);
                }
                // Everything found belongs to one project (a folder above it, or a subfolder
                // of it: opening any folder of a project opens the project): that project
                // opens directly, no chooser (BUG-013). A truncated search may have missed
                // other projects, so it asks.
                if !found.found.is_empty() && !found.truncated {
                    let mut roots = found
                        .found
                        .iter()
                        .map(|c| rigel_model::project::find_project(&c.root));
                    if let Some(Some(first)) = roots.next()
                        && first != r2
                        && roots.all(|p| p.as_ref() == Some(&first))
                    {
                        return Opened::Project(first);
                    }
                }
                // A folder of projects (each collection in its own) shows the chooser; any
                // other folder outside a project is asked to become one (ADR 0033).
                let ask = rigel_model::project::find_project(&r2).is_none()
                    && (found.found.is_empty()
                        || found
                            .found
                            .iter()
                            .any(|c| rigel_model::project::find_project(&c.root).is_none()));
                return Opened::NotACollection(found, ask);
            }
            load_project(&r2, true, &cache_dir, ephemeral)
        });
        self.begin_opening(&root, gen_, cancel, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await;
            this.update_in(cx, |this, window, cx| {
                // A newer open (or Cancel) superseded this one.
                if this.open_gen != gen_ {
                    return;
                }
                let res = res.unwrap_or_else(|e| Opened::Failed(format!("Opening stopped: {e}")));
                this.finish_open(root, res, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Apply the result of [`Self::open_workspace_now`].
    fn finish_open(
        &mut self,
        root: PathBuf,
        res: Opened,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::open_ui::OpenState;
        self.welcome.message = None;
        let loaded = match res {
            Opened::Ready(l) => l,
            Opened::Failed(message) => {
                self.open_failed(root, message, window, cx);
                return;
            }
            Opened::Project(project_root) => {
                self.opening = None;
                self.open_workspace_now(project_root, window, cx);
                return;
            }
            Opened::NotInProject => {
                // "Make this a project?" (ADR 0033): one click, or nothing opens.
                self.opening = Some(OpenState::NoProject {
                    root,
                    collection: true,
                });
                self.restore_window_title(window);
                cx.notify();
                return;
            }
            Opened::NotACollection(found, ask_project) => {
                // A project folder opens in Project view directly (ADR 0030).
                if !found.found.is_empty()
                    && root.join(rigel_model::project::PROJECT_FILE).is_file()
                {
                    self.opening = None;
                    self.open_as_workspace(root, found.found, found.truncated, window, cx);
                    return;
                }
                self.opening = Some(if ask_project {
                    // Not a project: "Make this a project?" (ADR 0033); refusing opens nothing.
                    OpenState::NoProject {
                        root,
                        collection: false,
                    }
                } else if found.found.is_empty() {
                    OpenState::NoCollection {
                        root,
                        truncated: found.truncated,
                    }
                } else {
                    OpenState::Choose {
                        root,
                        found: found.found,
                        truncated: found.truncated,
                    }
                });
                self.restore_window_title(window);
                cx.notify();
                return;
            }
        };
        self.opening = None;
        let Loaded {
            idx: (index, tree),
            session,
            envs,
            branch,
            trust,
            project,
            overlays,
        } = *loaded;
        let active_env = self.initial_env(&project, &envs);
        if !self.ephemeral && !crate::scratch::is_scratch_root(&root) {
            self.settings.push_recent(&root);
            self.settings.push_recent_project(&project.project_root);
        }
        self.project_opened(&project.project_root);
        self.save_settings();
        window.set_window_title(&format!("{} — Rigel", project.name()));
        crate::panels::safety::connect::set_active(Some((
            root.clone(),
            project.project_root.clone(),
        )));
        self.ws = Some(Workspace {
            root: root.clone(),
            index,
            tree,
            envs,
            active_env,
            project,
            overlays,
            run: Vec::new(),
            branch,
            trust,
        });
        self.close_all_protos(cx);
        self.tabs.clear();
        self.disk.clear_seen();
        self.autosave_forget_all();
        self.active = 0;
        self.reval_gen += 1;
        self.expanded.clear();
        if let Some(ws) = &self.ws {
            for r in &ws.index.root.items {
                if let rigel_workspace::IndexItem::Folder(f) = r {
                    self.expanded.insert(f.path.clone());
                }
            }
        }
        self.ws_entered(&root, cx);
        self.rebuild_rows(cx);
        self.sync_agent_activity_requests(cx);
        self.restore_session(session, window, cx);
        self.after_open_new_collection(&root, window, cx);
        self.revalidate_with(true, cx);
        self.sync_conns(false, cx);
        cx.notify();
    }

    /// Re-stat the collection in the background and apply what changed.
    pub fn revalidate(&mut self, cx: &mut Context<Self>) {
        self.revalidate_with(false, cx)
    }

    /// [`Self::revalidate`]; with `migrate`, first turn earlier `*.ws.toml`
    /// connections into ordinary saved items (once per open).
    fn revalidate_with(&mut self, migrate: bool, cx: &mut Context<Self>) {
        // The other top-level folders re-scan too (each off the UI thread).
        self.ws_refresh_members(cx);
        if !self.has_folder() {
            // A project without top-level folders: nothing to re-scan here.
            return;
        }
        let Some(ws) = &self.ws else { return };
        let (root, index) = (ws.root.clone(), ws.index.clone());
        let cache_dir = self.cache_dir.clone();
        self.reval_gen += 1;
        let gen_ = self.reval_gen;
        // "Refreshing" shows only when the re-scan is slow.
        self.reval_running = Some(gen_);
        cx.spawn(async move |this, cx| {
            let _ = runtime()
                .spawn(async { tokio::time::sleep(crate::open_ui::REVAL_SHOW_AFTER).await })
                .await;
            this.update(cx, |this, cx| {
                if this.reval_running == Some(gen_) && !this.reval_shown {
                    this.reval_shown = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        let job = runtime().spawn_blocking(move || {
            if migrate {
                let _ = rigel_model::fs::migrate_legacy_realtime(&root);
            }
            let res = index.revalidate(&root);
            let res = res.map(|(new, mut delta)| {
                // A file that fails to parse still exists: not a deletion.
                delta.removed = confirmed_removed(&root, std::mem::take(&mut delta.removed));
                (new, delta)
            });
            if let Ok((new, delta)) = &res
                && !delta.is_empty()
            {
                let _ = new.save(&cache_dir);
            }
            // The flat sidebar index is rebuilt here, off the UI thread.
            let res = res.map(|(new, delta)| {
                let tree = (!delta.is_empty())
                    .then(|| Arc::new(crate::sidebar_index::TreeIndex::build(&new)));
                (new, delta, tree)
            });
            (root, res)
        });
        cx.spawn(async move |this, cx| {
            let done = job.await;
            this.update(cx, |this, cx| {
                if this.reval_gen != gen_ {
                    return; // superseded by a newer revalidate or a new open
                }
                this.reval_running = None;
                if this.reval_shown {
                    this.reval_shown = false;
                    cx.notify();
                }
                let Ok((root, res)) = done else { return };
                if let (Some(ws), Ok((new, delta, Some(tree)))) = (&mut this.ws, res)
                    && ws.root == root
                    && !delta.is_empty()
                {
                    ws.index = Arc::new(new);
                    ws.tree = tree;
                    let index = ws.index.clone();
                    let changed: Vec<String> =
                        delta.changed.iter().map(|r| r.path.clone()).collect();
                    let removed: Vec<String> = delta.removed;
                    this.rebuild_rows(cx);
                    this.sync_agent_activity_requests(cx);
                    this.folder_files_changed(&root, &changed, &removed, cx);
                    this.sync_tab_titles(&root, &index);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Request files of the top-level folder `root` changed on disk (`changed`) or went
    /// away (`removed`): reload clean tabs, ask about edited ones, refresh tab titles.
    pub(crate) fn folder_files_changed(
        &mut self,
        root: &Path,
        changed: &[String],
        removed: &[String],
        cx: &mut Context<Self>,
    ) {
        // Files changed outside the app: reload clean tabs, ask about edited ones.
        self.disk_changed(root, changed, cx);
        for path in removed {
            // Keep the tab (it may hold edits); it becomes a scratch.
            for t in self
                .tabs
                .iter_mut()
                .filter(|t| t.src.as_ref() == Some(path) && t.folder.as_deref() == Some(root))
            {
                t.src = None;
                t.folder = None;
                t.dirty = true;
            }
            // Nothing remembered about a file that is gone.
            self.disk_forget_file(root, path);
        }
    }

    /// Refresh titles and methods of the clean tabs of `root` from its `index`.
    pub(crate) fn sync_tab_titles(&mut self, root: &Path, index: &WorkspaceIndex) {
        // By path: a linear scan per tab is 50 tabs x 50k requests.
        let reqs: HashMap<&str, &rigel_workspace::IndexRequest> = index
            .requests()
            .into_iter()
            .map(|r| (r.path.as_str(), r))
            .collect();
        for t in self
            .tabs
            .iter_mut()
            .filter(|t| t.folder.as_deref() == Some(root))
        {
            if let Some(src) = &t.src
                && let Some(r) = reqs.get(src.as_str())
                && !t.dirty
            {
                t.title = r.name.clone();
                t.method = crate::proto_tab::badge_case(&r.method);
            }
        }
    }

    /// Shared OAuth token cache.
    pub fn tokens_handle(&self) -> Arc<TokenCache> {
        self.tokens.clone()
    }

    /// Persist settings (zoom, split, recents).
    pub fn save_settings(&self) {
        if self.ephemeral {
            return;
        }
        self.settings.save(&crate::model::settings_path());
    }

    // ---- environments & variables ---------------------------------------------

    /// Variable scopes for sending: run values over the active environment with its
    /// personal `.local/` values on top (ADR 0030).
    pub fn scopes(&self) -> VariableScopes {
        let mut v = VariableScopes::default();
        if let Some(ws) = &self.ws {
            if let Some(env) = ws.active_env.and_then(|i| ws.envs.get(i)) {
                for var in env.variables.iter().filter(|x| x.enabled) {
                    v.environment.insert(var.key.clone(), var.value.clone());
                }
                for var in ws.overlays.get(&env.name).into_iter().flatten() {
                    if var.enabled {
                        v.environment.insert(var.key.clone(), var.value.clone());
                    } else {
                        v.environment.shift_remove(&var.key);
                    }
                }
            }
            for var in ws.run.iter().filter(|x| x.enabled) {
                v.local.insert(var.key.clone(), var.value.clone());
            }
        }
        v
    }

    /// The environment to select when a collection opens: the one saved in its project
    /// (this session's choice first), else `local`, else the first that is not production.
    /// One is always selected when there is any (ADR 0030).
    fn initial_env(
        &self,
        project: &rigel_model::project::ProjectContext,
        envs: &[Environment],
    ) -> Option<usize> {
        let chosen = self
            .project_envs
            .get(&project.project_root)
            .map(String::as_str)
            .or(project.selected_environment());
        crate::panels::env::grid::pick_selected(envs, chosen)
    }

    /// Select an environment. The choice switches every collection of the project and is
    /// saved in `rigel-project.toml` only when it changes (picking the one already shown
    /// writes nothing, so git stays clean); it cannot be cleared while there is an environment.
    pub fn set_env(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        let mut save = None;
        if let Some(ws) = &mut self.ws {
            if ix.is_none() && !ws.envs.is_empty() {
                self.env_open = false;
                cx.notify();
                return;
            }
            let name_at = |i: Option<usize>| i.and_then(|i| ws.envs.get(i)).map(|e| e.name.clone());
            let before = name_at(ws.active_env);
            let picked = name_at(ix);
            ws.active_env = ix;
            if let Some(name) = picked {
                self.project_envs
                    .insert(ws.project.project_root.clone(), name.clone());
                if before.as_deref() != Some(name.as_str()) {
                    ws.project.meta.environment = Some(name.clone());
                    save = Some((ws.project.project_root.clone(), name));
                }
            }
        }
        if let Some((root, name)) = save {
            runtime().spawn_blocking(move || {
                let _ = rigel_model::project::set_selected_environment(&root, Some(&name));
            });
        }
        self.env_open = false;
        self.follow_env(cx);
        // Every connection is tested again in the new environment.
        self.sync_conns(true, cx);
        cx.notify();
    }

    // ---- rows ------------------------------------------------------------------

    /// Rebuild visible sidebar rows from the flat index, the expansion state
    /// and the current filter result. Cheap (no tree walk, no string copies),
    /// so expanding a folder or applying a filter result never stalls.
    pub fn rebuild_rows(&mut self, cx: &App) {
        self.rebuild_live_rows(cx);
        // Workspace view: the other collections' rows around these.
        self.ws_rebuild_items(cx);
    }

    fn rebuild_live_rows(&mut self, cx: &App) {
        let Some(ws) = &self.ws else {
            self.rows.clear();
            return;
        };
        let tree = ws.tree.clone();
        let q = crate::sidebar_index::normalize_query(&self.filter.read(cx).value());
        if q.is_empty() {
            self.rows = tree.rows(&self.expanded, None);
            return;
        }
        // The result belongs to this tree and query: use it. Otherwise (the
        // tree was just replaced, or a result is still on its way) filter now.
        let current = self
            .filtering
            .matches
            .as_ref()
            .filter(|(t, _)| Arc::ptr_eq(t, &tree) && self.filtering.query == q)
            .map(|(_, m)| m.clone());
        let m = match current {
            Some(m) => m,
            None => {
                let m = Arc::new(tree.filter(&q, None));
                self.filtering.matches = Some((tree.clone(), m.clone()));
                self.filtering.query = q;
                m
            }
        };
        self.rows = tree.rows(&self.expanded, Some(&m));
    }

    /// The filter text changed: filter the flat index (narrowing the last
    /// result when the query only grew), off the UI thread for large trees.
    /// Only the newest query's result is applied.
    pub fn filter_changed(&mut self, cx: &mut Context<Self>) {
        // Workspace view: the other collections are filtered too.
        self.ws_filter_changed(cx);
        self.filtering.generation += 1;
        let generation = self.filtering.generation;
        let Some(tree) = self.ws.as_ref().map(|w| w.tree.clone()) else {
            return;
        };
        let q = crate::sidebar_index::normalize_query(&self.filter.read(cx).value());
        if q.is_empty() {
            self.filtering.task = None;
            self.filtering.matches = None;
            self.filtering.query.clear();
            self.rebuild_rows(cx);
            cx.notify();
            return;
        }
        let base = self
            .filtering
            .matches
            .as_ref()
            .filter(|(t, _)| {
                Arc::ptr_eq(t, &tree)
                    && !self.filtering.query.is_empty()
                    && q.starts_with(self.filtering.query.as_str())
            })
            .map(|(_, m)| m.clone());
        if tree.len() <= SYNC_FILTER_NODES {
            let m = tree.filter(&q, base.as_deref().map(|m| m.ids.as_slice()));
            self.apply_filter(generation, q, tree, m, cx);
            return;
        }
        let job = cx.background_executor().spawn(async move {
            let m = tree.filter(&q, base.as_deref().map(|m| m.ids.as_slice()));
            (q, tree, m)
        });
        self.filtering.task = Some(cx.spawn(async move |this, cx| {
            let (q, tree, m) = job.await;
            this.update(cx, |this, cx| this.apply_filter(generation, q, tree, m, cx))
                .ok();
        }));
    }

    fn apply_filter(
        &mut self,
        generation: u64,
        q: String,
        tree: Arc<crate::sidebar_index::TreeIndex>,
        m: crate::sidebar_index::Matches,
        cx: &mut Context<Self>,
    ) {
        if generation != self.filtering.generation {
            return; // a newer query is on its way
        }
        self.filtering.task = None;
        self.filtering.query = q;
        self.filtering.matches = Some((tree, Arc::new(m)));
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// True while a filter result is still being computed.
    pub fn filter_pending(&self) -> bool {
        self.filtering.task.is_some()
    }

    /// In the background a focused text field would keep blinking its cursor,
    /// and every blink redraws the window: park the focus until the window is
    /// active again, so an idle background window does no work.
    pub fn window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_window_active() {
            self.revalidate(cx); // Pick up files an agent or editor wrote while we were away.
            if let Some(h) = self.parked_focus.take()
                && window.focused(cx).is_none()
            {
                window.focus(&h);
            }
        } else {
            self.autosave_on_deactivate(cx);
            if let Some(h) = window.focused(cx) {
                self.parked_focus = Some(h);
                window.blur();
            }
        }
    }

    // ---- tabs ----------------------------------------------------------------

    fn push_tab(&mut self, src: Option<String>, req: Request, dirty: bool) -> usize {
        // A request file belongs to the current top-level folder.
        let folder = src
            .as_ref()
            .and_then(|_| self.ws.as_ref().map(|w| w.root.clone()));
        let t = Tab {
            id: self.next_id,
            src,
            folder,
            title: if req.name.is_empty() {
                "Untitled".into()
            } else {
                req.name.clone()
            },
            method: crate::proto_tab::tab_badge(&req),
            pinned: false,
            dirty,
            pending: Some(req),
            live: None,
            resp_ref: None,
        };
        self.next_id += 1;
        self.tabs.push(t);
        self.tabs.len() - 1
    }

    pub(crate) fn push_tab_pub(&mut self, src: Option<String>, req: Request, dirty: bool) -> usize {
        self.push_tab(src, req, dirty)
    }

    /// The tab of request `src` of the top-level folder at `root`, if open.
    pub fn find_tab(&self, root: &Path, src: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| t.src.as_deref() == Some(src) && t.folder.as_deref() == Some(root))
    }

    /// The tab of request `src` of the current top-level folder, if open.
    pub fn find_tab_here(&self, src: &str) -> Option<usize> {
        let root = self.ws.as_ref()?.root.as_path();
        self.find_tab(root, src)
    }

    /// Open (or focus) the tab for request `path` of the current top-level folder.
    pub fn open_request(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.find_tab_here(path) {
            self.activate(ix, window, cx);
            return;
        }
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        match rigel_workspace::load_request(&root.join(path)) {
            Ok(req) => {
                let ix = self.push_tab(Some(path.to_owned()), req, false);
                self.activate(ix, window, cx);
            }
            Err(e) => self.toast(format!("Cannot open {path}: {e}"), cx),
        }
    }

    /// URL for a new request: `{{base_url}}/` when some scope defines `base_url`, else
    /// empty, so a fresh request in an empty collection is not born "unresolved".
    pub fn default_url(&self) -> String {
        if self.scopes().resolve("base_url").is_some() {
            "{{base_url}}/".into()
        } else {
            String::new()
        }
    }

    /// Open a new scratch request tab.
    pub fn new_scratch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let req = Request::new("Untitled", "GET", self.default_url());
        let ix = self.push_tab(None, req, true);
        self.activate(ix, window, cx);
        self.url_input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Always append a fresh tab (used by the benchmark).
    pub fn open_new_tab(&mut self, req: Request) {
        self.push_tab(None, req, false);
    }

    /// Make tab `ix` active, materializing it if needed.
    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() && ix != self.active {
            let left = self.tabs.get(self.active).map(|t| t.id);
            if let Some(id) = left {
                self.autosave_on_leave(id, cx);
            }
        }
        self.activate_now(ix, window, cx);
    }

    /// [`Self::activate`] without the autosave-on-leave hook (the tab left is gone).
    fn activate_now(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = ix;
        self.method_open = false;
        self.menu = None;
        // The current top-level folder follows the active tab (instant, ADR 0035).
        if let Some(f) = self.tabs[ix].folder.clone() {
            self.switch_folder(&f, cx);
        }
        self.ensure_live(ix, window, cx);
        if let Some(live) = &self.tabs[ix].live {
            // Each tab owns its URL input: switching never calls `set_value`.
            self.url_input = live.url.clone();
            if let Some(pr) = &live.proto {
                // Lists read from disk (database connections) may have changed meanwhile.
                let view = pr.view.clone();
                view.refresh_lists(cx);
            }
        }
        self.reveal_tab = true;
        self.save_session(cx);
        cx.notify();
    }

    /// Materialize tab `ix`: parse (already parsed here), create the draft and
    /// response entities, restore the cached response.
    pub(crate) fn ensure_live(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[ix].live.is_some() {
            return;
        }
        let root = self.tabs[ix]
            .folder
            .clone()
            .or_else(|| self.ws.as_ref().map(|w| w.root.clone()));
        let t = &mut self.tabs[ix];
        let from_draft = t.pending.is_some() && t.dirty;
        let req = match t.pending.take() {
            Some(r) => r,
            None => match (&t.src, &root) {
                (Some(src), Some(root)) => rigel_workspace::load_request(&root.join(src))
                    .unwrap_or_else(|_| Request::new(t.title.clone(), t.method.clone(), "")),
                _ => Request::new("Untitled", "GET", ""),
            },
        };
        let id = t.id;
        let dirty = t.dirty;
        if let (Some(src), Some(root)) = (t.src.clone(), root)
            // Read from disk now: that is the baseline. A restored draft keeps an
            // earlier one when there is one.
            && (!from_draft || !self.disk.seen_has(&root.join(&src)))
        {
            self.note_disk(&root, &src);
        }
        let hosted = crate::panels::protocols::tab::ProtoView::hosts(req.kind);
        let proto_req = hosted.then(|| req.clone());
        let draft = cx.new(|_| Draft::new(req, dirty));
        let resp = cx.new(|_| ResponseView::new());
        let resp_sub = cx.subscribe_in(
            &resp,
            window,
            move |this: &mut Self, _, ev: &crate::panels::response::setvar::SetVarEvent, _, cx| {
                this.on_set_variable(id, ev, cx);
            },
        );
        let text = draft.read(cx).url_text();
        let (url, url_sub) = self.make_url_input(id, text, window, cx);
        let sub = cx.subscribe_in(
            &draft,
            window,
            move |this: &mut Self, draft, ev: &DraftEvent, window, cx| {
                let Some(pos) = this.tabs.iter().position(|t| t.id == id) else {
                    return;
                };
                match ev {
                    DraftEvent::Edited
                        if this.tabs[pos]
                            .live
                            .as_ref()
                            .is_some_and(|l| l.proto.is_some()) =>
                    {
                        this.proto_refresh(id, cx);
                    }
                    DraftEvent::Edited => {
                        let d = draft.read(cx);
                        let t = &mut this.tabs[pos];
                        t.dirty = d.dirty;
                        t.method = crate::proto_tab::tab_badge(&d.request);
                        let id = t.id;
                        this.schedule_session_save(cx);
                        this.autosave_after_edit(id, cx);
                        cx.notify();
                    }
                    DraftEvent::UrlChanged => {
                        let text = draft.read(cx).url_text();
                        this.refresh_url_input(pos, text, window, cx);
                    }
                    _ => {}
                }
            },
        );
        let proto = proto_req.map(|r| self.make_proto(id, &r, dirty, window, cx));
        let manual = (draft.read(cx).request.kind == rigel_model::RequestKind::Manual).then(|| {
            let project = self.ws.as_ref().map(|w| w.project.project_root.clone());
            crate::panels::manual::ManualEditor::new(draft.clone(), project, window, cx)
        });
        let t = &mut self.tabs[ix];
        let resp_ref = t.resp_ref.clone();
        t.live = Some(Live {
            draft,
            panels: PANELS.iter().map(|_| None).collect(),
            proto,
            manual,
            panel_ix: 0,
            resp: resp.clone(),
            inflight: Inflight::default(),
            url,
            _url_sub: url_sub,
            _subs: vec![sub, resp_sub],
        });
        if let Some(r) = resp_ref {
            self.restore_response(r, resp, cx);
        }
    }

    /// A URL input for tab `id`, created with its text as the default value
    /// (no `set_value`: that would start the caret blink loop).
    fn make_url_input(
        &mut self,
        id: u64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Enter URL, e.g. {{base_url}}/users")
                .default_value(text)
        });
        crate::widgets::var_complete::attach_input(&input, window, cx);
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    if let Some(live) = this
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .and_then(|t| t.live.as_ref())
                    {
                        live.draft.update(cx, |d, cx| d.set_url_text(&text, cx));
                    }
                }
                InputEvent::PressEnter { .. }
                    if this.tabs.get(this.active).map(|t| t.id) == Some(id) =>
                {
                    this.send(window, cx)
                }
                _ => {}
            },
        );
        (input, sub)
    }

    /// The draft's URL changed from a panel: update tab `pos`'s URL bar. An
    /// unfocused input is replaced rather than `set_value`d.
    fn refresh_url_input(
        &mut self,
        pos: usize,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.tabs.get(pos) else { return };
        let id = t.id;
        let Some(live) = &t.live else { return };
        if live.url.read(cx).value().as_ref() == text.as_str() {
            return;
        }
        if live.url.read(cx).focus_handle(cx).is_focused(window) {
            live.url.update(cx, |s, cx| s.set_value(text, window, cx));
            return;
        }
        let (input, sub) = self.make_url_input(id, text, window, cx);
        if let Some(live) = self.tabs[pos].live.as_mut() {
            live.url = input.clone();
            live._url_sub = sub;
        }
        if pos == self.active {
            self.url_input = input;
        }
        cx.notify();
    }

    /// Map the cached response for a restored tab (body is memory-mapped; the
    /// highlighted document is built off the UI thread).
    fn restore_response(
        &mut self,
        r: ResponseRef,
        view: Entity<ResponseView>,
        cx: &mut Context<Self>,
    ) {
        let cache = self.cache.clone();
        let job = runtime().spawn_blocking(move || {
            let c = cache.get(&r)?;
            let meta = c.meta().clone();
            // The cached body stays mapped; the view indexes it when shown.
            Some((meta, exec::Body::shared(Arc::new(CachedBody(c)))))
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Some((meta, body))) = job.await {
                view.update(cx, |v, cx| {
                    if matches!(v.state(), RespState::Idle) {
                        v.set_state(
                            RespState::Done(Arc::new(Resp {
                                status: meta.status,
                                status_text: status_text(meta.status),
                                size: meta.size,
                                time_ms: meta.elapsed_us / 1000,
                                ready_doc: Default::default(),
                                headers: meta.headers,
                                body,
                                tests: vec![],
                                console: vec![],
                                visualizer: None,
                                timeline: None,
                                vars: None,
                                sent: None,
                            })),
                            cx,
                        );
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Close a tab (asks first when it has unsaved edits).
    pub fn close_tab(
        &mut self,
        ix: usize,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.tabs.get(ix) else { return };
        if t.dirty && !force {
            self.confirm = Some(Confirm::CloseDirty {
                id: t.id,
                label: t.title.clone(),
            });
            cx.notify();
            return;
        }
        if let Some(live) = self.tabs[ix].live.as_mut()
            && let Some(c) = live.inflight.cancel()
        {
            c.cancel();
        }
        self.close_proto(ix, cx);
        let gone = self.tabs.remove(ix);
        if let (Some(root), Some(src)) = (&gone.folder, &gone.src) {
            self.disk_forget_file(root, src);
        }
        self.autosave_forget(gone.id);
        self.disk_forget(gone.id);
        if self.tabs.is_empty() {
            self.active = 0;
            self.save_session(cx);
            cx.notify();
        } else {
            let next = if self.active > ix || self.active >= self.tabs.len() {
                self.active.saturating_sub(1).min(self.tabs.len() - 1)
            } else {
                self.active
            };
            self.activate_now(next, window, cx);
        }
    }

    /// Pin or unpin a tab; pinned tabs gather at the left.
    pub fn toggle_pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let id_active = self.tabs[self.active.min(self.tabs.len() - 1)].id;
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let boundary = pin_boundary(&pinned);
        if self.tabs[ix].pinned {
            self.tabs[ix].pinned = false;
            let to = boundary - 1;
            move_item(&mut self.tabs, ix, to);
        } else {
            self.tabs[ix].pinned = true;
            move_item(&mut self.tabs, ix, boundary);
        }
        if let Some(p) = self.tabs.iter().position(|t| t.id == id_active) {
            self.active = p;
        }
        self.save_session(cx);
        cx.notify();
    }

    /// Drag-reorder: move tab `id` to the slot of tab `onto` (same pin group).
    pub fn reorder_tab(&mut self, id: u64, onto: u64, cx: &mut Context<Self>) {
        let (Some(from), Some(to)) = (
            self.tabs.iter().position(|t| t.id == id),
            self.tabs.iter().position(|t| t.id == onto),
        ) else {
            return;
        };
        if self.tabs[from].pinned != self.tabs[to].pinned {
            return;
        }
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        move_item(&mut self.tabs, from, to);
        if let Some(a) = active_id
            && let Some(p) = self.tabs.iter().position(|t| t.id == a)
        {
            self.active = p;
        }
        self.save_session(cx);
        cx.notify();
    }

    /// The live state of the active tab.
    pub fn active_live(&self) -> Option<&Live> {
        self.tabs.get(self.active).and_then(|t| t.live.as_ref())
    }

    /// Switch the request-section panel of the active tab.
    pub fn set_panel(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.tabs.get_mut(self.active).and_then(|t| t.live.as_mut()) else {
            return;
        };
        if ix >= PANELS.len() {
            return;
        }
        live.panel_ix = ix;
        self.ensure_panel(window, cx);
        cx.notify();
    }

    /// Build the active panel entity of the active tab if it does not exist.
    pub fn ensure_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.ws.as_ref().map(|w| w.root.clone());
        let project = self.ws.as_ref().map(|w| w.project.project_root.clone());
        let src = self.tabs.get(self.active).and_then(|t| t.src.clone());
        let Some(live) = self.tabs.get_mut(self.active).and_then(|t| t.live.as_mut()) else {
            return;
        };
        let ix = live.panel_ix;
        if live.panels[ix].is_none() {
            let ctx = PanelCtx {
                draft: live.draft.clone(),
                root,
                project,
                src,
            };
            live.panels[ix] = Some((PANELS[ix].build)(&ctx, window, cx));
        }
    }

    // ---- send / save -----------------------------------------------------------

    /// Send the active tab's request.
    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(self.active).is_some() {
            self.ensure_live(self.active, window, cx);
        }
        if self.proto_primary(cx) {
            return;
        }
        if self.active_live().is_some_and(|l| l.manual.is_some()) {
            self.toast("A manual step is done by a person when a protocol runs", cx);
            return;
        }
        if self.env_gate_send(cx) {
            return;
        }
        let ix = self.active;
        if self.tabs.get(ix).is_none() {
            return;
        }
        self.ensure_live(ix, window, cx);
        if self.block_unset_vars(cx) {
            return;
        }
        if self.env_gate_missing(cx) {
            return;
        }
        if let Some(r) = self.active_live().map(|l| l.draft.read(cx).request.clone())
            && self.defer_send_for_capture(&r, window, cx)
        {
            return;
        }
        // Shared with Preview (`panels/preview/env.rs`): same variables, seed and key.
        let env = match self.send_env(ix, false, cx) {
            Ok(e) => e,
            Err(e) => {
                self.toast(format!("Policy error, request not sent: {e}"), cx);
                return;
            }
        };
        let policy_guard = env.policy;
        let before = self.scopes();
        let tab = &mut self.tabs[ix];
        let id = tab.id;
        let Some(live) = tab.live.as_mut() else {
            return;
        };
        if live.inflight.is_active() {
            return;
        }
        let req = live.draft.read(cx).request.clone();
        let sent = req.clone();
        let view = live.resp.clone();
        view.update(cx, |v, cx| v.set_state(RespState::Loading, cx));
        let console = self.tools.console.clone();
        console.update(cx, |c, cx| c.log_request(&req.method, &req.url, cx));
        let (handle, cancel) = exec::spawn(env.make, req, true);
        let progress = cancel.progress();
        view.update(cx, |v, cx| v.set_progress(progress, cx));
        crate::panels::preview::env::seeds::rotate(id);
        let gen_ = live.inflight.begin(cancel);
        cx.spawn(async move |this, cx| {
            let res = match handle.await {
                Ok(r) => r,
                Err(e) => Err(exec::Failed::from(e.to_string())),
            };
            this.update(cx, |this, cx| {
                // A completion from a cancelled or superseded send is dropped.
                let current = this
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == id)
                    .and_then(|t| t.live.as_mut())
                    .is_some_and(|l| l.inflight.finish(gen_));
                if !current {
                    return;
                }
                // A send that failed keeps what its scripts printed (the Output panel).
                let (state, failed_output) = match res {
                    Ok(r) => (RespState::Done(Arc::new(r)), Vec::new()),
                    Err(f) => (RespState::Error(f.message), f.console),
                };
                if let RespState::Done(r) = &state {
                    this.cache_response(id, r.clone(), cx);
                    if let Some(after) = &r.vars {
                        let from = crate::panels::env::scope::RunFrom::Step {
                            step: None,
                            request: sent.name.clone(),
                        };
                        let sets = crate::panels::extract::sets_from(&sent.extract, after);
                        if !sets.is_empty() {
                            let note = this.apply_var_sets(&sets, from.clone(), cx);
                            if !note.is_empty() {
                                this.toast(note, cx);
                            }
                        }
                        // Values the scripts set (a login saving its token) carry to the
                        // next request, as in the runner; quietly, like Postman.
                        let scripted = crate::panels::extract::script_sets(&before, after);
                        let _ = this.apply_var_sets(&scripted, from, cx);
                    }
                }
                if let Some(g) = &policy_guard {
                    this.after_policy_send(g, cx);
                }
                // The Console gets the script lines; `after_send` logs the error itself.
                let printed: Vec<_> = failed_output
                    .iter()
                    .filter(|l| l.source.is_some())
                    .cloned()
                    .collect();
                if !printed.is_empty() {
                    this.tools
                        .console
                        .update(cx, |c, cx| c.append_script_lines(&printed, cx));
                }
                this.after_send(sent, &state, cx);
                if let Some(live) = this
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == id)
                    .and_then(|t| t.live.as_mut())
                {
                    live.resp.update(cx, |v, cx| {
                        v.set_state(state, cx);
                        v.set_failed_output(failed_output, cx);
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Refuse to send the active HTTP request when one of its `{{variables}}`
    /// is not set and nothing (a pre-request script, a scope, a dynamic
    /// variable, an expression default) can set it. The response pane shows
    /// why. `true` when the send was refused.
    fn block_unset_vars(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(live) = self.active_live() else {
            return false;
        };
        let draft = live.draft.clone();
        let view = live.resp.clone();
        let scopes = self.scopes();
        let left = {
            let req = &draft.read(cx).request;
            // Fast path, no file reads: everything already resolves.
            let quick = crate::send_gate::unset_vars(req, &Auth::None, false, &scopes);
            if quick.is_empty() && !req.auth.is_inherit() {
                return false;
            }
            let src = self.tabs.get(self.active).and_then(|t| t.src.clone());
            let root = base_dir_for(self.root(), &self.cache_dir);
            let ctx = exec::read_context(&root, src.as_deref());
            let scripted = crate::send_gate::has_pre_request(req, &ctx.collection);
            crate::send_gate::unset_vars(req, &ctx.auth, scripted, &scopes)
        };
        let Some(msg) = crate::panels::protocols::model::unresolved_error(&left) else {
            return false;
        };
        view.update(cx, |v, cx| v.set_state(RespState::Error(msg), cx));
        cx.notify();
        true
    }

    /// Cancel the active tab's in-flight request.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.proto_stop(cx) {
            return;
        }
        if let Some(live) = self.tabs.get_mut(self.active).and_then(|t| t.live.as_mut())
            && let Some(c) = live.inflight.cancel()
        {
            c.cancel();
            // The aborted send's completion is now stale; show the outcome here.
            live.resp.update(cx, |v, cx| {
                v.set_state(RespState::Error("Cancelled".into()), cx)
            });
        }
        cx.notify();
    }

    /// Whether the active tab is sending.
    pub fn is_sending(&self) -> bool {
        self.active_live().is_some_and(|l| l.inflight.is_active())
    }

    fn cache_response(&mut self, id: u64, r: Arc<Resp>, cx: &mut Context<Self>) {
        let cache = self.cache.clone();
        let job = runtime().spawn_blocking(move || {
            let meta = ResponseMeta {
                status: r.status,
                headers: r.headers.clone(),
                elapsed_us: r.time_ms * 1000,
                size: r.size,
            };
            cache.put(&meta, &r.body).ok()
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(rr)) = job.await {
                this.update(cx, |this, cx| {
                    if let Some(t) = this.tabs.iter_mut().find(|t| t.id == id) {
                        t.resp_ref = Some(rr);
                    }
                    this.save_session(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Save the active request to its file.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_scratch() {
            // Scratch requests are saved into a collection (see `scratch.rs`).
            self.save_scratch(window, cx);
            return;
        }
        let ix = self.active;
        if ix >= self.tabs.len() {
            return;
        }
        match self.save_tab(ix, cx) {
            Ok(()) => {
                self.toast("Saved", cx);
                self.revalidate(cx);
                self.save_session(cx);
            }
            Err(e) => self.toast(format!("Save failed: {e}"), cx),
        }
    }

    /// Write tab `ix` to its file (a scratch tab gets a new file at the root).
    pub(crate) fn save_tab(&mut self, ix: usize, cx: &mut Context<Self>) -> Result<(), String> {
        if self.ws.is_none() {
            return Err("Open a project first".into());
        }
        self.disk_check_before_write(ix, cx)?;
        let root = match self.tabs.get(ix).and_then(|t| t.folder.clone()) {
            Some(r) => r,
            // A new file goes into the current folder (the first one is made if needed).
            None => self.ensure_folder(cx)?,
        };
        let tab = self.tabs.get(ix).ok_or("no such tab")?;
        let req = match (&tab.live, &tab.pending) {
            (Some(l), _) => match &l.proto {
                Some(pr) => pr.view.to_request(&l.draft.read(cx).request, cx),
                None => l.draft.read(cx).request.clone(),
            },
            (None, Some(p)) => p.clone(),
            _ => return Ok(()),
        };
        if let Some(why) = crate::panels::protocols::bind::plaintext_secret_refusal(&req) {
            return Err(why);
        }
        let mut req = req;
        let path = match &tab.src {
            Some(p) => {
                // The sidebar order may have changed since the tab was opened.
                ops::keep_disk_seq(&root, p, &mut req);
                p.clone()
            }
            None => ops::new_request(&root, "", &req.name, 1, "")?,
        };
        rigel_model::fs::save_request(&root.join(&path), &req).map_err(|e| e.to_string())?;
        self.note_disk(&root, &path);
        self.tabs[ix].folder = Some(root);
        let id = self.tabs[ix].id;
        self.autosave_failed.remove(&id);
        self.autosave_edited.remove(&id);
        self.mark_saved(ix, path.clone(), &req.name, cx);
        self.proto_saved(ix, &req, cx);
        Ok(())
    }

    fn mark_saved(&mut self, ix: usize, path: String, name: &str, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[ix];
        tab.src = Some(path);
        tab.dirty = false;
        tab.title = name.to_owned();
        tab.pending = None;
        if let Some(live) = &tab.live {
            live.draft.update(cx, |d, cx| {
                d.request.name = name.to_owned();
                d.dirty = false;
                cx.notify();
            });
        }
    }

    /// Tabs with unsaved changes (the title bar's Save all count).
    pub fn unsaved_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.dirty).count()
    }

    /// Save all (title bar, ⌥⌘S, File menu): every tab with unsaved changes, then says how
    /// many were saved. In the scratch space it asks where to save, like Save.
    pub fn save_everything(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_scratch() {
            self.save_scratch(window, cx);
            return;
        }
        let n = self.unsaved_count();
        if n == 0 {
            self.toast("Everything is saved", cx);
            return;
        }
        if self.save_all(cx) {
            self.toast(
                if n == 1 {
                    "Saved 1 request".to_owned()
                } else {
                    format!("Saved {n} requests")
                },
                cx,
            );
            self.revalidate(cx);
            self.save_session(cx);
        }
        cx.notify();
    }

    /// Save every tab with unsaved changes; stops at the first failure.
    fn save_all(&mut self, cx: &mut Context<Self>) -> bool {
        for ix in 0..self.tabs.len() {
            if self.tabs[ix].dirty
                && let Err(e) = self.save_tab(ix, cx)
            {
                self.toast(format!("Save failed: {e}"), cx);
                return false;
            }
        }
        true
    }

    /// Drop unsaved edits: scratch tabs close, file tabs reload from disk.
    fn discard_dirty(&mut self) {
        self.autosave_forget_all();
        self.tabs.retain(|t| !(t.dirty && t.src.is_none()));
        for t in self.tabs.iter_mut().filter(|t| t.dirty) {
            t.dirty = false;
            t.pending = None;
            t.live = None;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    /// Ask for "Save as": a `folder/name` path inside the collection.
    pub fn start_save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if self.ws.is_none() {
            self.toast("Open a project first", cx);
            return;
        }
        let folder = tab
            .src
            .as_deref()
            .and_then(|s| s.rsplit_once('/').map(|(f, _)| f))
            .unwrap_or("");
        let name = tab.live.as_ref().map_or_else(
            || tab.title.clone(),
            |l| l.draft.read(cx).request.name.clone(),
        );
        let text = if folder.is_empty() {
            name
        } else {
            format!("{folder}/{name}")
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("folder/name")
                .default_value(text)
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.confirm_accept(window, cx);
                }
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.confirm = Some(Confirm::SaveAs { input, _sub: sub });
        cx.notify();
    }

    /// Write the active tab to `folder/name` (new folders are created).
    pub fn save_as(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.ws.is_none() {
            return;
        }
        let root = match self.ensure_folder(cx) {
            Ok(r) => r,
            Err(e) => {
                self.toast(format!("Save failed: {e}"), cx);
                return;
            }
        };
        let ix = self.active;
        let Some((folders, name)) = crate::model::split_save_as(text) else {
            self.toast("Enter a name, e.g. users/Get user", cx);
            return;
        };
        let Some(tab) = self.tabs.get(ix) else { return };
        let mut req = match (&tab.live, &tab.pending) {
            (Some(l), _) => match &l.proto {
                Some(pr) => pr.view.to_request(&l.draft.read(cx).request, cx),
                None => l.draft.read(cx).request.clone(),
            },
            (None, Some(p)) => p.clone(),
            _ => return,
        };
        req.name = name.clone();
        let mut opened: Vec<String> = Vec::new();
        let res: Result<String, String> = (|| {
            let mut parent = String::new();
            for seg in &folders {
                let slug = rigel_model::fs::slugify(seg);
                let rel = if parent.is_empty() {
                    slug
                } else {
                    format!("{parent}/{slug}")
                };
                parent = if root.join(&rel).is_dir() {
                    rel
                } else {
                    ops::new_folder(&root, &parent, seg, 1)?
                };
                opened.push(parent.clone());
            }
            let path = ops::new_request(&root, &parent, &name, 1, "")?;
            rigel_model::fs::save_request(&root.join(&path), &req).map_err(|e| e.to_string())?;
            Ok(path)
        })();
        match res {
            Ok(path) => {
                self.note_disk(&root, &path);
                let id = self.tabs[ix].id;
                self.autosave_failed.remove(&id);
                self.autosave_edited.remove(&id);
                // The file the tab was on before (Save As of a saved request): once the
                // tab points at the new file, autosave must stop tracking the old one.
                let old = self.tabs[ix].folder.clone().zip(self.tabs[ix].src.clone());
                self.tabs[ix].folder = Some(root);
                self.mark_saved(ix, path, &name, cx);
                if let Some((old_root, old_src)) = old {
                    self.disk_forget_file(&old_root, &old_src);
                    // A conflict banner belongs to the old file, not the new one.
                    self.disk_forget(id);
                }
                self.proto_saved(ix, &req, cx);
                self.toast("Saved", cx);
                self.expanded.extend(opened);
                self.revalidate(cx);
                self.save_session(cx);
            }
            Err(e) => self.toast(format!("Save failed: {e}"), cx),
        }
    }

    /// Tabs with unsaved changes.
    pub fn dirty_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.dirty).count()
    }

    /// Quit (asks first when tabs have unsaved changes).
    pub fn request_quit(&mut self, cx: &mut Context<Self>) {
        if self.should_close(cx) {
            cx.quit();
        }
    }

    /// Window-close / quit gate: `true` when it is fine to go (the session is
    /// flushed); otherwise the unsaved-changes prompt is shown.
    pub fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        self.autosave_flush(cx);
        let count = self.dirty_count();
        if count > 0 && !self.ephemeral && !self.is_scratch() {
            self.confirm = Some(Confirm::Unsaved {
                then: AfterUnsaved::Quit,
                count,
            });
            cx.notify();
            return false;
        }
        self.flush_session(cx);
        // Closing the window drops the app before any quit hook: write the settings now.
        self.save_settings();
        true
    }

    /// The unsaved-changes prompt was answered (`save`: Save all, else Discard).
    pub fn resolve_unsaved(
        &mut self,
        save: bool,
        then: AfterUnsaved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if save {
            if !self.save_all(cx) {
                return;
            }
        } else {
            self.discard_dirty();
        }
        match then {
            AfterUnsaved::Quit => {
                self.flush_session(cx);
                self.save_settings();
                cx.quit();
            }
            AfterUnsaved::Open(root) => self.open_workspace_now(root, window, cx),
            AfterUnsaved::Close => self.close_project_now(window, cx),
        }
    }

    /// A request or folder of the current top-level folder moved: keep its open tabs
    /// attached to the new path.
    pub fn remap_tabs(&mut self, from: &str, to: &str) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let mut moved = Vec::new();
        for t in self
            .tabs
            .iter_mut()
            .filter(|t| t.folder.as_deref() == Some(root.as_path()))
        {
            if let Some(n) = t.src.as_deref().and_then(|s| remap_path(s, from, to)) {
                t.src = Some(n.clone());
                moved.push(n);
            }
        }
        // The move's own rewrite is the baseline, not an outside change.
        for n in moved {
            self.note_disk(&root, &n);
        }
    }

    /// A request or folder was renamed or moved on disk from `from` to `to`
    /// (the same path when only its name inside changed): open tabs and their
    /// drafts, expanded folders, the Load test form, saved load profiles and run
    /// configurations follow it (a folder takes everything under it along), the
    /// sidebar index re-reads it and the session is saved. Call
    /// [`revalidate`](Self::revalidate) afterwards. An error names references
    /// that could not be rewritten.
    pub fn follow_move(
        &mut self,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // A same-length rewrite in one timestamp tick would look unchanged.
        if let Some(ws) = &mut self.ws {
            Arc::make_mut(&mut ws.index).invalidate(&[to]);
        }
        self.note_disk_open_tabs(&[to.to_owned()]);
        if from == to {
            return Ok(());
        }
        self.remap_tabs(from, to);
        self.expanded = std::mem::take(&mut self.expanded)
            .into_iter()
            .map(|p| remap_path(&p, from, to).unwrap_or(p))
            .collect();
        self.tools.load.update(cx, |v, _| {
            for s in [&mut v.target, &mut v.setup] {
                if let Some(n) = remap_path(s, from, to) {
                    *s = n;
                }
            }
        });
        self.schedule_session_save(cx);
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return Ok(());
        };
        crate::ops::retarget_references(&root, from, to).map(|_| ())
    }

    // ---- session -------------------------------------------------------------

    /// Copy what must survive a restart (cheap, UI thread); `None` when there
    /// is nothing to persist.
    fn snapshot_session(&self, cx: &App) -> Option<(PathBuf, SessionState)> {
        if self.ephemeral {
            return None;
        }
        let ws = self.ws.as_ref()?;
        // The top-level folders the tabs belong to (a tab points into this list).
        let mut collections: Vec<PathBuf> = Vec::new();
        let tabs = self
            .tabs
            .iter()
            .map(|t| {
                let collection = match &t.folder {
                    Some(f) => match collections.iter().position(|c| c == f) {
                        Some(i) => i,
                        None => {
                            collections.push(f.clone());
                            collections.len() - 1
                        }
                    },
                    None => usize::MAX,
                };
                let draft = match &t.live {
                    Some(l) => {
                        let d = l.draft.read(cx);
                        match &l.proto {
                            Some(pr) => (t.dirty || t.src.is_none())
                                .then(|| pr.view.to_request(&d.request, cx)),
                            None => (d.dirty || t.src.is_none()).then(|| d.request.clone()),
                        }
                    }
                    None => t.pending.clone().filter(|_| t.dirty || t.src.is_none()),
                };
                TabState {
                    request_path: t.src.clone(),
                    collection,
                    file_hash: draft
                        .as_ref()
                        .and(t.folder.as_deref().zip(t.src.as_deref()))
                        .and_then(|(f, s)| self.disk.seen_hash(&f.join(s))),
                    draft,
                    scroll: (0.0, 0.0),
                    response: t.resp_ref.clone(),
                }
            })
            .collect();
        let state = SessionState {
            version: rigel_workspace::SESSION_VERSION,
            collections,
            tabs,
            active: (!self.tabs.is_empty()).then_some(self.active),
        };
        // One session per project: tabs of every top-level folder come back together.
        Some((
            session_file(&self.cache_dir, &ws.project.project_root),
            state,
        ))
    }

    /// Persist tabs and drafts (to app data, never into the collection): the
    /// snapshot is taken here, the debounced fsync'd write happens on a
    /// background thread.
    pub fn save_session(&self, cx: &App) {
        if let Some((path, state)) = self.snapshot_session(cx) {
            self.writer.submit(path, state);
        }
        self.save_ui_state(cx);
    }

    /// Snapshot and write synchronously (quit, window close, leaving a collection).
    pub fn flush_session(&self, cx: &App) {
        self.save_session(cx);
        self.writer.flush();
    }

    /// Write the session now and read it back: `true` only when every tab and
    /// draft on disk equals what is in memory, so leaving the collection loses
    /// nothing (drafts come back when it opens again). `false` for demo runs,
    /// which keep no session.
    pub(crate) fn drafts_parked(&self, cx: &App) -> bool {
        let Some((path, state)) = self.snapshot_session(cx) else {
            return false;
        };
        self.writer.submit(path.clone(), state.clone());
        self.writer.flush();
        rigel_workspace::load_session(&path) == state
    }

    /// Autosave after edits: at most one snapshot per 400 ms.
    pub(crate) fn schedule_session_save(&mut self, cx: &mut Context<Self>) {
        if self.session_timer || self.ephemeral {
            return;
        }
        self.session_timer = true;
        cx.spawn(async move |this, cx| {
            let _ = runtime()
                .spawn(async { tokio::time::sleep(std::time::Duration::from_millis(400)).await })
                .await;
            this.update(cx, |this, cx| {
                this.session_timer = false;
                this.save_session(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn restore_session(
        &mut self,
        s: SessionState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.ws else { return };
        let project = ws.project.project_root.clone();
        // Tabs of folders that left the project (moved, deleted) are dropped.
        let folder_of = |ts: &TabState| -> Option<Option<PathBuf>> {
            match &ts.request_path {
                None => Some(None),
                Some(_) => s
                    .collections
                    .get(ts.collection)
                    .filter(|c| c.starts_with(&project) && c.is_dir())
                    .map(|c| Some(c.clone())),
            }
        };
        let here = ws.root.clone();
        // Only the restored tabs' requests of the current folder (titles of the others
        // follow once their folder has loaded).
        let wanted: HashSet<&str> = s
            .tabs
            .iter()
            .filter(|t| s.collections.get(t.collection) == Some(&here))
            .filter_map(|t| t.request_path.as_deref())
            .collect();
        let reqs: HashMap<&str, &rigel_workspace::IndexRequest> = if wanted.is_empty() {
            HashMap::new()
        } else {
            ws.index
                .requests()
                .into_iter()
                .filter(|r| wanted.contains(r.path.as_str()))
                .map(|r| (r.path.as_str(), r))
                .collect()
        };
        for ts in &s.tabs {
            let Some(folder) = folder_of(ts) else {
                continue;
            };
            let ts = ts.clone();
            let (title, method) = match &ts.request_path {
                Some(p) => reqs
                    .get(p.as_str())
                    .filter(|_| folder.as_ref() == Some(&here))
                    .map(|r| (r.name.clone(), crate::proto_tab::badge_case(&r.method)))
                    .unwrap_or_else(|| (title_of_path(p), "GET".into())),
                None => ("Untitled".into(), "GET".into()),
            };
            let (title, method) = match &ts.draft {
                Some(d) => (d.name.clone(), crate::proto_tab::tab_badge(d)),
                None => (title, method),
            };
            let dirty = ts.draft.is_some();
            // The version the draft was based on: a change made while closed is a conflict.
            if let (true, Some(h), Some(f), Some(p)) = (
                dirty,
                ts.file_hash,
                folder.as_deref(),
                ts.request_path.as_deref(),
            ) {
                self.disk.set_seen(f.join(p), h);
            }
            let id = self.next_id;
            self.next_id += 1;
            self.tabs.push(Tab {
                id,
                src: ts.request_path,
                folder,
                title,
                method,
                pinned: false,
                dirty,
                pending: ts.draft,
                live: None,
                resp_ref: ts.response,
            });
        }
        if !self.tabs.is_empty() {
            let ix = s.active.unwrap_or(0).min(self.tabs.len() - 1);
            // Only the active tab is parsed.
            self.activate(ix, window, cx);
            self.restore_ui_state(window, cx);
        }
    }

    /// Reveal a path in Finder/Explorer.
    pub fn reveal(&self, rel: &str, cx: &mut Context<Self>) {
        if let Some(ws) = &self.ws {
            let mut p = ws.root.clone();
            for seg in rel.split('/').filter(|s| !s.is_empty()) {
                p.push(seg);
            }
            self.reveal_in_file_manager(p, cx);
        }
    }

    /// Show `p` in the platform file manager, off the UI thread; failures toast.
    pub(crate) fn reveal_in_file_manager(&self, p: PathBuf, cx: &mut Context<Self>) {
        let job = runtime().spawn_blocking(move || reveal_command(&p).status());
        cx.spawn(async move |this, cx| {
            let err = match job.await {
                Ok(Ok(s)) if s.success() => return,
                // `explorer` reports success as exit code 1.
                Ok(Ok(_)) if cfg!(windows) => return,
                Ok(Ok(s)) => format!("file manager exited with {s}"),
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            };
            this.update(cx, |this, cx| {
                this.toast(format!("Cannot reveal in file manager: {err}"), cx)
            })
            .ok();
        })
        .detach();
    }

    /// The collection root, if open.
    pub fn root(&self) -> Option<&Path> {
        self.ws.as_ref().map(|w| w.root.as_path())
    }
}

/// The command that shows `p` in the platform file manager (selected where
/// the platform supports it, else its containing folder).
fn reveal_command(p: &Path) -> std::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        c.arg("-R").arg(p);
        c
    }
    #[cfg(target_os = "windows")]
    {
        let mut c = std::process::Command::new("explorer");
        c.arg(format!("/select,{}", p.display()));
        c
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let dir = if p.is_dir() {
            p
        } else {
            p.parent().unwrap_or(p)
        };
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    }
}

/// Environments from `<root>/environments/*.toml`, sorted by name.
/// What the open job found.
enum Opened {
    /// A collection, loaded.
    Ready(Box<Loaded>),
    /// Not a collection: what a bounded search found inside it, and whether to ask "Make
    /// this a project?" (the folder is in no project and is not a folder of projects).
    NotACollection(rigel_workspace::FindResult, bool),
    /// A collection in no project.
    NotInProject,
    /// A folder inside this project (with no top-level folder in it): open the project.
    Project(PathBuf),
    /// Cannot open (the message says why).
    Failed(String),
}

/// Load the project of `root` off the UI thread: `root` is one of its top-level folders
/// (`folder`), else the project root of a project without any. The session, the trust
/// and the environments are the project's.
fn load_project(root: &Path, folder: bool, cache_dir: &Path, ephemeral: bool) -> Opened {
    // A collection lives in a project (ADR 0030); outside one, offer to create it.
    let Ok(project) = rigel_model::project::context_for(root) else {
        return Opened::NotInProject;
    };
    // The sidebar shows from the cached index first; the legacy migration (a walk of
    // the whole tree) runs in the first revalidation, which then picks up what it
    // converted.
    let index = if folder {
        match WorkspaceIndex::open(root, cache_dir) {
            Ok((i, _fresh)) => i,
            Err(e) => return Opened::Failed(e.to_string()),
        }
    } else {
        WorkspaceIndex::empty(root, "")
    };
    let tree = Arc::new(crate::sidebar_index::TreeIndex::build(&index));
    let session = rigel_workspace::load_session(&session_file(cache_dir, &project.project_root));
    let mut envs = load_envs(root);
    crate::panels::env::host::fill_workspace_secrets(root, &mut envs);
    let overlays = load_overlays(&project, &envs);
    let branch = rigel_vcs::Repo::open(root)
        .ok()
        .and_then(|r| r.current_branch());
    let trust = if ephemeral {
        crate::trust::WorkspaceTrust::session_trusted(&project.project_root)
    } else {
        crate::trust::WorkspaceTrust::open(&project.project_root)
    };
    Opened::Ready(Box::new(Loaded {
        idx: (Arc::new(index), tree),
        session,
        envs,
        branch,
        trust,
        project,
        overlays,
    }))
}

/// A project loaded off the UI thread.
struct Loaded {
    idx: (Arc<WorkspaceIndex>, Arc<crate::sidebar_index::TreeIndex>),
    session: SessionState,
    envs: Vec<Environment>,
    branch: Option<String>,
    trust: crate::trust::WorkspaceTrust,
    project: rigel_model::project::ProjectContext,
    overlays: HashMap<String, Vec<Variable>>,
}

/// The personal values (`environments/.local/<env>.toml`) of each environment that has
/// them (blocking).
pub(crate) fn load_overlays(
    project: &rigel_model::project::ProjectContext,
    envs: &[Environment],
) -> HashMap<String, Vec<Variable>> {
    let mut out = HashMap::new();
    for e in envs {
        let mut empty = Environment {
            name: e.name.clone(),
            ..Default::default()
        };
        if rigel_model::project::apply_local_overlay(&project.env_dir, &mut empty).unwrap_or(false)
        {
            out.insert(e.name.clone(), empty.variables);
        }
    }
    out
}

/// The collection's environments (blocking), sorted by name.
pub(crate) fn load_envs(root: &Path) -> Vec<Environment> {
    let mut out: Vec<Environment> =
        std::fs::read_dir(crate::project_ui::env_dir(root).unwrap_or_default())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .filter_map(|p| rigel_model::fs::load_environment(&p).ok())
            .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A readable tab title from a request path until its folder's index is known
/// (`users/get-user.req.toml` → `get-user`).
fn title_of_path(p: &str) -> String {
    let file = p.rsplit('/').next().unwrap_or(p);
    file.strip_suffix(".req.toml").unwrap_or(file).to_owned()
}

fn status_text(code: u16) -> String {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
    .to_owned()
}

/// A response-cache entry as a document source (its body stays mapped).
struct CachedBody(rigel_workspace::CachedResponse);

impl crate::json::ByteSource for CachedBody {
    fn bytes(&self) -> &[u8] {
        self.0.body()
    }
}
