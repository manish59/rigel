//! Tool windows: Runner, History, Console, Import, Export, Codegen, Inbox and Examples.
//!
//! Each opens from a palette command (and a key binding) as a modal sheet or a
//! right-side drawer over the main layout, one at a time. The state lives in
//! one [`Tools`] field on `AppView`; everything else is `impl AppView` here.

mod qa_access;

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, Subscription, Window, div};
use gpui_component::PixelsExt as _;
use gpui_component::layer::deferred;
use rigel_app_core::state::history::{History, ResponseMeta, Source};
use rigel_model::{Collection, Request};

use super::agent_activity::{AgentActivityEvent, AgentActivityView};
use super::codegen::{CodegenEvent, CodegenView};
use super::coll_settings::{CollSettingsEvent, CollSettingsView, model::Target};
use super::console::ConsoleView;
use super::database::DatabaseView;
use super::examples::{ExamplesEvent, ExamplesView};
use super::export::{ExportEvent, ExportView};
use super::history::{HistoryEvent, HistoryView};
use super::import::{ImportEvent, ImportView};
use super::inbox::InboxView;
use super::load::{LoadContext, LoadView};
use super::protocols::Protocols;
use super::runner::{RunnerEvent, RunnerView};
use super::runs::{RunsContext, RunsView};
use super::safety::{SafetyEvent, SafetyView};
use super::traffic::{
    mock::MockView,
    netcheck::NetCheckView,
    proxy::{ProxyEvent, ProxyView},
};
use crate::app::AppView;
use crate::exec::{self, RespState, runtime};
use crate::theme::{font, pal, radius, s};
use crate::ui::{icon_btn, kbd};

/// Entries kept in the in-memory history.
const HISTORY_CAP: usize = 1000;

/// Which tool window is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    /// Collection runner (sheet).
    Runner,
    /// Saved run configurations, run history and comparison (sheet).
    Runs,
    /// Load / performance test (sheet).
    Load,
    /// Sent-request history (drawer).
    History,
    /// Live MCP agent activity log (drawer).
    AgentActivity,
    /// Console (drawer).
    Console,
    /// Import dialog (sheet).
    Import,
    /// Export dialog (sheet).
    Export,
    /// Code generation (sheet).
    Codegen,
    /// Capture inbox: mail, webhooks and SMS from the app under test (sheet).
    Inbox,
    /// Saved examples of the active request (drawer).
    Examples,
    /// Collection or folder settings (sheet).
    Settings,
    /// Database window: connections, schema, SQL, results (sheet).
    Database,
    /// App settings: appearance, proxy, TLS, certificates, defaults (sheet).
    AppSettings,
    /// Realtime: WebSocket, Socket.IO, SSE, GraphQL subscriptions (sheet).
    Realtime,
    /// gRPC client (sheet).
    Grpc,
    /// Kafka: topics, consume, produce, lag (sheet).
    Kafka,
    /// Messaging: Redis, MQTT, AMQP, NATS, SQS, SNS, Pub/Sub, Service Bus (sheet).
    Messaging,
    /// Safety: policy, trusted folders, secrets, secret scan, plugins, OAuth tokens (sheet).
    Safety,
    /// API design: spec editor, lint, diff, test generation, docs, contract (sheet).
    Spec,
    /// Mock servers: serve saved examples, watch calls, inject faults (sheet).
    Mock,
    /// Proxy and interceptor: record what the app under test sends out (sheet).
    Proxy,
    /// Network checks: DNS, TCP, TLS certificate, HTTP reachability (sheet).
    NetCheck,
    /// Version control: semantic change review, merge conflicts, pull requests (sheet).
    Vcs,
    /// Preview: exactly what Send will transmit for the active tab (sheet).
    Preview,
    /// Network log: every exchange sent, with attempt history (sheet).
    NetLog,
    /// New / Edit connection dialog (sheet): the kind picker, then that kind's form. The list
    /// of connections is the Connections section of the left sidebar.
    ConnEdit,
    /// Test services: mail, SMS, webhooks, fake OIDC provider and mocks as one set (sheet).
    Services,
    /// Requirements and their traceability to tests (sheet).
    Requirements,
    /// Kubernetes: profiles, pods, logs, commands and port forwards (sheet).
    Kubernetes,
}

impl Tool {
    fn title(self) -> &'static str {
        match self {
            Tool::Runner => "Runner",
            Tool::Runs => "Runs",
            Tool::Load => "Load test",
            Tool::History => "History",
            Tool::AgentActivity => "Agent Activity",
            Tool::Console => "Console",
            Tool::Import => "Import",
            Tool::Export => "Export",
            Tool::Codegen => "Generate code",
            Tool::Inbox => "Capture inbox",
            Tool::Examples => "Saved examples",
            Tool::Settings => "Settings",
            Tool::AppSettings => "App settings",
            Tool::Database => "Database",
            Tool::Realtime => "Realtime",
            Tool::Grpc => "gRPC",
            Tool::Kafka => "Kafka",
            Tool::Messaging => "Messaging",
            Tool::Safety => "Safety",
            Tool::Spec => "API design",
            Tool::Mock => "Mock servers",
            Tool::Proxy => "Proxy & interceptor",
            Tool::NetCheck => "Network checks",
            Tool::Vcs => "Version control",
            Tool::Preview => "Preview request",
            Tool::NetLog => "Network log",
            Tool::ConnEdit => "Connection",
            Tool::Services => "Test services",
            Tool::Requirements => "Requirements",
            Tool::Kubernetes => "Kubernetes",
        }
    }

    /// Stable key of this window in the settings (not its display title).
    pub fn key(self) -> String {
        format!("{self:?}")
    }

    /// Sheets are centered and modal; drawers hug the right edge.
    fn is_sheet(self) -> bool {
        !matches!(
            self,
            Tool::History | Tool::AgentActivity | Tool::Console | Tool::Examples
        )
    }

    /// Width in px and optional height as a fraction of the window.
    fn size(self) -> (f32, Option<f32>) {
        match self {
            Tool::Runner => (980.0, Some(0.86)),
            Tool::Runs => (1320.0, Some(0.9)),
            Tool::Load => (1280.0, Some(0.9)),
            Tool::Import => (620.0, None),
            Tool::Export => (660.0, None),
            Tool::Codegen => (760.0, Some(0.8)),
            Tool::History => (400.0, None),
            Tool::AgentActivity => (560.0, None),
            Tool::Console => (480.0, None),
            Tool::Inbox => (980.0, Some(0.8)),
            Tool::Examples => (560.0, None),
            Tool::Settings => (820.0, Some(0.8)),
            Tool::AppSettings => (720.0, Some(0.86)),
            Tool::Database => (1240.0, Some(0.9)),
            Tool::Realtime | Tool::Grpc | Tool::Kafka | Tool::Messaging => (1180.0, Some(0.9)),
            Tool::Safety => (1100.0, Some(0.88)),
            Tool::Spec => (1280.0, Some(0.9)),
            Tool::Mock => (1100.0, Some(0.86)),
            Tool::Proxy => (1180.0, Some(0.88)),
            Tool::NetCheck => (820.0, Some(0.86)),
            Tool::Vcs => (1240.0, Some(0.9)),
            Tool::Preview => (1100.0, Some(0.86)),
            Tool::NetLog => (1280.0, Some(0.9)),
            Tool::ConnEdit => (760.0, Some(0.8)),
            Tool::Services => (1040.0, Some(0.88)),
            Tool::Requirements => (1120.0, Some(0.86)),
            Tool::Kubernetes => (1180.0, Some(0.9)),
        }
    }
}

