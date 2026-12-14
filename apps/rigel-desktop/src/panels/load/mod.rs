//! Load test window: profile form on the left, live results on the right.
//!
//! The run uses the engine's load executor (`rigel_engine::load`), which drives
//! the normal runner from many virtual users, so auth, variables, scripts and
//! the connection pool behave as in a regular run. State and logic live here;
//! rendering is in `view.rs` and the charts in `chart.rs`.

mod chart;
mod view;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, SharedString, Window};
use gpui_component::input::InputState;
use rigel_engine::HttpClient;
use rigel_engine::Trust;
use rigel_engine::load::{self, LiveStats, LoadReport, LoadSpec, store};
use rigel_engine::run_store;
use rigel_engine::runner::{RunOptions, Runner};
use rigel_model::Collection;
use rigel_model::load::{Executor, LoadProfile, Stage, ThresholdSpec};
use rigel_model::run_config::RunConfig;
use rigel_script::Engines;

use crate::exec::runtime;
use crate::panels::runs::{PickItem, pick_items};

/// What the window needs to know about the open collection.
#[derive(Debug, Clone)]
pub struct LoadContext {
    /// Collection root.
    pub root: PathBuf,
    /// Workspace trust level.
    pub trust: Trust,
    /// Environment active in the app; the default for a new profile.
    pub env_name: Option<String>,
}

/// Left column tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The profile form.
    Profile,
    /// Past load runs.
    Past,
}

/// Which inline list is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    /// What to load.
    Target,
    /// Environment.
    Env,
    /// The per-user setup step.
    Setup,
    /// Saved profiles.
    Profiles,
}

/// A stage row of the form.
pub struct StageRow {
    /// Duration text (`30s`).
    pub dur: Entity<InputState>,
    /// Target level.
    pub target: Entity<InputState>,
}

/// A threshold row of the form.
pub struct ThrRow {
    /// Rule text (`p95<300ms`).
    pub expr: Entity<InputState>,
    /// Abort the run when it fails.
    pub abort: bool,
}

/// A request or folder path the next "Load test" open should preselect
/// (set by the Runner chip, taken by [`take_preselect`]).
static PRESELECT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Ask the next Load test window to preselect `target` (`None` clears it).
pub fn preselect(target: Option<String>) {
    *PRESELECT.lock().unwrap_or_else(|e| e.into_inner()) = target;
}

/// The preselected path, once.
pub fn take_preselect() -> Option<String> {
    PRESELECT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The text inputs of the form.
pub struct Fields {
    /// Profile name.
    pub name: Entity<InputState>,
    /// Virtual users.
    pub vus: Entity<InputState>,
    /// Duration.
    pub duration: Entity<InputState>,
    /// Iterations.
    pub iterations: Entity<InputState>,
    /// Arrival rate per second.
    pub rate: Entity<InputState>,
    /// Most journeys in flight.
    pub max_vus: Entity<InputState>,
    /// Think time.
    pub think: Entity<InputState>,
    /// Data file.
    pub data: Entity<InputState>,
    /// Seed.
    pub seed: Entity<InputState>,
    /// Worker threads (0: one per core).
    pub workers: Entity<InputState>,
    /// Hard cap on virtual users.
    pub cap_vus: Entity<InputState>,
    /// Hard cap on the arrival rate.
    pub cap_rate: Entity<InputState>,
}

/// A non-local run waiting for the user's confirmation.
pub struct Confirm {
    /// Hosts that need it.
    pub hosts: Vec<String>,
    /// Peak level.
    pub peak: f64,
    /// Open model (journeys per second) or closed (users).
    pub open_model: bool,
    /// The profile to run.
    pub profile: LoadProfile,
    /// The user chose to start despite unset variables.
    pub skip_missing: bool,
}

/// Variables the load target uses that would be empty in the run, found
/// before starting (BUG-006: `{{token}}` set only by a login elsewhere).
pub struct Missing {
    /// The variable names.
    pub names: Vec<String>,
    /// The profile that was about to run ("Start anyway" runs it).
    pub profile: LoadProfile,
}

/// Why a load run did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepError {
    /// The profile, its environment or its data file is wrong.
    Invalid(String),
    /// Variables the target uses would be empty.
    Missing(Vec<String>),
}

