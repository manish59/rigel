//! Mock servers window: serve the saved examples of the open collection (or an
//! imported spec) on loopback, watch every request arrive, and make the server
//! misbehave (latency, error status, dropped connection, slow or garbage body).
//!
//! An OpenAPI spec serves its response examples (or schema-generated bodies);
//! "Validate" then rejects requests that break the spec with `400` problem
//! details. "Record" sends the open collection once against the real API
//! (with the chosen environment) and saves each response as a redacted
//! example, so the mock can serve it offline.
//!
//! The server runs on the shared tokio runtime; this view reads its call log.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, IntoElement, PathPromptOptions, Subscription, Window, div,
};
use gpui_component::input::{InputEvent, InputState};
use rigel_engine::contract::ContractChecker;
use rigel_mock::{Call, Fault, FaultRule, Mock, RequestValidator, RouteInfo, Traffic};
use rigel_model::Collection;

use super::{field, kv, mono, section, td, th, thead};
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, empty_state_i, icon, method_label, tab, vscroll};

/// Calls shown in the table (the log itself keeps more).
const SHOWN: usize = 300;

/// Where the served examples come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The open collection.
    Collection,
    /// An imported spec or collection file (its file name).
    File(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Calls,
    Routes,
    Faults,
}

struct Loaded {
    collection: Arc<Collection>,
    dir: PathBuf,
}

struct Running {
    addr: SocketAddr,
    traffic: Arc<Traffic>,
    task: tokio::task::JoinHandle<()>,
}

/// The mock servers view; it outlives the window so the server keeps running.
pub struct MockView {
    root: Option<PathBuf>,
    source: Source,
    loaded: Option<Loaded>,
    routes: Vec<RouteInfo>,
    port: Entity<InputState>,
    running: Option<Running>,
    starting: bool,
    generation: u64,
    calls: Vec<Call>,
    last_seq: u64,
    selected: Option<u64>,
    tab: Tab,
    faults: Vec<FaultRule>,
    fault_kind: usize,
    fault_method: Entity<InputState>,
    fault_path: Entity<InputState>,
    fault_arg: Entity<InputState>,
    status: Option<String>,
    tz_offset_min: i32,
    /// Contract of the opened spec file, for request validation.
    spec: Option<Arc<dyn ContractChecker>>,
    /// Validate requests against `spec` when the server starts.
    validate: bool,
    /// Environment used by "Record" (`None`: no environment).
    record_env: Option<String>,
    recording: bool,
    _subs: Vec<Subscription>,
}

/// What a finished recording reports back.
struct RecordDone {
    collection: Collection,
    examples: usize,
    files: usize,
    warnings: Vec<String>,
}