/// Tool-window state kept on `AppView`.
pub struct Tools {
    /// The open window, if any.
    pub open: Option<Tool>,
    /// Console buffer; lives for the whole session so it collects every send.
    pub console: Entity<ConsoleView>,
    runner: Option<Entity<RunnerView>>,
    history_view: Option<Entity<HistoryView>>,
    agent_activity: Option<Entity<AgentActivityView>>,
    import: Option<Entity<ImportView>>,
    export: Option<Entity<ExportView>>,
    codegen: Option<Entity<CodegenView>>,
    examples: Option<Entity<ExamplesView>>,
    coll_settings: Option<Entity<CollSettingsView>>,
    pub(crate) app_settings: Option<Entity<super::app_settings::AppSettingsView>>,
    /// Capture inbox; lives for the whole session so the servers keep running.
    pub inbox: Entity<InboxView>,
    /// Database window; lives for the whole session so connections stay open.
    pub database: Entity<DatabaseView>,
    /// Runs window; lives for the whole session so a run keeps going when it is closed.
    pub runs: Entity<RunsView>,
    /// The project's connections (sidebar list, tests) and their New / Edit dialog; kept for
    /// the session so test results survive closing the dialog.
    pub conns: Entity<super::conn_window::ConnWindow>,
    _conns_sub: Subscription,
    /// Load test window; lives for the whole session so a run keeps going when it is closed.
    pub load: Entity<LoadView>,
    /// Safety window; lives for the whole session so a blocked send can leave its prompt.
    pub safety: Entity<SafetyView>,
    _safety_sub: Subscription,
    _db_sub: Subscription,
    /// API design window; kept for the session so unsaved spec edits survive closing.
    pub spec: Option<Entity<super::spec::SpecView>>,
    pub(crate) spec_sub: Option<Subscription>,
    /// Mock server, proxy and network checks; live for the whole session so servers keep running.
    pub mock: Entity<MockView>,
    /// Proxy and interceptor.
    pub proxy: Entity<ProxyView>,
    /// Requirements and traceability; kept for the session.
    pub requirements: Entity<super::requirements::RequirementsView>,
    _requirements_sub: Subscription,
    /// Test services; drives the inbox's capture servers and the mock.
    pub services: Entity<super::services::ServicesView>,
    /// Network checks.
    pub netcheck: Entity<NetCheckView>,
    /// Kubernetes window; lives for the whole session so port forwards keep running.
    pub kube: Entity<super::kube::KubeView>,
    _kube_sub: Subscription,
    /// Version control window; kept for the session so a half-written review survives closing.
    pub vcs: Entity<super::vcs::VcsView>,
    _proxy_sub: Subscription,
    /// Realtime, gRPC, Kafka and Messaging screens (created on first open, kept for the session).
    pub protocols: Protocols,
    pub(crate) sub: Option<Subscription>,
    /// A load is in flight (ignore repeated key presses).
    loading: bool,
    /// The open Preview window.
    pub(crate) preview: Option<Entity<super::preview::PreviewView>>,
    /// Network log window; kept for the session so filters survive closing.
    pub(crate) netlog: Option<Entity<super::netlog::NetLogView>>,
    pub(crate) netlog_sub: Option<Subscription>,
    /// The response pane's attempts list is expanded.
    pub(crate) attempts_open: bool,
}

/// The payload of a drag on an edge of a tool window (BUG-015). gpui delivers the moves to
/// `on_drag_move` wherever the pointer is and ends the drag on mouse-up anywhere.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResizeDrag {
    /// The window being resized.
    pub(crate) tool: Tool,
    /// Axes the pointer moves (width, height).
    pub(crate) grab: (bool, bool),
    /// A side drawer (its left edge) instead of a centered sheet.
    pub(crate) drawer: bool,
}

/// The empty drag ghost of a resize (the cursor shows the resize).
struct NoGhost;

impl gpui::Render for NoGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Tools {
    /// Create the host state (and the session console).
    pub fn new(window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let safety = cx.new(|cx| SafetyView::new(window, cx));
        let _safety_sub = cx.subscribe_in(
            &safety,
            window,
            |this: &mut AppView, _, ev: &SafetyEvent, window, cx| {
                this.on_safety_event(ev, window, cx)
            },
        );
        let database = cx.new(|cx| DatabaseView::new(window, cx));
        let _db_sub = cx.subscribe(
            &database,
            |this: &mut AppView, view, ev: &super::database::DbEvent, cx| match ev {
                super::database::DbEvent::TrustRequested => this.trust_from_db(view, cx),
                // The window is not an item: nothing to follow.
                super::database::DbEvent::Renamed { .. } | super::database::DbEvent::RunItem => {}
                super::database::DbEvent::Reveal(p) => this.reveal_in_file_manager(p.clone(), cx),
            },
        );
        let conns = cx.new(|cx| super::conn_window::ConnWindow::new(window, cx));
        let _conns_sub = cx.subscribe_in(
            &conns,
            window,
            |this: &mut AppView, _, ev: &super::conn_window::ConnWindowEvent, window, cx| match ev {
                super::conn_window::ConnWindowEvent::Editor(true) => {
                    if this.tools.open != Some(Tool::ConnEdit) {
                        this.close_tool(cx);
                        this.tools.open = Some(Tool::ConnEdit);
                    }
                    cx.notify();
                }
                super::conn_window::ConnWindowEvent::Editor(false) => {
                    if this.tools.open == Some(Tool::ConnEdit) {
                        this.close_tool(cx);
                    }
                }
                // New / Edit of a database: the Database window's own form.
                super::conn_window::ConnWindowEvent::Database { new, edit } => {
                    this.close_tool(cx);
                    this.toggle_tool(Tool::Database, window, cx);
                    if let Some(kind) = new
                        && this.tools.open == Some(Tool::Database)
                    {
                        this.tools
                            .database
                            .update(cx, |v, cx| v.open_new_of_kind(kind, window, cx));
                    }
                    if let Some(name) = edit
                        && this.tools.open == Some(Tool::Database)
                    {
                        this.tools
                            .database
                            .update(cx, |v, cx| v.open_edit(name, window, cx));
                    }
                    cx.notify();
                }
            },
        );
        let proxy = cx.new(|cx| ProxyView::new(tz_offset_min(), window, cx));
        let proxy_sub = cx.subscribe_in(
            &proxy,
            window,
            |this: &mut AppView, _, ev: &ProxyEvent, window, cx| match ev {
                ProxyEvent::SaveRequest(req) => {
                    let req = (**req).clone();
                    this.close_tool(cx);
                    let ix = this.tabs.len();
                    this.open_new_tab(req);
                    this.activate(ix, window, cx);
                }
            },
        );
        let inbox = cx.new(|cx| InboxView::new(tz_offset_min(), window, cx));
        let mock = cx.new(|cx| MockView::new(tz_offset_min(), window, cx));
        let services = {
            let (i, m) = (inbox.clone(), mock.clone());
            cx.new(|cx| super::services::ServicesView::new(i, m, window, cx))
        };
        let requirements = cx.new(|_| super::requirements::RequirementsView::new());
        let kube = cx.new(|cx| super::kube::KubeView::new(window, cx));
        // The status bar counts the running port forwards.
        let _kube_sub = cx.observe(&kube, |_, _, cx| cx.notify());
        let _requirements_sub = cx.subscribe_in(
            &requirements,
            window,
            |this: &mut AppView, _, ev: &super::requirements::RequirementsEvent, window, cx| {
                match ev {
                    super::requirements::RequirementsEvent::Open(place) => {
                        this.open_trace_item(place.clone(), window, cx)
                    }
                    super::requirements::RequirementsEvent::Trust => {
                        this.trust_workspace(cx);
                        this.push_protocol_ctx(cx);
                    }
                }
            },
        );
        Self {
            mock,
            requirements,
            _requirements_sub,
            services,
            netcheck: cx.new(|cx| NetCheckView::new(window, cx)),
            kube,
            _kube_sub,
            vcs: cx.new(|cx| super::vcs::VcsView::new(window, cx)),
            proxy,
            _proxy_sub: proxy_sub,
            open: None,
            console: cx.new(|cx| ConsoleView::new(window, cx)),
            runner: None,
            history_view: None,
            agent_activity: None,
            import: None,
            export: None,
            codegen: None,
            examples: None,
            coll_settings: None,
            app_settings: None,
            inbox,
            database,
            _db_sub,
            runs: cx.new(|cx| RunsView::new(window, cx)),
            conns,
            _conns_sub,
            load: cx.new(|cx| LoadView::new(window, cx)),
            safety,
            _safety_sub,
            spec: None,
            spec_sub: None,
            protocols: Protocols::default(),
            sub: None,
            loading: false,
            preview: None,
            netlog: None,
            netlog_sub: None,
            attempts_open: false,
        }
    }
}