/// A load run made ready off the UI thread.
pub struct Prepared {
    /// The run options: environment with personal values and secrets filled.
    pub opts: RunOptions,
    /// Data rows.
    pub data: Vec<rigel_script::VarMap>,
    /// Hosts and the confirmation they need.
    pub pre: load::Preflight,
}

/// Build the run options for `profile` as the Runner does (ADR 0030): the
/// environment file, its `.local/` personal values and its keychain secrets.
/// Then validate the profile and, unless `skip_missing`, stop when a variable
/// the target (or its setup step) uses would be empty. Blocking (keychain, files).
pub fn prepare(
    ctx: &LoadContext,
    collection: &Collection,
    profile: &LoadProfile,
    skip_missing: bool,
) -> Result<Prepared, PrepError> {
    let mut opts = RunOptions {
        base_dir: ctx.root.clone(),
        allowed_outside_files: crate::outside_files::allowed(&ctx.root),
        trust: ctx.trust,
        ..RunOptions::default()
    };
    let cfg = RunConfig {
        environment: profile.environment.clone(),
        data_file: profile.data_file.clone(),
        ..RunConfig::default()
    };
    run_store::apply_config(&cfg, collection, &ctx.root, &mut opts).map_err(PrepError::Invalid)?;
    // Secret values from the keychain and the personal overlay, as Send and the Runner.
    crate::panels::env::host::fill_run_secrets(&ctx.root, &mut opts);
    // The policy guard and secret references, as Send has them (RIGEL-AUDIT-001).
    crate::panels::safety::apply_run_safety(&ctx.root, &collection.meta.name, &mut opts)
        .map_err(|e| PrepError::Invalid(format!("The safety policy could not load: {e}")))?;
    let data = std::mem::take(&mut opts.data);
    let pre = load::preflight(collection, &opts, profile).map_err(PrepError::Invalid)?;
    if !skip_missing {
        let names = load::unresolved_variables(collection, &opts, profile, &data);
        if !names.is_empty() {
            return Err(PrepError::Missing(names));
        }
    }
    Ok(Prepared { opts, data, pre })
}