/// Record `root` with environment `env`: run it, save the redacted examples.
/// Blocking: call from `spawn_blocking` on the shared runtime.
fn record_blocking(root: PathBuf, env: Option<String>) -> Result<RecordDone, String> {
    let mut collection = rigel_model::fs::load_collection(&root).map_err(|e| e.to_string())?;
    let environment = match &env {
        Some(name) => Some(
            collection
                .environment(name)
                .cloned()
                .ok_or_else(|| format!("no environment named {name:?}"))?,
        ),
        None => None,
    };
    let mut opts = rigel_engine::RunOptions {
        environment,
        base_dir: root.clone(),
        trust: crate::trust::WorkspaceTrust::open(&root).level(),
        ..Default::default()
    };
    // The policy guard and secret references, as Send has them (RIGEL-AUDIT-001).
    crate::panels::safety::apply_run_safety(&root, &collection.meta.name, &mut opts)
        .map_err(|e| format!("The safety policy could not load: {e}"))?;
    let runner = rigel_engine::Runner::default();
    let out = tokio::runtime::Handle::current().block_on(rigel_mock::record::record(
        &runner,
        &collection,
        opts,
    ));
    let changed = rigel_mock::record::apply(&mut collection, &out.recorded);
    for (_, item) in collection.flatten() {
        if changed.contains(&item.path) {
            rigel_model::fs::save_request(&root.join(&item.path), &item.request)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(RecordDone {
        examples: out.recorded.len(),
        files: changed.len(),
        warnings: out.warnings,
        collection,
    })
}

impl MockView {
    /// Create a stopped mock view. `tz_offset_min` is the local UTC offset.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Port")
                .default_value("4010")
        });
        let fault_method = cx.new(|cx| InputState::new(window, cx).placeholder("Any"));
        let fault_path =
            cx.new(|cx| InputState::new(window, cx).placeholder("/orders/*  (empty = every path)"));
        let fault_arg = cx.new(|cx| InputState::new(window, cx).placeholder("ms"));
        let subs = [&port, &fault_method, &fault_path, &fault_arg]
            .into_iter()
            .map(|i| {
                cx.subscribe(i, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            root: None,
            source: Source::Collection,
            loaded: None,
            routes: Vec::new(),
            port,
            running: None,
            starting: false,
            generation: 0,
            calls: Vec::new(),
            last_seq: 0,
            selected: None,
            tab: Tab::Calls,
            faults: Vec::new(),
            fault_kind: 0,
            fault_method,
            fault_path,
            fault_arg,
            status: None,
            tz_offset_min,
            spec: None,
            validate: false,
            record_env: None,
            recording: false,
            _subs: subs,
        }
    }

    /// True when the source is a spec, so requests can be validated against it.
    pub fn can_validate(&self) -> bool {
        self.spec.is_some()
    }

    /// True when requests will be (or are being) validated against the spec.
    pub fn validating(&self) -> bool {
        self.validate && self.spec.is_some()
    }

    /// Turn request validation on or off; applies on the next start.
    pub fn set_validate(&mut self, on: bool, cx: &mut Context<Self>) {
        self.validate = on;
        self.status = Some(if !self.can_validate() {
            "Open a spec file to validate requests against it".into()
        } else if self.running.is_some() {
            "Restart the server to apply".into()
        } else if on {
            "Requests that break the spec will get 400 problem details".into()
        } else {
            "Request validation off".into()
        });
        cx.notify();
    }

    /// Environment "Record" runs with.
    pub fn record_env(&self) -> Option<&str> {
        self.record_env.as_deref()
    }

    /// Choose the environment "Record" runs with.
    pub fn set_record_env(&mut self, env: Option<String>, cx: &mut Context<Self>) {
        self.record_env = env;
        cx.notify();
    }

    /// Step to the next environment of the loaded collection (then none).
    fn cycle_record_env(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = self
            .loaded
            .as_ref()
            .map(|l| {
                l.collection
                    .environments
                    .iter()
                    .map(|e| e.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let next = match &self.record_env {
            None => names.first().cloned(),
            Some(cur) => names
                .iter()
                .position(|n| n == cur)
                .and_then(|i| names.get(i + 1))
                .cloned(),
        };
        self.set_record_env(next, cx);
    }

    /// True while a recording runs.
    pub fn recording(&self) -> bool {
        self.recording
    }

    /// Send the open collection once against the real API and save every
    /// response as an example (credentials and detected secrets redacted).
    pub fn record(&mut self, cx: &mut Context<Self>) {
        if self.recording {
            return;
        }
        if self.running.is_some() {
            self.status = Some("Cannot record while the mock runs; stop it first".into());
            cx.notify();
            return;
        }
        let Some(root) = self.root.clone() else {
            self.status = Some("Cannot record: open a project first".into());
            cx.notify();
            return;
        };
        if self.source != Source::Collection {
            self.source = Source::Collection;
            self.spec = None;
        }
        let env = self.record_env.clone();
        self.recording = true;
        self.status = Some(match &env {
            Some(e) => format!("Recording with {e}…"),
            None => "Recording…".into(),
        });
        let job = runtime().spawn_blocking(move || {
            let res = record_blocking(root.clone(), env);
            res.map(|d| (d, root))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.recording = false;
                match res {
                    Ok((done, root)) => {
                        let mut msg = format!(
                            "Recorded {} example(s) in {} request(s)",
                            done.examples, done.files
                        );
                        if let Some(w) = done.warnings.first() {
                            msg.push_str(&format!(
                                "; {} not recorded (first: {w})",
                                done.warnings.len()
                            ));
                        }
                        if this.source == Source::Collection {
                            this.set_loaded(done.collection, root);
                        }
                        this.status = Some(msg);
                    }
                    Err(e) => this.status = Some(format!("Cannot record: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// True while the server is up.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// True once a collection or spec is loaded.
    pub fn loaded(&self) -> bool {
        self.loaded.is_some()
    }

    /// Fill the port field.
    pub fn set_port(&mut self, port: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.port
            .update(cx, |i, cx| i.set_value(port.to_string(), window, cx));
    }

    /// Fill the fault form: kind index, path and argument.
    pub fn set_fault_form(
        &mut self,
        kind: usize,
        path: &str,
        arg: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_fault_kind(kind, window, cx);
        self.fault_path
            .update(cx, |i, cx| i.set_value(path.to_owned(), window, cx));
        self.fault_arg
            .update(cx, |i, cx| i.set_value(arg.to_owned(), window, cx));
    }

    /// The base URL while running.
    pub fn base_url(&self) -> Option<String> {
        self.running.as_ref().map(|r| format!("http://{}", r.addr))
    }

    /// Calls received so far (newest last).
    pub fn calls(&self) -> &[Call] {
        &self.calls
    }

    /// Routes of the loaded examples.
    pub fn routes(&self) -> &[RouteInfo] {
        &self.routes
    }

    /// Fault rules in effect.
    pub fn faults(&self) -> &[FaultRule] {
        &self.faults
    }

    /// Last status line.
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// The open collection changed (or the window opened): reload the routes unless
    /// a spec file is the source or the server is running.
    pub fn set_context(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let changed = self.root != root;
        self.root = root;
        if self.source == Source::Collection
            && self.running.is_none()
            && (changed || self.loaded.is_none())
        {
            self.reload(cx);
        }
    }

    /// Switch back to the open collection and reload its examples.
    pub fn use_collection(&mut self, cx: &mut Context<Self>) {
        self.source = Source::Collection;
        self.spec = None;
        self.reload(cx);
    }

    /// Reload the collection's examples from disk.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.loaded = None;
            self.routes.clear();
            cx.notify();
            return;
        };
        let job = runtime().spawn_blocking(move || {
            rigel_model::fs::load_collection(&root)
                .map(|c| (c, root))
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.source != Source::Collection {
                    return;
                }
                match res {
                    Ok((c, dir)) => this.set_loaded(c, dir),
                    Err(e) => {
                        this.loaded = None;
                        this.routes.clear();
                        this.status = Some(format!("Cannot load the project: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_loaded(&mut self, collection: Collection, dir: PathBuf) {
        let mock = Mock::new(&collection, &dir);
        self.routes = mock.routes();
        self.loaded = Some(Loaded {
            collection: Arc::new(collection),
            dir,
        });
    }

    /// Screenshot runs: load `collection`, add a fault and start on a free port.
    pub(super) fn demo_load(
        &mut self,
        collection: Collection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source = Source::File("orders-api.yaml".into());
        self.set_loaded(collection, PathBuf::from("."));
        self.set_port(0, window, cx);
        if let Ok(f) = FaultRule::parse("POST /orders=latency:250") {
            self.faults.push(f);
        }
        self.start(cx);
    }

    /// Serve an imported file (OpenAPI, Postman, ...) instead of the open collection.
    pub fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load_file(path, false, cx);
    }

    /// "Mock server from file": load an OpenAPI spec, Postman collection, HAR file or
    /// collection directory (format detected) and start serving it at once.
    pub fn mock_from_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load_file(path, true, cx);
    }

    fn load_file(&mut self, path: PathBuf, then_start: bool, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let job = runtime().spawn_blocking(move || {
            let src = rigel_mock::source::load(&path)?;
            // OpenAPI: keep the contract for request validation.
            let contract = (src.kind == rigel_mock::source::Kind::OpenApi)
                .then(|| rigel_spec::contract::SpecContract::load(&path).ok())
                .flatten()
                .map(|c| Arc::new(c) as Arc<dyn ContractChecker>);
            Ok::<_, String>((src, contract))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok((src, contract)) => {
                        if this.running.is_some() {
                            this.stop(cx);
                        }
                        this.source = Source::File(name);
                        this.spec = contract;
                        let (kind, generated) = (src.kind.label(), src.generated.len());
                        this.set_loaded(src.collection, src.root);
                        let mut msg = format!("{kind}: {} route(s)", this.routes.len());
                        if generated > 0 {
                            msg.push_str(&format!(
                                ", {generated} without a saved response answer a generated 200"
                            ));
                        }
                        this.status = Some(msg);
                        if then_start {
                            this.tab = Tab::Routes;
                            this.start(cx);
                        }
                    }
                    Err(e) => this.status = Some(format!("Cannot open the file: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Mock from file".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.mock_from_file(p, cx)).ok();
            }
        })
        .detach();
    }

    /// Start serving on the port in the field.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() || self.starting {
            return;
        }
        let Some(l) = &self.loaded else {
            self.status = Some("Open a project or a spec first".into());
            cx.notify();
            return;
        };
        let port = match super::parse_port(self.port.read(cx).value().as_ref()) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        let mut mock = Mock::new(&l.collection, &l.dir);
        if mock.is_empty() {
            self.status = Some("The project has no saved examples to serve".into());
            cx.notify();
            return;
        }
        if self.validate
            && let Some(c) = &self.spec
        {
            mock = mock.with_validator(RequestValidator::new(c.clone()));
        }
        let validating = mock.validates();
        let traffic = mock.traffic();
        for f in &self.faults {
            traffic.add_fault(f.clone());
        }
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<SocketAddr, String>>();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = tx.clone();
        let task = runtime().spawn(async move {
            let res = rigel_mock::serve(mock, addr, move |a| {
                if let Some(t) = tx2.lock().ok().and_then(|mut g| g.take()) {
                    let _ = t.send(Ok(a));
                }
            })
            .await;
            if let Err(e) = res
                && let Some(t) = tx.lock().ok().and_then(|mut g| g.take())
            {
                let _ = t.send(Err(e.to_string()));
            }
        });
        self.starting = true;
        self.status = Some("Starting…".into());
        cx.spawn(async move |this, cx| {
            let res = rx.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.starting = false;
                match res {
                    Ok(addr) => {
                        this.generation += 1;
                        this.calls.clear();
                        this.last_seq = 0;
                        this.selected = None;
                        this.status = Some(if validating {
                            format!(
                                "Serving {} route(s), validating requests",
                                this.routes.len()
                            )
                        } else {
                            format!("Serving {} route(s)", this.routes.len())
                        });
                        this.running = Some(Running {
                            addr,
                            traffic,
                            task,
                        });
                        this.poll(cx);
                    }
                    Err(e) => {
                        task.abort();
                        this.status = Some(format!("Cannot start: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Stop the server; the calls stay listed.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.running.take() {
            r.task.abort();
            self.generation += 1;
            self.status = Some("Stopped".into());
            cx.notify();
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                match this.update(cx, |t, cx| t.sync(generation, cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Pull new calls from the server; false once this poll loop is stale.
    fn sync(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.generation {
            return false;
        }
        let Some(r) = &self.running else {
            return false;
        };
        let fresh = r.traffic.calls_after(self.last_seq);
        if !fresh.is_empty() {
            self.last_seq = fresh.last().map_or(self.last_seq, |c| c.seq);
            self.calls.extend(fresh);
            if self.calls.len() > 2000 {
                self.calls.drain(..self.calls.len() - 2000);
            }
            cx.notify();
        }
        true
    }

    fn clear_calls(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.running {
            r.traffic.clear_calls();
        }
        self.calls.clear();
        self.selected = None;
        cx.notify();
    }

    /// Add the fault described by the form fields.
    pub fn add_fault(&mut self, cx: &mut Context<Self>) {
        let method = self
            .fault_method
            .read(cx)
            .value()
            .trim()
            .to_ascii_uppercase();
        let path = self.fault_path.read(cx).value().trim().to_owned();
        let arg = self.fault_arg.read(cx).value().trim().to_owned();
        let num = |what: &str| {
            arg.parse::<u64>()
                .map_err(|_| format!("{what}: enter a number"))
        };
        let fault = match self.fault_kind {
            0 => num("Latency (ms)").map(|n| Fault::Latency(Duration::from_millis(n))),
            1 => num("Status")
                .and_then(|n| {
                    if (100..=599).contains(&n) {
                        Ok(n as u16)
                    } else {
                        Err("Status must be 100-599".to_owned())
                    }
                })
                .map(Fault::Status),
            2 => Ok(Fault::Drop),
            3 => num("Pause per chunk (ms)").map(|n| Fault::SlowBody(Duration::from_millis(n))),
            _ => Ok(Fault::Garbage),
        };
        match fault {
            Ok(fault) => {
                let rule = FaultRule {
                    method: (!method.is_empty()).then_some(method),
                    path: (!path.is_empty()).then_some(path),
                    fault,
                    times: None,
                };
                if let Some(r) = &self.running {
                    r.traffic.add_fault(rule.clone());
                }
                self.status = Some(format!("Fault added: {}", rule.describe()));
                self.faults.push(rule);
            }
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }

    fn remove_fault(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.faults.len() {
            self.faults.remove(ix);
            self.push_faults();
            cx.notify();
        }
    }

    fn clear_faults(&mut self, cx: &mut Context<Self>) {
        self.faults.clear();
        self.push_faults();
        cx.notify();
    }

    fn push_faults(&self) {
        if let Some(r) = &self.running {
            r.traffic.clear_faults();
            for f in &self.faults {
                r.traffic.add_fault(f.clone());
            }
        }
    }

    fn set_fault_kind(&mut self, kind: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.fault_kind = kind;
        let ph = match kind {
            0 => "ms",
            1 => "status code",
            3 => "ms per chunk",
            _ => "",
        };
        self.fault_arg
            .update(cx, |i, cx| i.set_placeholder(ph, window, cx));
        cx.notify();
    }

    // ---- rendering -------------------------------------------------------------

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let running = self.running.is_some();
        let toggle = if running {
            button(
                "mock-stop",
                "Stop",
                Some("circle-stop"),
                BtnKind::Secondary,
                BtnSize::Md,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            button(
                "mock-start",
                "Start",
                Some("play"),
                BtnKind::Primary,
                BtnSize::Md,
                self.starting,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let source = match &self.source {
            Source::Collection => self
                .root
                .as_ref()
                .and_then(|r| r.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "No folder".into()),
            Source::File(n) => n.clone(),
        };
        let url = self.base_url();
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(48.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(toggle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("PORT"),
                    )
                    .child(field(&self.port, 72., p).debug_selector(|| "mock-port".into())),
            )
            .child(match url {
                Some(u) => {
                    let u2 = u.clone();
                    div()
                        .id("mock-url")
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .h(s(24.))
                        .px(s(8.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.ok).opacity(0.12))
                        .text_color(p.c(p.ok))
                        .text_size(s(font::S))
                        .font_family(font::MONO)
                        .cursor_pointer()
                        .tooltip(crate::ui::tip("Copy the base URL"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(u2.clone()));
                            this.status = Some("Base URL copied".into());
                            cx.notify();
                        }))
                        .child(icon("copy", 12., p.c(p.ok)))
                        .child(u)
                        .into_any_element()
                }
                None => div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("loopback only")
                    .into_any_element(),
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(icon("flask-conical", 13., p.c(p.faint)))
                    .child(source),
            )
            .children(self.spec.is_some().then(|| {
                let on = self.validate;
                div()
                    .id("mock-validate")
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .cursor_pointer()
                    .tooltip(crate::ui::tip(
                        "Reject requests that break the spec with 400 problem details",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_validate(!on, cx)))
                    .child(crate::ui::switch("mock-validate-switch", on, p))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child("Validate"),
                    )
            }))
            .child(
                button(
                    "mock-record-env",
                    self.record_env.as_deref().unwrap_or("No environment"),
                    Some("layers"),
                    BtnKind::Ghost,
                    BtnSize::Md,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(
                    "Environment used when recording (click for the next one)",
                ))
                .on_click(cx.listener(|this, _, _, cx| this.cycle_record_env(cx))),
            )
            .child(
                button(
                    "mock-record",
                    "Record",
                    Some("circle-dot"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    self.recording,
                    p,
                )
                .tooltip(crate::ui::tip(
                    "Send the project once to the real API and save each response as an example (secrets redacted)",
                ))
                .on_click(cx.listener(|this, _, _, cx| this.record(cx))),
            )
            .child(
                button(
                    "mock-open",
                    "Mock from file…",
                    Some("file-plus"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(
                    "Serve an OpenAPI spec, Postman collection, HAR file or folder",
                ))
                .on_click(cx.listener(|this, _, _, cx| this.pick_file(cx))),
            )
            .child(
                button(
                    "mock-reload",
                    "",
                    Some("refresh-cw"),
                    BtnKind::Ghost,
                    BtnSize::Md,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip("Reload the project's examples"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.running.is_none() {
                        this.use_collection(cx)
                    }
                })),
            )
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut row = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(4.))
            .px(s(10.))
            .h(s(34.))
            .border_b_1()
            .border_color(p.c(p.hairline));
        for (ix, (t, name, n)) in [
            (Tab::Calls, "Requests", self.calls.len()),
            (Tab::Routes, "Routes", self.routes.len()),
            (Tab::Faults, "Fault injection", self.faults.len()),
        ]
        .into_iter()
        .enumerate()
        {
            row = row.child(
                tab(("mock-tab", ix), name, self.tab == t, Some(n), p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.tab = t;
                        cx.notify();
                    },
                )),
            );
        }
        row.child(div().flex_1()).child(
            div()
                .text_size(s(font::S))
                .text_color(
                    if self.status.as_deref().is_some_and(crate::ui::is_error_msg) {
                        p.c(p.err)
                    } else {
                        p.c(p.muted)
                    },
                )
                .child(self.status.clone().unwrap_or_default()),
        )
    }

    fn calls_tab(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        if self.calls.is_empty() {
            let (t, sub) = if self.running.is_some() {
                (
                    "Waiting for requests",
                    "Point the app under test at the base URL above. Every request appears here as it arrives.",
                )
            } else if self.loaded.is_none() {
                (
                    "Nothing to serve",
                    "Open a project with saved examples, or use Mock from file (OpenAPI, Postman, HAR), then start the server.",
                )
            } else {
                (
                    "Server stopped",
                    "Start the server to serve the saved examples on loopback.",
                )
            };
            return empty_state_i("flask-conical", t, sub, None, p).into_any_element();
        }
        let tz = self.tz_offset_min;
        let mut rows = div().flex().flex_col().w_full();
        for c in self.calls.iter().rev().take(SHOWN) {
            let on = self.selected == Some(c.seq);
            let seq = c.seq;
            let status_col = if c.status == 0 {
                p.err
            } else {
                p.status(c.status)
            };
            let route = c.matched.clone().unwrap_or_else(|| "no match".into());
            rows = rows.child(
                div()
                    .id(("mock-call", c.seq as usize))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(s(crate::theme::row_h()))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(seq);
                        cx.notify();
                    }))
                    .child(td(super::clock_s(c.at_ms, tz), Some(66.), p.c(p.faint)))
                    .child(
                        div()
                            .w(s(60.))
                            .flex_none()
                            .px(s(6.))
                            .child(method_label(&c.method, p, 48.)),
                    )
                    .child(td(c.path.clone(), None, p.c(p.text)))
                    .child(td(
                        c.fault.clone().unwrap_or_default(),
                        Some(120.),
                        p.c(p.warn),
                    ))
                    .child(td(route, Some(170.), p.c(p.muted)))
                    .child(td(
                        if c.status == 0 {
                            "dropped".to_owned()
                        } else {
                            c.status.to_string()
                        },
                        Some(60.),
                        p.c(status_col),
                    )),
            );
        }
        let table = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                thead(p)
                    .child(th("Time", Some(66.), p))
                    .child(th("Method", Some(60.), p))
                    .child(th("Path", None, p))
                    .child(th("Fault", Some(120.), p))
                    .child(th("Route", Some(170.), p))
                    .child(th("Status", Some(60.), p)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("mock-calls", window, cx, rows)),
            );
        let detail = self
            .selected
            .and_then(|id| self.calls.iter().find(|c| c.seq == id))
            .map(|c| self.call_detail(c, p));
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(table)
            .children(detail)
            .into_any_element()
    }

    fn call_detail(&self, c: &Call, p: crate::theme::Palette) -> gpui::AnyElement {
        let mut col = div()
            .id("mock-detail")
            .flex()
            .flex_col()
            .flex_none()
            .w(s(340.))
            .gap(s(6.))
            .p(s(14.))
            .overflow_y_scroll()
            .border_l_1()
            .border_color(p.c(p.hairline))
            .child(section("Request", p))
            .child(mono(c.label(), p))
            .child(kv(
                "Matched",
                c.matched
                    .clone()
                    .unwrap_or_else(|| "no example matched (404)".into()),
                p,
            ))
            .child(kv(
                "Status",
                if c.status == 0 {
                    "connection dropped".to_owned()
                } else {
                    c.status.to_string()
                },
                p,
            ));
        if let Some(f) = &c.fault {
            col = col.child(kv("Fault", f.clone(), p));
        }
        col = col.child(section("Headers", p));
        for (k, v) in &c.headers {
            col = col.child(
                div()
                    .flex_none()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.muted))
                    .child(format!("{k}: {v}")),
            );
        }
        col = col.child(section("Body", p)).child(mono(
            if c.body.is_empty() {
                "(empty)".to_owned()
            } else {
                c.body.clone()
            },
            p,
        ));
        col.into_any_element()
    }

    fn routes_tab(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        if self.routes.is_empty() {
            return empty_state_i(
                "flask-conical",
                "No routes",
                "Routes come from the saved examples of your requests. Record them from the real API, save a response as an example, or open an OpenAPI spec.",
                None,
                p,
            )
            .into_any_element();
        }
        let mut rows = div().flex().flex_col().w_full();
        for (ix, r) in self.routes.iter().enumerate() {
            rows = rows.child(
                div()
                    .id(("mock-route", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(s(crate::theme::row_h()))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(
                        div()
                            .w(s(64.))
                            .flex_none()
                            .px(s(6.))
                            .child(method_label(&r.method, p, 52.)),
                    )
                    .child(td(r.path.clone(), None, p.c(p.text)))
                    .child(td(r.request.clone(), Some(190.), p.c(p.muted)))
                    .child(td(r.example.clone(), Some(150.), p.c(p.muted)))
                    .child(
                        div()
                            .w(s(60.))
                            .flex_none()
                            .px(s(6.))
                            .child(badge(r.status.to_string(), p.c(p.status(r.status)))),
                    )
                    .child(td(
                        r.delay_ms.map_or(String::new(), |d| format!("{d} ms")),
                        Some(70.),
                        p.c(p.faint),
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                thead(p)
                    .child(th("Method", Some(64.), p))
                    .child(th("Path", None, p))
                    .child(th("Request", Some(190.), p))
                    .child(th("Example", Some(150.), p))
                    .child(th("Status", Some(60.), p))
                    .child(th("Delay", Some(70.), p)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("mock-routes", window, cx, rows)),
            )
            .into_any_element()
    }

    fn faults_tab(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        let this = cx.entity();
        let kinds = [
            "Latency",
            "Status",
            "Dropped connection",
            "Slow body",
            "Garbage body",
        ];
        let hint = match self.fault_kind {
            0 => "Wait this long, then answer normally.",
            1 => "Answer with this status and an empty body instead of the example.",
            2 => "Close the connection without a complete response.",
            3 => "Send the example body in small chunks with this pause between them.",
            _ => "Answer 200 with a body that is not valid for any content type.",
        };
        let needs_arg = matches!(self.fault_kind, 0 | 1 | 3);
        let form = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(8.))
            .p(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(section("Add a fault", p))
            .child(crate::ui::segmented(
                "mock-fault-kind",
                &kinds,
                self.fault_kind,
                p,
                {
                    let this = this.clone();
                    move |ix, w, app| {
                        this.update(app, |t, cx| t.set_fault_kind(ix, w, cx));
                    }
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(field(&self.fault_method, 84., p))
                    .child(
                        super::field_flex(&self.fault_path, p)
                            .debug_selector(|| "mock-fault-path".into()),
                    )
                    .children(needs_arg.then(|| {
                        field(&self.fault_arg, 110., p).debug_selector(|| "mock-fault-arg".into())
                    }))
                    .child(
                        button(
                            "mock-fault-add",
                            "Add fault",
                            Some("plus"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.add_fault(cx))),
                    ),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!(
                        "{hint} Method and path are optional; a path may end in * or use :param."
                    )),
            );
        let list: gpui::AnyElement = if self.faults.is_empty() {
            empty_state_i(
                "zap",
                "No faults",
                "Add a fault to see how the app under test copes with a slow, failing or broken server. Faults apply to new requests at once.",
                None,
                p,
            )
            .into_any_element()
        } else {
            let mut rows = div().flex().flex_col().w_full();
            for (ix, f) in self.faults.iter().enumerate() {
                rows = rows.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(8.))
                        .h(s(crate::theme::row_h() + 4.))
                        .px(s(14.))
                        .border_b_1()
                        .border_color(p.c(p.hairline))
                        .child(icon("zap", 13., p.c(p.warn)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(f.describe()),
                        )
                        .child(
                            button(
                                ("mock-fault-del", ix),
                                "",
                                Some("trash-2"),
                                BtnKind::Ghost,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .tooltip(crate::ui::tip("Remove this fault"))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_fault(ix, cx))),
                        ),
                );
            }
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .h(s(32.))
                        .px(s(14.))
                        .child(section("Active faults", p))
                        .child(div().flex_1())
                        .child(
                            button(
                                "mock-fault-clear",
                                "Clear all",
                                None,
                                BtnKind::Ghost,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.clear_faults(cx))),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(vscroll("mock-faults", window, cx, rows)),
                )
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(form)
            .child(list)
            .into_any_element()
    }
}

impl Render for MockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body = match self.tab {
            Tab::Calls => self.calls_tab(window, cx),
            Tab::Routes => self.routes_tab(window, cx),
            Tab::Faults => self.faults_tab(window, cx),
        };
        let clear = (self.tab == Tab::Calls && !self.calls.is_empty()).then(|| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .px(s(14.))
                .py(s(6.))
                .border_t_1()
                .border_color(p.c(p.hairline))
                .child(
                    button(
                        "mock-clear",
                        "Clear log",
                        Some("trash-2"),
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.clear_calls(cx))),
                )
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(self.toolbar(cx))
            .child(self.tabs(cx))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .children(clear)
    }
}