/// An empty history with the app's capacity.
pub fn new_history() -> History {
    History::new(HISTORY_CAP)
}

/// Local UTC offset in minutes (0 where unknown).
pub(crate) fn tz_offset_min() -> i32 {
    #[cfg(unix)]
    {
        // SAFETY: `localtime_r` writes only into the zeroed `tm` we pass.
        unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            if !libc::localtime_r(&now, &mut tm).is_null() {
                return (tm.tm_gmtoff / 60) as i32;
            }
        }
    }
    0
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl AppView {
    // ---- open / close --------------------------------------------------------

    /// Close the open tool window. True if one was open (Escape handling).
    pub fn close_tool(&mut self, cx: &mut Context<Self>) -> bool {
        if self.tools.open == Some(Tool::Kubernetes) {
            self.tools.kube.update(cx, |v, cx| v.closed(cx));
        }
        let was = self.tools.open.take().is_some() | self.tools.protocols.picker.take().is_some();
        self.tools.runner = None;
        self.tools.history_view = None;
        self.tools.agent_activity = None;
        self.tools.import = None;
        self.tools.export = None;
        self.tools.codegen = None;
        self.tools.examples = None;
        self.tools.coll_settings = None;
        self.tools.app_settings = None;
        self.tools.preview = None;
        self.tools.sub = None;
        self.tools.safety.update(cx, |v, _| v.forget());
        if was {
            cx.notify();
        }
        was
    }

    /// Toggle `tool`: close it if open, else open it (closing any other).
    pub fn toggle_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.open == Some(tool) {
            self.close_tool(cx);
            return;
        }
        let needs_ws = matches!(
            tool,
            Tool::Runner
                | Tool::Runs
                | Tool::Load
                | Tool::Export
                | Tool::Codegen
                | Tool::Settings
                | Tool::Database
                | Tool::Spec
                | Tool::Vcs
                | Tool::Requirements
        );
        if needs_ws && self.ws.is_none() {
            self.toast("Open a project first", cx);
            return;
        }
        if matches!(tool, Tool::Codegen | Tool::Examples) && self.active_live().is_none() {
            self.toast("Open a request first", cx);
            return;
        }
        if self.tools.loading {
            return;
        }
        self.close_tool(cx);
        self.git_panel = None;
        match tool {
            Tool::Console => self.tools.open = Some(Tool::Console),
            Tool::History => self.open_history(window, cx),
            Tool::AgentActivity => self.open_agent_activity(window, cx),
            Tool::Import => self.open_import(window, cx),
            Tool::Runner => self.open_runner(None, window, cx),
            Tool::Export => self.open_with_collection(tool, window, cx),
            Tool::Runs => self.open_runs(cx),
            Tool::Load => self.open_load(None, window, cx),
            Tool::Codegen => self.open_codegen(window, cx),
            Tool::Inbox => self.tools.open = Some(Tool::Inbox),
            Tool::Kubernetes => {
                self.tools.kube.update(cx, |v, cx| v.opened(cx));
                self.tools.open = Some(Tool::Kubernetes);
            }
            Tool::Mock => {
                let root = self.ws.as_ref().map(|w| w.root.clone());
                self.tools.mock.update(cx, |m, cx| m.set_context(root, cx));
                self.tools.open = Some(Tool::Mock);
            }
            Tool::Proxy => self.tools.open = Some(Tool::Proxy),
            Tool::Services => {
                let ctx = self.ws.as_ref().map(|w| {
                    (
                        w.project.project_root.clone(),
                        w.root.clone(),
                        w.project.id.clone(),
                    )
                });
                self.tools.services.update(cx, |v, cx| match ctx {
                    Some((root, coll, id)) => v.set_project(Some(root), Some(coll), id, window, cx),
                    None => v.set_project(None, None, String::new(), window, cx),
                });
                self.tools.open = Some(Tool::Services);
            }
            Tool::NetCheck => self.tools.open = Some(Tool::NetCheck),
            Tool::Requirements => {
                let project = self.ws.as_ref().map(|w| w.project.project_root.clone());
                self.tools
                    .requirements
                    .update(cx, |v, cx| v.set_project(project, cx));
                self.push_protocol_ctx(cx);
                self.tools.open = Some(Tool::Requirements);
            }
            Tool::Vcs => self.open_vcs(super::vcs::Tab::Changes, None, cx),
            Tool::Examples => self.open_examples(window, cx),
            Tool::Settings => self.open_coll_settings(Target::Collection, window, cx),
            Tool::AppSettings => self.open_app_settings(window, cx),
            Tool::Safety => self.open_safety(super::safety::Section::Policy, window, cx),
            Tool::Database => self.open_database(cx),
            Tool::Realtime | Tool::Grpc | Tool::Kafka | Tool::Messaging => {
                self.open_protocol(tool, window, cx)
            }
            Tool::Spec => self.open_spec(super::spec::Tab::Editor, window, cx),
            Tool::Preview => self.open_preview(window, cx),
            Tool::NetLog => self.open_netlog(None, None, None, window, cx),
            Tool::ConnEdit => self.tools.open = Some(Tool::ConnEdit),
        }
        cx.notify();
    }

    /// Tell the Requirements screen the project's environments and trust (for "Run protocol").
    pub(crate) fn push_protocol_ctx(&mut self, cx: &mut Context<Self>) {
        let ctx = self.ws.as_ref().map(|w| super::requirements::ProtocolCtx {
            envs: w
                .envs
                .iter()
                .map(|e| super::requirements::EnvChoice {
                    name: e.name.clone(),
                    prod: rigel_model::env::is_production_env(e),
                })
                .collect(),
            env: w
                .active_env
                .and_then(|i| w.envs.get(i))
                .map(|e| e.name.clone()),
            trusted: w.trust.level() == rigel_engine::Trust::Full,
        });
        if let Some(ctx) = ctx {
            self.tools
                .requirements
                .update(cx, |v, cx| v.set_context(ctx, cx));
        }
    }

    /// Open a test item named by the Requirements screen (its top-level folder, its path).
    pub(crate) fn open_trace_item(
        &mut self,
        place: super::requirements::model::Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let member = self
            .wsh
            .view
            .as_ref()
            .and_then(|v| v.members.iter().position(|m| m.rel == place.folder));
        let Some(i) = member else {
            self.toast("That folder is not in the project tree", cx);
            return;
        };
        self.close_tool(cx);
        self.ws_open_request(i, &place.path, window, cx);
    }

    /// Open the Version control window on `tab`; `filter` limits Changes to one request file
    /// (collection-relative path).
    pub fn open_vcs(
        &mut self,
        tab: super::vcs::Tab,
        filter: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            self.toast("Open a project first", cx);
            return;
        };
        self.close_tool(cx);
        self.git_panel = None;
        self.tools
            .vcs
            .update(cx, |v, cx| v.open(root, tab, filter, cx));
        self.tools.open = Some(Tool::Vcs);
        cx.notify();
    }

    /// Open the API design window on `tab` (creating it on first use).
    pub fn open_spec(
        &mut self,
        tab: super::spec::Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            self.toast("Open a project first", cx);
            return;
        };
        let view = match self.tools.spec.clone() {
            Some(v) => v,
            None => {
                let v = cx.new(|cx| super::spec::SpecView::new(window, cx));
                self.tools.spec_sub = Some(
                    cx.subscribe(&v, |this: &mut Self, _, _: &super::spec::SpecEvent, cx| {
                        this.revalidate(cx)
                    }),
                );
                self.tools.spec = Some(v.clone());
                v
            }
        };
        view.update(cx, |v, cx| {
            v.set_root(root, cx);
            v.set_tab(tab, cx);
        });
        self.tools.open = Some(Tool::Spec);
        cx.notify();
    }

    /// Point the Connections section at the open project and its active environment and
    /// read its connections again. With `test`, every connection is tested once read (the
    /// environment changed).
    pub(crate) fn sync_conns(&mut self, test: bool, cx: &mut Context<Self>) {
        let scopes = self.scopes();
        let here = self.ws.as_ref().map(|ws| super::conn_window::Here {
            root: ws.root.clone(),
            env: ws
                .active_env
                .and_then(|i| ws.envs.get(i))
                .map(|e| e.name.clone()),
            scopes: scopes.clone(),
            trusted: ws.trust.level() == rigel_engine::Trust::Full,
        });
        self.tools
            .conns
            .update(cx, |v, cx| v.open(here, scopes.local, test, cx));
    }

    /// Open the Runs window on the active collection.
    fn open_runs(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.as_ref() else { return };
        let ctx = RunsContext {
            root: ws.root.clone(),
            trust: ws.trust.level(),
            env_name: ws
                .active_env
                .and_then(|i| ws.envs.get(i))
                .map(|e| e.name.clone()),
        };
        self.tools.runs.update(cx, |v, cx| v.set_context(ctx, cx));
        self.tools.open = Some(Tool::Runs);
    }

    /// Open the Load test window on the active collection, optionally
    /// preselecting a request or folder to load.
    pub fn open_load(
        &mut self,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ws.is_none() {
            self.toast("Open a project first", cx);
            return;
        }
        let target = target.or_else(super::load::take_preselect);
        if self.tools.open.is_some() && self.tools.open != Some(Tool::Load) {
            self.close_tool(cx);
        }
        let Some(ws) = self.ws.as_ref() else { return };
        let ctx = LoadContext {
            root: ws.root.clone(),
            trust: ws.trust.level(),
            env_name: ws
                .active_env
                .and_then(|i| ws.envs.get(i))
                .map(|e| e.name.clone()),
        };
        self.tools
            .load
            .update(cx, |v, cx| v.open(ctx, target, window, cx));
        self.tools.open = Some(Tool::Load);
        cx.notify();
    }

    /// Open the Database window on the active collection and environment.
    fn open_database(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let env = self.active_env_color();
        let production = env.as_ref().is_some_and(|(name, c)| {
            rigel_model::env::is_production(name, *c == Some(super::env::color::EnvColor::Red))
        });
        let trusted = self
            .ws
            .as_ref()
            .is_none_or(|w| w.trust.level() == rigel_engine::Trust::Full);
        let ctx = super::database::conn::DbContext {
            root,
            scopes: self.scopes(),
            env_name: env.map(|(n, _)| n),
            production,
            trusted,
        };
        super::database::set_recent_collections(cx, &self.settings.recent);
        self.tools
            .database
            .update(cx, |v, cx| v.set_context(ctx, cx));
        self.tools.open = Some(Tool::Database);
    }

    fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| HistoryView::new(tz_offset_min(), window, cx));
        let h = self.history.clone();
        view.update(cx, |v, cx| v.set_history(h, now_ms(), cx));
        self.tools.sub = Some(cx.subscribe_in(
            &view,
            window,
            |this: &mut Self, view, ev: &HistoryEvent, window, cx| match ev {
                HistoryEvent::Reopen(entry) => {
                    let req = entry.request.clone();
                    this.close_tool(cx);
                    let ix = this.tabs.len();
                    this.open_new_tab(req);
                    this.activate(ix, window, cx);
                }
                HistoryEvent::Clear => {
                    this.history = new_history();
                    let h = this.history.clone();
                    view.update(cx, |v, cx| v.set_history(h, now_ms(), cx));
                    this.toast("History cleared", cx);
                }
            },
        ));
        self.tools.history_view = Some(view);
        self.tools.open = Some(Tool::History);
    }

    fn collect_known_requests(&self) -> std::collections::HashSet<String> {
        let mut set = std::collections::HashSet::new();
        if let Some(ws) = &self.ws {
            for r in ws.index.requests() {
                set.insert(r.path.clone());
                set.insert(r.name.clone());
            }
        }
        if let Some(view) = &self.wsh.view {
            for m in &view.members {
                if let Some(idx) = &m.index {
                    for r in idx.requests() {
                        set.insert(r.path.clone());
                        set.insert(r.name.clone());
                        if !m.rel.is_empty() && m.rel != "." {
                            set.insert(format!("{}/{}", m.rel, r.path));
                        }
                    }
                }
            }
        }
        set
    }

    /// Keep an open Agent Activity drawer's known-request set in sync after workspace
    /// open, folder switch, or background re-index.
    pub(crate) fn sync_agent_activity_requests(&self, cx: &mut Context<Self>) {
        let Some(view) = self.tools.agent_activity.clone() else {
            return;
        };
        let known = self.collect_known_requests();
        let has_ws = self.ws.is_some();
        view.update(cx, |v, cx| v.set_known_requests(known, has_ws, cx));
    }

    fn open_agent_request(&mut self, req: &str, window: &mut Window, cx: &mut Context<Self>) {
        let needle = req.trim();
        if needle.is_empty() {
            return;
        }
        // Prefer resolving strictly through the workspace index; only fall back to
        // canonicalized, workspace-contained item files (never `..`, absolute paths,
        // or symlinks escaping the workspace root). The brief TOCTOU window between
        // canonicalization here and `open_request` reading the file is acceptable for
        // an explicit local user click.
        if let Some(ws) = &self.ws {
            let direct = ws
                .index
                .requests()
                .into_iter()
                .find(|r| r.path == needle || r.name == needle)
                .map(|r| r.path.clone())
                .or_else(|| {
                    super::agent_activity::model::resolve_safe_workspace_request(&ws.root, needle)
                });
            if let Some(path) = direct {
                self.close_tool(cx);
                self.open_request(&path, window, cx);
                return;
            }
        }
        let member_match = self.wsh.view.as_ref().and_then(|view| {
            view.members.iter().enumerate().find_map(|(i, m)| {
                let stripped = (!m.rel.is_empty() && m.rel != ".")
                    .then(|| needle.strip_prefix(&format!("{}/", m.rel)))
                    .flatten();
                if let Some(idx) = &m.index
                    && let Some(r) = idx.requests().into_iter().find(|r| {
                        r.path == needle
                            || r.name == needle
                            || stripped.is_some_and(|s| r.path == s)
                    })
                {
                    return Some((i, r.path.clone()));
                }
                let candidate = stripped.unwrap_or(needle);
                super::agent_activity::model::resolve_safe_workspace_request(&m.root, candidate)
                    .map(|path| (i, path))
            })
        });
        if let Some((i, path)) = member_match {
            self.close_tool(cx);
            self.ws_open_request(i, &path, window, cx);
            return;
        }
        self.toast(
            format!("Request not found in active workspace: {needle}"),
            cx,
        );
    }

    fn open_agent_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let log_path = rigel_mcp::audit::default_log_path(&crate::paths::data_dir());
        let known = self.collect_known_requests();
        let has_ws = self.ws.is_some();
        let view = cx
            .new(|cx| AgentActivityView::new(log_path, tz_offset_min(), known, has_ws, window, cx));
        self.tools.sub = Some(cx.subscribe_in(
            &view,
            window,
            |this: &mut Self, _, ev: &AgentActivityEvent, window, cx| match ev {
                AgentActivityEvent::OpenRequest(req) => {
                    this.open_agent_request(req, window, cx);
                }
                AgentActivityEvent::Toast(msg) => {
                    this.toast(msg.clone(), cx);
                }
            },
        ));
        self.tools.agent_activity = Some(view);
        self.tools.open = Some(Tool::AgentActivity);
    }

    /// Open the settings sheet for the collection or one of its folders.
    pub fn open_coll_settings(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            self.toast("Open a project first", cx);
            return;
        };
        if self.tools.loading {
            return;
        }
        self.tools.loading = true;
        let (r2, t2) = (root.clone(), target.clone());
        let job = runtime().spawn_blocking(move || super::coll_settings::model::load(&r2, &t2));
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                this.tools.loading = false;
                let settings = match res {
                    Ok(s) => s,
                    Err(e) => {
                        this.toast_error(format!("Cannot read the settings: {e}"), cx);
                        return;
                    }
                };
                this.close_tool(cx);
                let view = cx.new(|cx| CollSettingsView::new(root, target, settings, window, cx));
                this.tools.sub = Some(cx.subscribe_in(
                    &view,
                    window,
                    |this: &mut Self, _, ev: &CollSettingsEvent, window, cx| match ev {
                        CollSettingsEvent::Close => {
                            this.close_tool(cx);
                        }
                        CollSettingsEvent::Saved(target, name) => {
                            this.after_settings_saved(target, name, window, cx)
                        }
                    },
                ));
                this.tools.coll_settings = Some(view);
                this.tools.open = Some(Tool::Settings);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Settings were written: refresh the name and rebuild request panels so
    /// the auth "inherit" preview reads the new chain. Sends and runs read
    /// the files afresh, so they already see the new auth and scripts.
    fn after_settings_saved(
        &mut self,
        target: &Target,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *target == Target::Collection && !name.trim().is_empty() {
            if let Some(ws) = self.ws.as_mut() {
                Arc::make_mut(&mut ws.index).collection_name = name.trim().to_owned();
            }
            window.set_window_title(&format!("{} — Rigel", name.trim()));
        }
        for t in &mut self.tabs {
            if let Some(live) = t.live.as_mut() {
                for p in &mut live.panels {
                    *p = None;
                }
            }
        }
        self.toast("Settings saved", cx);
        cx.notify();
    }

    fn open_examples(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.active_live() else {
            return;
        };
        let draft = live.draft.clone();
        let list = draft.read(cx).request.examples.clone();
        let view = cx.new(|cx| ExamplesView::new(window, cx));
        view.update(cx, |v, cx| v.set_examples(list, window, cx));
        self.tools.sub = Some(cx.subscribe_in(
            &view,
            window,
            move |_: &mut Self, _, ev: &ExamplesEvent, _, cx| match ev {
                ExamplesEvent::Changed(list) => {
                    let list = list.clone();
                    draft.update(cx, |d, cx| {
                        d.request.examples = list;
                        d.dirty = true;
                        cx.emit(crate::model::DraftEvent::Edited);
                        cx.notify();
                    });
                }
            },
        ));
        self.tools.examples = Some(view);
        self.tools.open = Some(Tool::Examples);
    }

    /// The open import dialog (tests drive it directly).
    #[cfg(test)]
    pub(crate) fn import_view(&self) -> Option<Entity<ImportView>> {
        self.tools.import.clone()
    }

    fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .ws
            .as_ref()
            .filter(|_| !self.ephemeral)
            .and_then(|w| {
                // In a project, imports always go to its `collections/` folder (ADR 0030), even
                // when the project root is itself the open collection (its parent would be
                // outside the project).
                rigel_model::project::find_project(&w.root)
                    .map(|p| p.join(rigel_model::project::COLLECTIONS_DIR))
                    .or_else(|| w.root.parent().map(|p| p.to_owned()))
            })
            // No collection open: the one place new and imported collections go.
            .unwrap_or_else(crate::paths::collections_dir);
        // A pasted cURL command joins the open collection (scratch included).
        let into = self
            .ws
            .as_ref()
            .map(|w| (w.root.clone(), w.index.collection_name.clone()));
        // No project open (or only scratch): the import asks which project it goes into.
        let no_project = self
            .ws
            .as_ref()
            .is_none_or(|w| crate::scratch::is_scratch_root(&w.root));
        let view = cx.new(|cx| {
            let v = ImportView::new(target, window, cx);
            let v = if no_project { v.asking_project() } else { v };
            match into {
                Some((root, name)) => v.with_open_collection(root, name),
                None => v,
            }
        });
        self.tools.sub = Some(cx.subscribe_in(
            &view,
            window,
            |this: &mut Self, _, ev: &ImportEvent, window, cx| {
                // The dialog (and the button or field that had focus) goes away: give the
                // keyboard back to the window, or shortcuts stop until something is clicked.
                window.focus(&this.focus);
                match ev {
                    ImportEvent::Done(root) => {
                        let root = root.clone();
                        this.close_tool(cx);
                        this.open_workspace(root, window, cx);
                    }
                    ImportEvent::EnvsAdded { root, added, envs } => {
                        let (root, added, envs) = (root.clone(), added.clone(), envs.clone());
                        this.close_tool(cx);
                        this.apply_added_envs(&root, &added, envs, cx);
                    }
                    ImportEvent::Added(paths) => {
                        let paths = paths.clone();
                        this.close_tool(cx);
                        for p in &paths {
                            this.open_request(p, window, cx);
                        }
                        this.revalidate(cx);
                    }
                    ImportEvent::NeedsProject(c) => {
                        let c = (**c).clone();
                        this.close_tool(cx);
                        this.land_import(c, window, cx);
                    }
                    ImportEvent::Bulk(paths) => {
                        let paths = paths.clone();
                        this.close_tool(cx);
                        this.open_bulk_import(paths, window, cx);
                    }
                    ImportEvent::Close => {
                        this.close_tool(cx);
                    }
                }
            },
        ));
        self.tools.import = Some(view);
        self.tools.open = Some(Tool::Import);
    }

    /// Environments were imported into the collection at `root`: show the reloaded list
    /// (the active environment stays active) and say what was added, and under which name.
    fn apply_added_envs(
        &mut self,
        root: &std::path::Path,
        added: &[(String, String)],
        envs: Vec<rigel_model::Environment>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.ws.as_mut().filter(|w| w.root == root) else {
            return;
        };
        let active = ws
            .active_env
            .and_then(|i| ws.envs.get(i))
            .map(|e| e.name.clone());
        // Environments already open keep their in-memory values (what scripts set this
        // session); the added ones come from disk.
        let mut old = std::mem::take(&mut ws.envs);
        let merged: Vec<rigel_model::Environment> = envs
            .into_iter()
            .map(|e| match old.iter().position(|o| o.name == e.name) {
                Some(i) => old.swap_remove(i),
                None => e,
            })
            .collect();
        ws.active_env = active.and_then(|n| merged.iter().position(|e| e.name == n));
        ws.envs = merged;
        let name = ws.index.collection_name.clone();
        self.toast(super::import::logic::envs_added_message(&name, added), cx);
        cx.notify();
    }

    /// Context menu "Export folder…": export one folder as a Postman collection.
    pub fn export_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let folder = folder.to_owned();
        let dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let job = runtime().spawn_blocking(move || {
                let c = rigel_model::fs::load_collection(&root).map_err(|e| e.to_string())?;
                let sub = crate::panels::export::logic::subtree(&c, &folder)
                    .ok_or_else(|| "folder not found".to_owned())?;
                let out = crate::panels::export::logic::export(
                    &sub,
                    crate::panels::export::logic::Format::Postman,
                );
                std::fs::write(&path, out.text.as_bytes()).map_err(|e| e.to_string())?;
                Ok::<_, String>(path)
            });
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let msg = match res {
                    Ok(p) => format!("Exported folder to {}", p.display()),
                    Err(e) => format!("Export failed: {e}"),
                };
                this.toast(msg, cx);
            })
            .ok();
        })
        .detach();
    }

    /// "Run folder…" / Runner: open the runner on `folder` of the current top-level folder
    /// (`None`: all of it; the whole project when it has none), replacing any open tool.
    pub fn open_runner(
        &mut self,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            self.toast("Open a project first", cx);
            return;
        };
        let target = if self.has_folder() {
            super::runner::Target::Folder { root, only: folder }
        } else {
            super::runner::Target::Project
        };
        self.open_runner_on(target, window, cx);
    }

    /// Open request `path` of whichever top-level folder has it (current one first): the
    /// runner's "Pick a step to pass it".
    fn open_step(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.ws.as_ref().map(|w| w.root.clone());
        let others = self
            .wsh
            .view
            .as_ref()
            .map(|v| v.members.iter().map(|m| m.root.clone()).collect::<Vec<_>>())
            .unwrap_or_default();
        let root = here
            .into_iter()
            .chain(others)
            .find(|r| r.join(path).is_file());
        if let Some(root) = root {
            self.switch_folder(&root, cx);
        }
        self.open_request(path, window, cx);
    }

    /// Open the Runner on `target`: the whole project, a top-level folder, a folder or a
    /// request (ADR 0035). Every top-level folder is loaded off the UI thread, so the
    /// picker can switch between them.
    pub fn open_runner_on(
        &mut self,
        target: super::runner::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ws.is_none() {
            self.toast("Open a project first", cx);
            return;
        }
        if self.tools.loading {
            return;
        }
        let roots: Vec<std::path::PathBuf> = self
            .wsh
            .view
            .as_ref()
            .map(|v| v.members.iter().map(|m| m.root.clone()).collect())
            .unwrap_or_default();
        if roots.is_empty() {
            self.toast("Nothing to run yet: add a request first", cx);
            return;
        }
        self.close_tool(cx);
        self.git_panel = None;
        // The menu that asked is gone: keep the keyboard on the window (⌥⌘R, Esc).
        window.focus(&self.focus);
        let env_name = self
            .ws
            .as_ref()
            .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)))
            .map(|e| e.name.clone());
        let trust = self
            .ws
            .as_ref()
            .map(|w| w.trust.level())
            .unwrap_or_default();
        self.tools.loading = true;
        let job = runtime().spawn_blocking(move || {
            roots
                .into_iter()
                .map(|root| {
                    rigel_model::fs::load_collection(&root)
                        .map(|c| super::runner::Part {
                            root: root.clone(),
                            collection: Arc::new(c),
                        })
                        .map_err(|e| format!("{}: {e}", root.display()))
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string());
            this.update_in(cx, |this, window, cx| {
                this.tools.loading = false;
                let loaded = match res {
                    Ok(l) => l,
                    Err(e) => {
                        this.toast_error(format!("Cannot load the project: {e}"), cx);
                        return;
                    }
                };
                let mut parts = Vec::new();
                for r in loaded {
                    match r {
                        Ok(p) => parts.push(p),
                        // One unreadable folder does not stop the others from running.
                        Err(e) => this.toast_error(format!("Cannot load a folder: {e}"), cx),
                    }
                }
                let Some(runner) =
                    super::runner::RunnerView::new_project(parts, target, trust, env_name)
                else {
                    return;
                };
                this.close_tool(cx);
                let view = cx.new(|_| runner);
                // The missing-value check's buttons (`RunnerEvent`).
                this.tools.sub = Some(cx.subscribe_in(
                    &view,
                    window,
                    |this: &mut Self, _, ev: &RunnerEvent, window, cx| match ev {
                        RunnerEvent::AddToEnvironment(name) => {
                            this.create_variable(name, window, cx)
                        }
                        RunnerEvent::OpenStep(path) => {
                            this.close_tool(cx);
                            this.open_step(path, window, cx);
                        }
                    },
                ));
                this.tools.runner = Some(view);
                this.tools.open = Some(Tool::Runner);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Export needs the whole current folder: load it off the UI thread.
    fn open_with_collection(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        self.tools.loading = true;
        let r2 = root.clone();
        let job = runtime().spawn_blocking(move || rigel_model::fs::load_collection(&r2));
        cx.spawn_in(window, async move |this, cx| {
            let res = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            this.update_in(cx, |this, window, cx| {
                this.tools.loading = false;
                let c: Collection = match res {
                    Ok(c) => c,
                    Err(e) => {
                        this.toast_error(format!("Cannot load the project: {e}"), cx);
                        return;
                    }
                };
                this.close_tool(cx);
                let view = cx.new(|_| ExportView::new(c));
                this.tools.sub = Some(cx.subscribe_in(
                    &view,
                    window,
                    |this: &mut Self, _, _: &ExportEvent, window, cx| {
                        window.focus(&this.focus);
                        this.close_tool(cx);
                    },
                ));
                this.tools.export = Some(view);
                this.tools.open = Some(tool);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_codegen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(live), Some(ws)) = (self.active_live(), self.ws.as_ref()) else {
            return;
        };
        let request = live.draft.read(cx).request.clone();
        let src = self.tabs.get(self.active).and_then(|t| t.src.clone());
        let root = ws.root.clone();
        // The same scopes as Send (ADR 0030).
        let vars = self.scopes();
        self.tools.loading = true;
        let r2 = root.clone();
        let job = runtime().spawn_blocking(move || exec::read_context(&r2, src.as_deref()));
        cx.spawn_in(window, async move |this, cx| {
            let ctx = job.await.ok();
            this.update_in(cx, |this, window, cx| {
                this.tools.loading = false;
                let Some(ctx) = ctx else { return };
                this.close_tool(cx);
                let view = cx.new(|cx| CodegenView::new(request, ctx.auth, vars, root, cx));
                this.tools.sub = Some(cx.subscribe_in(
                    &view,
                    window,
                    |this: &mut Self, _, _: &CodegenEvent, window, cx| {
                        window.focus(&this.focus);
                        this.close_tool(cx);
                    },
                ));
                this.tools.codegen = Some(view);
                this.tools.open = Some(Tool::Codegen);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- feeding ---------------------------------------------------------------

    /// After a send finished: console lines and a history entry.
    pub fn after_send(&mut self, req: Request, state: &RespState, cx: &mut Context<Self>) {
        let url = req.url.clone();
        let (meta, error) = match state {
            RespState::Done(r) => {
                let (status, text, ms, size) = (r.status, r.status_text.clone(), r.time_ms, r.size);
                let (lines, status_text) = (r.console.clone(), text.clone());
                self.tools.console.update(cx, |c, cx| {
                    c.append_script_lines(&lines, cx);
                    c.log_response(status, &status_text, ms, size, cx);
                });
                (
                    Some(ResponseMeta {
                        status,
                        status_text: text,
                        size_bytes: size,
                        time_ms: ms,
                    }),
                    None,
                )
            }
            RespState::Error(e) => {
                let e = e.clone();
                self.tools.console.update(cx, |c, cx| c.log_error(&e, cx));
                (None, Some(e))
            }
            _ => return,
        };
        self.history
            .push(now_ms(), Source::User, req, url, meta, error);
        if let Some(v) = self.tools.history_view.clone() {
            let h = self.history.clone();
            v.update(cx, |v, cx| v.set_history(h, now_ms(), cx));
        }
    }

    /// Keep the open Codegen window in step with the active draft.
    fn sync_codegen(&mut self, cx: &mut Context<Self>) {
        let Some(cg) = self.tools.codegen.clone() else {
            return;
        };
        if let Some(live) = self.active_live() {
            let req = live.draft.read(cx).request.clone();
            cg.update(cx, |c, cx| c.set_request(req, cx));
        }
    }

    // ---- rendering -------------------------------------------------------------

    /// Follow the pointer while an edge of a tool window is dragged; the new size is
    /// remembered for this kind of window.
    fn drag_tool_edge(
        &mut self,
        e: &gpui::DragMoveEvent<ResizeDrag>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let r = *e.drag(cx);
        let win = window.viewport_size();
        let pointer = (e.event.position.x.as_f32(), e.event.position.y.as_f32());
        self.resize_tool_to(r, pointer, (win.width.as_f32(), win.height.as_f32()));
        self.save_settings_soon(cx);
        cx.notify();
    }

    /// Set the remembered size of `r.tool` for a pointer at `pointer` in a window of `win` px.
    pub(crate) fn resize_tool_to(&mut self, r: ResizeDrag, pointer: (f32, f32), win: (f32, f32)) {
        let scale = crate::theme::ui_scale();
        let (dw, dh) = r.tool.size();
        let cur = self
            .settings
            .tool_sizes
            .get(&r.tool.key())
            .copied()
            .unwrap_or((dw, dh.map_or(0.0, |f| f * win.1 / scale)));
        let new = if r.drawer {
            let w = crate::window_size::fit_drawer((win.0 - pointer.0) / scale, win.0 / scale);
            (w, cur.1)
        } else {
            crate::window_size::drag_sheet(pointer, win, r.grab, cur, scale)
        };
        self.settings.tool_sizes.insert(r.tool.key(), new);
    }

    /// The open tool window (with a scrim for sheets).
    pub fn render_tool_window(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(picker) = self.render_type_picker(cx) {
            return Some(picker);
        }
        let tool = self.tools.open?;
        self.sync_codegen(cx);
        let p = pal(cx);
        let body: AnyElement = match tool {
            Tool::Runner => self.tools.runner.clone()?.into_any_element(),
            Tool::Runs => self.tools.runs.clone().into_any_element(),
            Tool::Load => self.tools.load.clone().into_any_element(),
            Tool::History => self.tools.history_view.clone()?.into_any_element(),
            Tool::AgentActivity => self.tools.agent_activity.clone()?.into_any_element(),
            Tool::Console => self.tools.console.clone().into_any_element(),
            Tool::Import => self.tools.import.clone()?.into_any_element(),
            Tool::Export => self.tools.export.clone()?.into_any_element(),
            Tool::Codegen => self.tools.codegen.clone()?.into_any_element(),
            Tool::Inbox => self.tools.inbox.clone().into_any_element(),
            Tool::Mock => self.tools.mock.clone().into_any_element(),
            Tool::Services => self.tools.services.clone().into_any_element(),
            Tool::Requirements => self.tools.requirements.clone().into_any_element(),
            Tool::Proxy => self.tools.proxy.clone().into_any_element(),
            Tool::NetCheck => self.tools.netcheck.clone().into_any_element(),
            Tool::Kubernetes => self.tools.kube.clone().into_any_element(),
            Tool::Vcs => self.tools.vcs.clone().into_any_element(),
            Tool::Examples => self.tools.examples.clone()?.into_any_element(),
            Tool::Settings => self.tools.coll_settings.clone()?.into_any_element(),
            Tool::AppSettings => self.tools.app_settings.clone()?.into_any_element(),
            Tool::Database => self.tools.database.clone().into_any_element(),
            Tool::Safety => self.tools.safety.clone().into_any_element(),
            Tool::Realtime | Tool::Grpc | Tool::Kafka | Tool::Messaging => {
                self.protocol_body(tool)?
            }
            Tool::Spec => self.tools.spec.clone()?.into_any_element(),
            Tool::Preview => self.preview_body()?,
            Tool::NetLog => self.tools.netlog.clone()?.into_any_element(),
            Tool::ConnEdit => self.tools.conns.clone().into_any_element(),
        };
        // Import, Export and Codegen carry their own Close button.
        let own_close = matches!(
            tool,
            Tool::Import
                | Tool::Export
                | Tool::Codegen
                | Tool::Settings
                | Tool::AppSettings
                | Tool::Safety
        );
        let title: gpui::SharedString = tool.title().into();
        let bar = (!own_close).then(|| {
            div()
                .flex()
                .items_center()
                .flex_none()
                .h(s(34.))
                .px(s(12.))
                .gap(s(8.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(crate::ui::icon(
                    match tool {
                        Tool::Database => "database",
                        Tool::Realtime => "plug",
                        Tool::Messaging => "radio",
                        Tool::Kafka => "layers",
                        Tool::Grpc => "server",
                        Tool::History => "history",
                        Tool::AgentActivity => "bot",
                        Tool::Console => "terminal",
                        Tool::Runner => "play",
                        Tool::Load => "zap",
                        Tool::Spec => "file-code",
                        Tool::Mock => "flask-conical",
                        Tool::Proxy => "waypoints",
                        Tool::NetCheck => "network",
                        Tool::Vcs => "git-branch",
                        Tool::Preview => "eye",
                        Tool::NetLog => "rows-2",
                        Tool::ConnEdit => "link",
                        Tool::Services => "cloud",
                        Tool::Requirements => "list-checks",
                        Tool::Kubernetes => "cloud",
                        _ => "panel-top",
                    },
                    16.0,
                    p.c(p.muted),
                ))
                .child(
                    div()
                        .flex_1()
                        .text_size(s(font::M))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(kbd("Esc", p))
                .child(
                    icon_btn("tool-close", "@x", "Close (Esc)", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.close_tool(cx);
                        },
                    )),
                )
        });
        let (w, h) = tool.size();
        let win = window.viewport_size();
        let scale = crate::theme::ui_scale();
        let avail = (win.width.as_f32() / scale, win.height.as_f32() / scale);
        let saved = self.settings.tool_sizes.get(&tool.key()).copied();
        // Grips sit just outside the panel (the scrollbar and the close button stay
        // clickable) and let the wheel through.
        let grip = |name: &'static str, grab: (bool, bool), drawer: bool| {
            let d = crate::qa::idiv(name)
                .absolute()
                .block_mouse_except_scroll()
                .on_drag(
                    ResizeDrag { tool, grab, drawer },
                    |_: &ResizeDrag, _, _, cx| cx.new(|_| NoGhost),
                );
            let e = gpui::px(-5.);
            let d = match grab {
                (true, false) => d.top_0().bottom_0().w(gpui::px(5.)).cursor_col_resize(),
                (false, true) => d.left_0().right_0().h(gpui::px(5.)).cursor_row_resize(),
                _ => d.size(gpui::px(10.)).cursor_nwse_resize(),
            };
            match name {
                "tool-grip-r" => d.right(e),
                "tool-grip-l" => d.left(e),
                "tool-grip-t" => d.top(e),
                "tool-grip-b" => d.bottom(e),
                "tool-grip-rb" => d.right(e).bottom(e),
                "tool-grip-lb" => d.left(e).bottom(e),
                "tool-grip-rt" => d.right(e).top(e),
                _ => d.left(e).top(e),
            }
        };
        let panel = div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .w_full()
            .flex_1()
            .min_h_0()
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .children(bar)
            .child(div().flex_1().min_h_0().child(body));
        let el = if tool.is_sheet() {
            let sheet = crate::qa::idiv("tool-sheet")
                .relative()
                .flex()
                .flex_col()
                .on_click(|_, _, cx| cx.stop_propagation())
                .max_w(gpui::relative(0.96))
                .max_h(gpui::relative(0.92))
                .child(panel.rounded(s(radius::L)))
                // Every edge and corner resizes the centered sheet.
                .child(grip("tool-grip-r", (true, false), false))
                .child(grip("tool-grip-l", (true, false), false))
                .child(grip("tool-grip-t", (false, true), false))
                .child(grip("tool-grip-b", (false, true), false))
                .child(grip("tool-grip-rb", (true, true), false))
                .child(grip("tool-grip-lb", (true, true), false))
                .child(grip("tool-grip-rt", (true, true), false))
                .child(grip("tool-grip-lt", (true, true), false));
            let sheet = match saved {
                // A remembered size (height 0: it fits its content).
                Some((sw, sh)) => {
                    let (fw, fh) = crate::window_size::fit_sheet((sw, sh.max(1.0)), avail);
                    sheet.w(s(fw)).when(sh > 0.0, |d| d.h(s(fh)))
                }
                None => sheet.w(s(w)).when_some(h, |d, h| d.h(gpui::relative(h))),
            };
            div()
                .id("tool-scrim")
                .absolute()
                .size_full()
                .top_0()
                .left_0()
                .occlude()
                .bg(gpui::black().opacity(0.4))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.close_tool(cx);
                }))
                .on_drag_move(cx.listener(
                    |this, e: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                        this.drag_tool_edge(e, window, cx)
                    },
                ))
                .child(sheet)
                .into_any_element()
        } else {
            let dw = crate::window_size::fit_drawer(saved.map_or(w, |(sw, _)| sw), avail.0);
            div()
                .id("tool-drawer")
                .absolute()
                .top(s(40.))
                .right_0()
                .bottom(s(26.))
                .w(s(dw))
                .flex()
                .flex_col()
                .occlude()
                .on_drag_move(cx.listener(
                    |this, e: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                        this.drag_tool_edge(e, window, cx)
                    },
                ))
                .child(panel)
                .child(grip("tool-grip-l", (true, false), true))
                .into_any_element()
        };
        Some(deferred(el).into_any_element())
    }
}