/// The sentence for variables that would be empty in a load run.
pub fn missing_message(names: &[String], has_setup: bool) -> String {
    let list = names
        .iter()
        .map(|n| format!("{{{{{n}}}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    let (verb, it) = if names.len() == 1 {
        ("has", "it")
    } else {
        ("have", "them")
    };
    if has_setup {
        format!(
            "{list} {verb} no value in this load test and the setup step does not set {it}. \
             Pick a setup step that does (e.g. the login), or give {it} a value in the environment."
        )
    } else {
        format!(
            "{list} {verb} no value in this load test: only a request elsewhere sets {it} \
             (a login?). Add a setup step that runs it once per virtual user, or give {it} a \
             value in the environment."
        )
    }
}

/// A run in progress.
pub struct Running {
    /// Bumped per run so a stale task cannot write into a newer one.
    pub id: u64,
    /// Set to stop gracefully.
    pub cancel: Arc<AtomicBool>,
    /// Stop was requested.
    pub stopping: bool,
}

enum Msg {
    Progress(Box<LiveStats>),
    Done(Box<LoadReport>),
    Error(String),
}

/// The load test window.
pub struct LoadView {
    pub(crate) ctx: Option<LoadContext>,
    pub(crate) collection: Option<Arc<Collection>>,
    pub(crate) env_names: Vec<String>,
    pub(crate) targets: Vec<PickItem>,
    pub(crate) profiles: Vec<(PathBuf, LoadProfile)>,
    /// Profile files that did not parse, with the reason (shown under Saved).
    pub(crate) broken: Vec<String>,
    pub(crate) past: Vec<store::Entry>,
    pub(crate) fields: Fields,
    /// The profile last applied to the form: source of the fields the form has no input
    /// for (`allow_hosts`, `description`, `timeout_ms`, `grace`), so Run and Save keep them.
    pub(crate) base: LoadProfile,
    pub(crate) executor: Executor,
    pub(crate) target: String,
    /// Setup step path (empty: none).
    pub(crate) setup: String,
    pub(crate) env: Option<String>,
    pub(crate) stages: Vec<StageRow>,
    pub(crate) thresholds: Vec<ThrRow>,
    pub(crate) side: Side,
    pub(crate) picker: Option<Picker>,
    pub(crate) running: Option<Running>,
    pub(crate) live: Option<LiveStats>,
    pub(crate) report: Option<LoadReport>,
    pub(crate) viewing_past: bool,
    pub(crate) confirm: Option<Confirm>,
    /// Unset variables found before starting.
    pub(crate) missing: Option<Missing>,
    /// Getting a run ready (secrets, checks) off the UI thread.
    pub(crate) preparing: bool,
    pub(crate) note: Option<SharedString>,
    pub(crate) planned_secs: usize,
    /// Top error whose examples are expanded (by key).
    pub(crate) open_error: Option<String>,
    /// Error-log entry of the note, when the note is an error.
    pub(crate) note_err: Option<u64>,
    /// Name of the collection's project (ADR 0030), shown as `<project> / <env>`.
    pub(crate) project: Option<String>,
    next_id: u64,
}

fn input(
    window: &mut Window,
    cx: &mut Context<LoadView>,
    ph: &'static str,
    val: &str,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut st = InputState::new(window, cx).placeholder(ph);
        st.set_value(val.to_owned(), window, cx);
        st
    })
}

fn text(e: &Entity<InputState>, cx: &Context<LoadView>) -> String {
    e.read(cx).value().trim().to_owned()
}

fn set(e: &Entity<InputState>, v: &str, window: &mut Window, cx: &mut Context<LoadView>) {
    e.update(cx, |st, cx| st.set_value(v.to_owned(), window, cx));
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        v.to_string()
    }
}

impl LoadView {
    /// An empty window; call [`open`](Self::open) to point it at a collection.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let d = LoadProfile::default();
        let fields = Fields {
            name: input(window, cx, "Profile name", "Load test"),
            vus: input(window, cx, "10", &d.vus.to_string()),
            duration: input(window, cx, "30s", &d.duration),
            iterations: input(window, cx, "100", "100"),
            rate: input(window, cx, "10", &num(d.rate)),
            max_vus: input(window, cx, "100", &d.max_vus.to_string()),
            think: input(window, cx, "none, 250ms or 100ms-1s", ""),
            data: input(window, cx, "data/users.csv (optional)", ""),
            seed: input(window, cx, "random", ""),
            workers: input(window, cx, "0", &d.workers.to_string()),
            cap_vus: input(window, cx, "1000", &d.cap_vus.to_string()),
            cap_rate: input(window, cx, "1000", &num(d.cap_rate)),
        };
        Self {
            ctx: None,
            collection: None,
            env_names: Vec::new(),
            targets: Vec::new(),
            profiles: Vec::new(),
            broken: Vec::new(),
            past: Vec::new(),
            fields,
            base: LoadProfile::default(),
            executor: Executor::Vus,
            target: String::new(),
            setup: String::new(),
            env: None,
            stages: Vec::new(),
            thresholds: Vec::new(),
            side: Side::Profile,
            picker: None,
            running: None,
            live: None,
            report: None,
            viewing_past: false,
            confirm: None,
            missing: None,
            preparing: false,
            note: None,
            planned_secs: 30,
            next_id: 0,
            open_error: None,
            note_err: None,
            project: None,
        }
    }

    /// Point the window at a collection (optionally preselecting a request or
    /// folder) and load profiles and past runs in the background.
    pub fn open(
        &mut self,
        ctx: LoadContext,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.ctx.as_ref().map(|c| &c.root) != Some(&ctx.root);
        if changed && self.running.is_none() {
            self.live = None;
            self.report = None;
            self.viewing_past = false;
            self.env = ctx.env_name.clone();
            self.target.clear();
            self.setup.clear();
            // Settings the form does not show (allow_hosts, timeouts) belong to the
            // previous collection's profile: never carry them into another collection.
            self.base = LoadProfile::default();
        } else if self.env.is_none() {
            self.env = ctx.env_name.clone();
        }
        self.ctx = Some(ctx.clone());
        if let Some(t) = target {
            self.target = t;
        }
        self.picker = None;
        self.confirm = None;
        self.missing = None;
        let root = ctx.root;
        let job = runtime().spawn_blocking(move || {
            let mut profiles = Vec::new();
            let mut broken = Vec::new();
            for (path, r) in rigel_model::load::list_profiles_with_errors(&root) {
                match r {
                    Ok(p) => profiles.push((path, p)),
                    Err(e) => broken.push(e.to_string()),
                }
            }
            let past = store::list(&root, 30);
            let collection = rigel_model::fs::load_collection(&root).ok();
            let project = rigel_engine::scope::project_name(&root);
            (profiles, broken, past, collection, project)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok((profiles, broken, past, collection, project)) = job.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.project = Some(project);
                this.profiles = profiles;
                this.broken = broken;
                this.past = past;
                if let Some(c) = collection {
                    this.env_names = c.environments.iter().map(|e| e.name.clone()).collect();
                    // Always an environment (ADR 0030): the project's selected one, else the
                    // first.
                    if this
                        .env
                        .as_ref()
                        .is_none_or(|e| !this.env_names.contains(e))
                    {
                        this.env = this.env_names.first().cloned();
                    }
                    this.targets = pick_items(&c.root);
                    this.collection = Some(Arc::new(c));
                }
                // Screenshot runs: `RIGEL_DEMO_LOAD=<vus>` starts a short run.
                if let Ok(v) = std::env::var("RIGEL_DEMO_LOAD")
                    && this.running.is_none()
                    && this.report.is_none()
                {
                    set(&this.fields.vus, &v, window, cx);
                    set(&this.fields.duration, "20s", window, cx);
                    set(&this.fields.think, "20ms-150ms", window, cx);
                    this.add_threshold("p95<300ms", window, cx);
                    this.add_threshold("error_rate<1%", window, cx);
                    this.start(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn note(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        let msg: SharedString = msg.into();
        self.note_err = crate::ui::is_error_msg(&msg).then(|| {
            crate::widgets::errors::record(
                cx,
                crate::widgets::errors::Source::Load,
                &msg,
                "load test",
            )
        });
        self.note = Some(msg);
        cx.notify();
    }

    // ---- form <-> profile -----------------------------------------------------

    /// Read the form into a profile.
    pub fn read_profile(&self, cx: &Context<Self>) -> Result<LoadProfile, String> {
        let f = &self.fields;
        let int = |e: &Entity<InputState>, what: &str| -> Result<u32, String> {
            text(e, cx)
                .parse::<u32>()
                .map_err(|_| format!("{what} must be a whole number"))
        };
        let mut p = LoadProfile {
            name: text(&f.name, cx),
            executor: self.executor,
            environment: self.env.clone(),
            stages: Vec::new(),
            thresholds: Vec::new(),
            seed: None,
            ..self.base.clone()
        };
        if p.name.is_empty() {
            p.name = "Load test".into();
        }
        p.target.path = self.target.clone();
        p.setup = self.setup.clone();
        match self.executor {
            Executor::Vus => {
                p.vus = int(&f.vus, "Virtual users")?;
                p.duration = text(&f.duration, cx);
            }
            Executor::Iterations => {
                p.vus = int(&f.vus, "Virtual users")?;
                p.iterations = int(&f.iterations, "Iterations")?;
            }
            Executor::ArrivalRate => {
                p.rate = text(&f.rate, cx)
                    .trim_end_matches("/s")
                    .parse()
                    .map_err(|_| "Rate must be a number".to_owned())?;
                p.max_vus = int(&f.max_vus, "Max VUs")?;
                p.duration = text(&f.duration, cx);
            }
        }
        if self.executor != Executor::Iterations {
            for r in &self.stages {
                p.stages.push(Stage {
                    duration: text(&r.dur, cx),
                    target: text(&r.target, cx)
                        .parse()
                        .map_err(|_| "A stage target must be a number".to_owned())?,
                });
            }
        }
        p.workers = int(&f.workers, "Workers")?;
        p.cap_vus = int(&f.cap_vus, "Max users cap")?;
        p.cap_rate = text(&f.cap_rate, cx)
            .parse()
            .map_err(|_| "Max rate cap must be a number".to_owned())?;
        p.think = text(&f.think, cx);
        let data = text(&f.data, cx);
        p.data_file = (!data.is_empty()).then_some(data);
        let seed = text(&f.seed, cx);
        if !seed.is_empty() {
            p.seed = Some(
                seed.parse::<u64>()
                    .map_err(|_| "Seed must be a whole number".to_owned())?,
            );
        }
        for t in &self.thresholds {
            let e = text(&t.expr, cx);
            if !e.is_empty() {
                p.thresholds.push(ThresholdSpec {
                    expr: e,
                    abort: t.abort,
                });
            }
        }
        Ok(p)
    }

    /// Fill the form from a profile.
    pub fn apply_profile(&mut self, p: &LoadProfile, window: &mut Window, cx: &mut Context<Self>) {
        self.base = p.clone();
        let f = &self.fields;
        set(&f.name, &p.name, window, cx);
        set(&f.vus, &p.vus.to_string(), window, cx);
        set(&f.duration, &p.duration, window, cx);
        set(&f.iterations, &p.iterations.max(1).to_string(), window, cx);
        set(&f.rate, &num(p.rate), window, cx);
        set(&f.max_vus, &p.max_vus.to_string(), window, cx);
        set(&f.workers, &p.workers.to_string(), window, cx);
        set(&f.cap_vus, &p.cap_vus.to_string(), window, cx);
        set(&f.cap_rate, &num(p.cap_rate), window, cx);
        set(&f.think, &p.think, window, cx);
        set(&f.data, p.data_file.as_deref().unwrap_or(""), window, cx);
        set(
            &f.seed,
            &p.seed.map(|s| s.to_string()).unwrap_or_default(),
            window,
            cx,
        );
        self.executor = p.executor;
        self.target = p.target.path.clone();
        self.setup = p.setup.clone();
        self.env = p.environment.clone().or_else(|| self.env.clone());
        self.stages = p
            .stages
            .iter()
            .map(|s| self.stage_row(&s.duration, &num(s.target), window, cx))
            .collect();
        self.thresholds = p
            .thresholds
            .iter()
            .map(|t| self.thr_row(&t.expr, t.abort, window, cx))
            .collect();
        cx.notify();
    }

    fn stage_row(
        &self,
        dur: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> StageRow {
        StageRow {
            dur: input(window, cx, "30s", dur),
            target: input(window, cx, "50", target),
        }
    }

    fn thr_row(
        &self,
        expr: &str,
        abort: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ThrRow {
        ThrRow {
            expr: input(window, cx, "p95<300ms", expr),
            abort,
        }
    }

    pub(crate) fn add_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.stages.last().map(|r| text(&r.target, cx));
        let row = self.stage_row("30s", &last.unwrap_or_else(|| "20".into()), window, cx);
        self.stages.push(row);
        cx.notify();
    }

    pub(crate) fn add_threshold(
        &mut self,
        expr: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = self.thr_row(expr, false, window, cx);
        self.thresholds.push(row);
        cx.notify();
    }

    // ---- profiles --------------------------------------------------------------

    pub(crate) fn save_profile(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        let profile = match self.read_profile(cx) {
            Ok(p) => p,
            Err(e) => return self.note(e, cx),
        };
        if let Err(e) = profile.validate() {
            return self.note(e, cx);
        }
        let job = runtime().spawn_blocking(move || {
            rigel_model::load::save_profile(&ctx.root, &profile)
                .map(|p| (p, rigel_model::load::list_profiles_with_errors(&ctx.root)))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| match res {
                Ok(Ok((path, list))) => {
                    let (mut profiles, mut broken) = (Vec::new(), Vec::new());
                    for (p, r) in list {
                        match r {
                            Ok(prof) => profiles.push((p, prof)),
                            Err(e) => broken.push(e.to_string()),
                        }
                    }
                    this.profiles = profiles;
                    this.broken = broken;
                    this.note(format!("Saved {}", path.display()), cx);
                }
                Ok(Err(e)) => this.note(format!("Cannot save the profile: {e}"), cx),
                Err(e) => this.note(format!("Cannot save the profile: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    // ---- running ---------------------------------------------------------------

    /// Validate the form and start (asking for confirmation first when the
    /// target is not a local host).
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() || self.preparing {
            return;
        }
        let profile = match self.read_profile(cx) {
            Ok(p) => p,
            Err(e) => return self.note(e, cx),
        };
        self.start_profile(profile, false, window, cx);
    }

    /// Start `profile` (`confirmed`: the user approved its non-local hosts).
    pub(crate) fn start_profile(
        &mut self,
        profile: LoadProfile,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_with(profile, confirmed, false, window, cx);
    }

    /// Start despite unset variables ("Start anyway").
    pub(crate) fn start_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.missing.take() {
            self.start_with(m.profile, false, true, window, cx);
        }
    }

    pub(crate) fn start_with(
        &mut self,
        profile: LoadProfile,
        confirmed: bool,
        skip_missing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(ctx), Some(collection)) = (self.ctx.clone(), self.collection.clone()) else {
            return self.note("The project is still loading", cx);
        };
        if self.running.is_some() || self.preparing {
            return;
        }
        self.preparing = true;
        self.missing = None;
        self.note = None;
        cx.notify();
        // Keychain and files: off the UI thread.
        let job = runtime().spawn_blocking(move || {
            let res = prepare(&ctx, &collection, &profile, skip_missing);
            (ctx, collection, profile, res)
        });
        cx.spawn(async move |this, cx| {
            let Ok((ctx, collection, profile, res)) = job.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.preparing = false;
                match res {
                    Ok(prep) => {
                        this.launch(ctx, collection, profile, prep, confirmed, skip_missing, cx)
                    }
                    Err(PrepError::Invalid(e)) => this.note(e, cx),
                    Err(PrepError::Missing(names)) => {
                        this.missing = Some(Missing { names, profile });
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(
        &mut self,
        ctx: LoadContext,
        collection: Arc<Collection>,
        profile: LoadProfile,
        prep: Prepared,
        confirmed: bool,
        skip_missing: bool,
        cx: &mut Context<Self>,
    ) {
        let Prepared { opts, data, pre } = prep;
        if !confirmed && !pre.needs_confirmation.is_empty() {
            self.confirm = Some(Confirm {
                hosts: pre.needs_confirmation,
                peak: pre.peak,
                open_model: profile.executor == Executor::ArrivalRate,
                profile,
                skip_missing,
            });
            cx.notify();
            return;
        }
        self.confirm = None;
        self.note = None;
        self.next_id += 1;
        let id = self.next_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.running = Some(Running {
            id,
            cancel: cancel.clone(),
            stopping: false,
        });
        self.live = Some(LiveStats::default());
        self.report = None;
        self.viewing_past = false;
        self.planned_secs = profile
            .planned_duration()
            .ok()
            .flatten()
            .map_or(60, |d| d.as_secs() as usize);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
        let timeout = Duration::from_millis(profile.timeout_ms);
        let root = ctx.root.clone();
        // The engine future is not `Send`: drive it on a blocking thread.
        runtime().spawn_blocking(move || {
            let http = HttpClient::new(Some(timeout));
            let runner = Runner::new(http, Engines::default());
            let spec = LoadSpec {
                collection,
                runner,
                options: opts,
                profile,
                data,
                confirmed,
                cancel,
            };
            let tx2 = tx.clone();
            let out = tokio::runtime::Handle::current().block_on(load::run(spec, move |s| {
                let _ = tx2.send(Msg::Progress(Box::new(s.clone())));
            }));
            match out {
                Ok(report) => {
                    let _ = store::save(&root, &report);
                    let _ = tx.send(Msg::Done(Box::new(report)));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Error(e));
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| this.on_msg(id, msg, cx))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn on_msg(&mut self, id: u64, msg: Msg, cx: &mut Context<Self>) -> bool {
        if self.running.as_ref().map(|r| r.id) != Some(id) {
            return false;
        }
        match msg {
            Msg::Progress(s) => {
                self.live = Some(*s);
                cx.notify();
                true
            }
            Msg::Done(r) => {
                self.running = None;
                self.live = Some(r.stats.clone());
                self.report = Some(*r);
                self.reload_past(cx);
                cx.notify();
                false
            }
            Msg::Error(e) => {
                self.running = None;
                self.note(e.clone(), cx);
                if self.note_err.is_none() {
                    self.note_err = Some(crate::widgets::errors::record(
                        cx,
                        crate::widgets::errors::Source::Load,
                        &e,
                        "load test",
                    ));
                }
                false
            }
        }
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.running.as_mut() {
            r.cancel.store(true, Ordering::SeqCst);
            r.stopping = true;
            cx.notify();
        }
    }

    pub(crate) fn reload_past(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let job = runtime().spawn_blocking(move || store::list(&root, 30));
        cx.spawn(async move |this, cx| {
            if let Ok(list) = job.await {
                this.update(cx, |this, cx| {
                    this.past = list;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn show_past(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let job = runtime().spawn_blocking(move || store::load(&path));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| match res {
                Ok(Ok(r)) => {
                    this.planned_secs = r.stats.series.len();
                    this.live = Some(r.stats.clone());
                    this.report = Some(r);
                    this.viewing_past = true;
                    cx.notify();
                }
                Ok(Err(e)) => this.note(format!("Cannot read the run: {e}"), cx),
                Err(e) => this.note(format!("Cannot read the run: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Write the finished report as JSON or HTML through the save dialog.
    pub(crate) fn export(&mut self, html: bool, cx: &mut Context<Self>) {
        let Some(report) = self.report.clone() else {
            return self.note("Run a load test first", cx);
        };
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let suggested = if html {
            "rigel-load.html"
        } else {
            "rigel-load.json"
        };
        let rx = cx.prompt_for_new_path(&dir, Some(suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let res = runtime()
                .spawn_blocking(move || {
                    let body = if html {
                        load::report::to_html(&report)
                    } else {
                        report.to_json()
                    };
                    std::fs::write(&path, body).map(|_| path)
                })
                .await;
            this.update(cx, |this, cx| {
                this.note(
                    match res {
                        Ok(Ok(p)) => format!("Saved to {}", p.display()),
                        Ok(Err(e)) => format!("Export failed: {e}"),
                        Err(e) => format!("Export failed: {e}"),
                    },
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }
}
