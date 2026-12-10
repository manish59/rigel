//! Collection runner panel: configure, run (streaming), filter, export.
//!
//! Construct with [`RunnerView::new`] and the loaded collection; the lead
//! opens it from a palette command.

#[cfg(test)]
mod e2e_hooks;
pub mod model;
pub mod options;
mod options_ui;
mod tests_mode;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    Context, FontWeight, IntoElement, SharedString, UniformListScrollHandle, Window, div,
    uniform_list,
};
use rigel_engine::runner::{RequestResult, RunSummary, Runner};
use rigel_model::Collection;

use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label};
use crate::widgets::file_pick;
use model::{RunConfig, RunPhase, RunState};

/// Messages from the run task to the view.
enum Msg {
    Started(usize),
    Result(Box<RequestResult>),
    Done(Box<RunSummary>),
    /// "What this tests" for the scope that ran (plain-English, rigel-assure).
    Plain(Box<rigel_assure::summary::Summary>),
    Error(String),
    /// A line for the status strip (reports written, environment exported).
    Note(String),
    /// What the saved runs say about slow and flaky requests.
    Hint(String),
    /// Paths of requests the saved runs show as flaky.
    Flaky(std::collections::HashSet<String>),
    /// The environment leaves values the collection uses empty (ADR 0030), or a step uses
    /// a name nothing gives a value: ask first.
    Missing(Option<String>, Vec<Unset>),
}

/// A name a run's step uses that nothing gives a value, with the request path of the step
/// before it ("Pick a step to pass it" opens that request; `None` at step 1).
type Unset = (crate::panels::env::flow::Unset, Option<String>);

/// What the runner asks the app to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    /// "Add to environment": open the environment editor with this key added.
    AddToEnvironment(String),
    /// "Pick a step to pass it": open this request so the user can add an extract rule.
    OpenStep(String),
}

impl gpui::EventEmitter<RunnerEvent> for RunnerView {}

/// The runner view entity.
pub struct RunnerView {
    collection: Arc<Collection>,
    base_dir: PathBuf,
    trust: rigel_engine::Trust,
    config: RunConfig,
    folders: Vec<model::FolderChoice>,
    data_file: Option<PathBuf>,
    state: RunState,
    shown: Vec<usize>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// Bumped per run so a stale task cannot write into a newer run.
    run_id: u64,
    note: Option<SharedString>,
    scroll: UniformListScrollHandle,
    /// Extra options (seed, parallel, retries, hooks, capture, reporters, ...).
    options: options::Options,
    options_open: bool,
    seed_input: Option<gpui::Entity<gpui_component::input::InputState>>,
    overrides_input: Option<gpui::Entity<gpui_component::input::InputState>>,
    /// Requests or code-first tests.
    mode: options_ui::Mode,
    tests: Vec<tests_mode::TestEntry>,
    /// Slow/flaky summary over the saved runs, shown under the progress bar.
    trend_hint: Option<SharedString>,
    /// The folder dropdown is open.
    folder_menu: bool,
    /// Requests that passed in some saved runs and failed in others.
    flaky_paths: std::collections::HashSet<String>,
    /// "prod is missing `user`. Fill them or run anyway?" before a run.
    missing: Option<SharedString>,
    /// "`order_id` is used in step 2 but nothing gives it a value", before a run.
    unset: Vec<Unset>,
    /// The next start skips the missing-values question ("Run anyway").
    run_anyway: bool,
    /// Name of the collection's project (ADR 0030), shown as `<project> / <env>`.
    project: String,
    /// "What this tests" of the scope that ran (shown above the results).
    plain: Option<rigel_assure::summary::Summary>,
    /// The plain-English summary is expanded.
    plain_open: bool,
    /// Error-log entry of the failure shown (its "Details").
    fail_entry: Option<u64>,
}

impl RunnerView {
    /// What the QA driver checks after a run: phase, the selected folder, iterations, bail,
    /// and the results so far.
    pub(crate) fn qa_state(
        &self,
    ) -> (
        RunPhase,
        Option<String>,
        u32,
        bool,
        &[rigel_engine::runner::RequestResult],
    ) {
        (
            self.state.phase.clone(),
            self.config.only.clone(),
            self.config.iterations,
            self.config.bail,
            &self.state.results,
        )
    }

    /// Create a runner for `collection` rooted at `base_dir`.
    pub fn new(
        collection: Arc<Collection>,
        base_dir: PathBuf,
        trust: rigel_engine::Trust,
        default_env: Option<String>,
    ) -> Self {
        let folders = model::folder_choices(&collection);
        let base_dir_for_scan = base_dir.clone();
        // One small file read (`rigel-project.toml`), like the collection load before it.
        let project = rigel_engine::scope::project_name(&base_dir);
        Self {
            project,
            plain: None,
            plain_open: false,
            fail_entry: None,
            collection,
            base_dir,
            trust,
            config: RunConfig {
                environment: default_env,
                ..RunConfig::default()
            },
            folders,
            data_file: None,
            state: RunState::default(),
            shown: Vec::new(),
            cancel: None,
            run_id: 0,
            note: None,
            scroll: UniformListScrollHandle::new(),
            options: options::Options::default(),
            options_open: std::env::var("RIGEL_DEMO_RUNNER").is_ok_and(|v| v == "options"),
            seed_input: None,
            overrides_input: None,
            mode: if std::env::var("RIGEL_DEMO_RUNNER").is_ok_and(|v| v == "tests") {
                options_ui::Mode::Tests
            } else {
                options_ui::Mode::default()
            },
            tests: if std::env::var("RIGEL_DEMO_RUNNER").is_ok_and(|v| v == "tests") {
                tests_mode::discover(&base_dir_for_scan)
            } else {
                Vec::new()
            },
            trend_hint: None,
            flaky_paths: Default::default(),
            folder_menu: false,
            missing: None,
            unset: Vec::new(),
            run_anyway: false,
        }
    }

    /// Apply one message of a run task; false when the run is stale.
    fn on_msg(&mut self, id: u64, msg: Msg, cx: &mut Context<Self>) -> bool {
        if self.run_id != id {
            return false;
        }
        match msg {
            Msg::Started(n) => self.state.expected = n,
            Msg::Result(r) => {
                self.state.push(*r);
                self.refresh();
                if let Some(last) = self.shown.len().checked_sub(1) {
                    self.scroll
                        .scroll_to_item(last, gpui::ScrollStrategy::Bottom);
                }
            }
            Msg::Done(s) => {
                self.state.finish(&s);
                self.cancel = None;
            }
            Msg::Plain(p) => self.plain = Some(*p),
            Msg::Error(e) => {
                let context = format!("{} · {}", self.project, self.collection.meta.name);
                self.fail_entry = Some(crate::widgets::errors::record(
                    cx,
                    crate::widgets::errors::Source::Run,
                    &e,
                    &context,
                ));
                self.state.fail(e);
                self.cancel = None;
            }
            Msg::Note(n) => self.note = Some(n.into()),
            Msg::Hint(h) => self.trend_hint = Some(h.into()),
            Msg::Flaky(f) => self.flaky_paths = f,
            Msg::Missing(m, unset) => {
                self.state = RunState::default();
                self.cancel = None;
                self.missing = m.map(Into::into);
                self.unset = unset;
            }
        }
        cx.notify();
        true
    }

    /// Pre-select a folder or request path to run (`None`: the whole collection).
    pub fn select_path(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.config.only = path;
        self.folder_menu = false;
        cx.notify();
    }

    /// The folder choices the dropdown lists (QA and tests): (path, label, depth).
    pub(crate) fn folder_list(&self) -> Vec<(Option<String>, String, usize)> {
        self.folders
            .iter()
            .map(|f| (f.path.clone(), f.label.clone(), f.depth))
            .collect()
    }

    /// The folder dropdown is open (QA and tests).
    pub(crate) fn folder_menu_open(&self) -> bool {
        self.folder_menu
    }

    /// The "Folder" dropdown's trigger.
    fn folder_trigger(&self, label: &str, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        crate::ui::select_trigger("run-folder", label, self.folder_menu, p)
            .w(s(320.))
            .on_click(cx.listener(|this, _, _, cx| {
                this.folder_menu = !this.folder_menu;
                cx.notify();
            }))
            .into_any_element()
    }

    /// The open "Folder" dropdown: the whole collection, then every folder (nested ones
    /// indented under their parent). Drawn in the panel's flow under the trigger: the
    /// runner is itself a floating sheet, so the list cannot float again.
    fn folder_menu_list(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.folder_menu {
            return None;
        }
        let current = self.config.only.clone();
        let mut list = crate::qa::idiv("run-folder-menu")
            .ml(s(120.))
            .w(s(320.))
            .max_h(s(280.))
            .overflow_y_scroll()
            .p(s(4.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.folder_menu = false;
                cx.notify();
            }));
        for (i, f) in self.folders.iter().enumerate() {
            let check = (f.path == current).then_some("check");
            let path = f.path.clone();
            list = list.child(
                crate::ui::menu_item(("run-folder-opt", i), check, &f.label, None, false, p)
                    .pl(s(8. + 16. * f.depth as f32))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_path(path.clone(), cx);
                    })),
            );
        }
        Some(list.into_any_element())
    }

    fn refresh(&mut self) {
        self.shown = self
            .state
            .results
            .iter()
            .enumerate()
            .filter(|(_, r)| !self.state.only_failed || r.failed())
            .map(|(i, _)| i)
            .collect();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.state.is_running() {
            return;
        }
        self.run_id += 1;
        let id = self.run_id;
        self.missing = None;
        self.unset.clear();
        let ask_missing = !std::mem::take(&mut self.run_anyway);
        let per_iter = model::planned_requests(&self.collection, self.config.only.as_deref());
        self.sync_option_inputs(cx);
        let options = self.options.clone();
        self.state.start(0);
        self.shown.clear();
        self.note = None;
        self.trend_hint = None;
        self.flaky_paths.clear();
        self.plain = None;
        let project = self.project.clone();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
        let (ctx, mut crx) = tokio::sync::oneshot::channel::<()>();
        self.cancel = Some(ctx);

        let collection = self.collection.clone();
        let config = self.config.clone();
        let data_file = self.data_file.clone();
        let base_dir = self.base_dir.clone();
        let trust = self.trust;
        let iterations = config.iterations;
        let combos = config.matrix_combos(&collection);
        let groups = combos.len().max(1);
        // The engine future is not `Send`: drive it on a blocking thread.
        runtime().spawn_blocking(move || {
            let data = match &data_file {
                None => Vec::new(),
                Some(path) => {
                    let name = path.to_string_lossy().into_owned();
                    match std::fs::read_to_string(path)
                        .map_err(|e| format!("Cannot read {name}: {e}"))
                        .and_then(|t| model::parse_data(&name, &t))
                    {
                        Ok(d) => d,
                        Err(e) => {
                            let _ = tx.send(Msg::Error(e));
                            return;
                        }
                    }
                }
            };
            let _ = tx.send(Msg::Started(
                model::expected_results(per_iter, iterations, data.len()) * groups,
            ));
            let mut base = config.to_options(&collection, data, &base_dir, trust);
            if let Err(e) = options.apply(&mut base) {
                let _ = tx.send(Msg::Error(e));
                return;
            }
            // Secret values from the keychain and the personal overlay, as Send fills them.
            let filled = crate::panels::env::host::fill_run_secrets(&base_dir, &mut base);
            if ask_missing {
                let m = crate::panels::env::host::run_missing(&collection, &base);
                let unset = crate::panels::env::flow::run_unset(&collection, &base);
                if m.is_some() || !unset.is_empty() {
                    let _ = tx.send(Msg::Missing(m, unset));
                    return;
                }
            }
            // Held until the run ends; dropping it stops the capture servers.
            let _capture = if options.capture {
                match tokio::runtime::Handle::current().block_on(options::start_capture(&mut base))
                {
                    Ok(c) => Some(c),
                    Err(e) => {
                        let _ = tx.send(Msg::Error(e));
                        return;
                    }
                }
            } else {
                None
            };
            let runner = Runner::default();
            let tx2 = tx.clone();
            // Every run lands in the run history (`.rigel/runs/`).
            let writer = std::cell::RefCell::new(
                rigel_engine::run_store::RunWriter::begin(&base_dir, None, filled).ok(),
            );
            // Keep each response too, so runs can be diffed and pinned as a baseline.
            if let Some(w) = writer.borrow_mut().as_mut() {
                base.responses =
                    w.response_sink(rigel_engine::run_store::responses::load_settings(&base_dir));
            }
            tokio::runtime::Handle::current().block_on(async move {
                // A matrix runs the collection once per combination, one group each.
                let runs: Vec<Option<rigel_engine::matrix::Combo>> = if combos.is_empty() {
                    vec![None]
                } else {
                    combos.into_iter().map(Some).collect()
                };
                let environment = base.environment.clone();
                let work = async {
                    let mut all: Vec<RequestResult> = Vec::new();
                    let mut last = None;
                    let mut total_ms = 0;
                    let mut secrets = Vec::new();
                    for combo in runs {
                        let mut opts = base.clone();
                        let label = combo.as_ref().map(|c| {
                            opts.environment_overrides.extend(c.iter().cloned());
                            c.iter()
                                .map(|(k, v)| format!("{k}={v}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        });
                        let tx3 = tx2.clone();
                        let label2 = label.clone();
                        let (summary, runtime) = runner
                            .run_full(&collection, &opts, |r| {
                                let mut r = r.clone();
                                if let Some(l) = &label2 {
                                    r.folders.insert(0, l.clone());
                                }
                                if let Some(w) = writer.borrow_mut().as_mut() {
                                    w.push(&r);
                                }
                                let _ = tx3.send(Msg::Result(Box::new(r)));
                            })
                            .await;
                        secrets.extend(runtime.secrets);
                        total_ms += summary.duration_ms;
                        for mut r in summary.results.iter().cloned() {
                            if let Some(l) = &label {
                                r.folders.insert(0, l.clone());
                            }
                            all.push(r);
                        }
                        last = Some(summary);
                    }
                    if let Some(mut s) = last {
                        s.stats = model::stats_of(&all);
                        s.results = all;
                        s.duration_ms = total_ms;
                        // `<project> / <env>` and "what this tests" for the reports and the panel.
                        s.project = Some(project);
                        if let Ok(plain) = rigel_assure::summarize(
                            &collection,
                            config.only.as_deref().unwrap_or(""),
                        ) {
                            s.plain_summary = plain.lines();
                            let _ = tx.send(Msg::Plain(Box::new(plain)));
                        }
                        if let Some(w) = writer.borrow_mut().take() {
                            let info = rigel_engine::run_store::RunInfo {
                                environment,
                                source: "desktop".into(),
                                secrets,
                                ..Default::default()
                            };
                            if let Ok((meta, check)) = w.finish_full(&s, &info) {
                                if let Some(n) = check.and_then(Result::ok).map(|d| d.differing()) {
                                    let _ = tx.send(Msg::Note(
                                        crate::panels::runs::model::baseline_note(n),
                                    ));
                                }
                                for n in options::finish_outputs(
                                    &s,
                                    &options.reporters,
                                    options.export_env,
                                    &base_dir,
                                    &meta.id,
                                    base.environment.as_ref(),
                                ) {
                                    let _ = tx.send(Msg::Note(n));
                                }
                            }
                        }
                        let trends = rigel_engine::trends::load(&base_dir, None, 20);
                        if let Some(h) = rigel_engine::trends::hint(&trends) {
                            let _ = tx.send(Msg::Hint(h));
                        }
                        let flaky = flaky_paths_of(&trends);
                        if !flaky.is_empty() {
                            let _ = tx.send(Msg::Flaky(flaky));
                        }
                        let _ = tx.send(Msg::Done(Box::new(s)));
                    }
                };
                tokio::select! {
                    () = work => {}
                    _ = &mut crx => {
                        if let Some(w) = writer.borrow_mut().take() {
                            w.discard();
                        }
                    }
                }
            });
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

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
        self.state.cancel();
        cx.notify();
    }

    /// Save the current settings as `runs/<name>.run.toml` (shared in git).
    fn save_as_config(&mut self, cx: &mut Context<Self>) {
        use rigel_model::run_config::{list_run_configs, save_run_config};
        let existing: Vec<_> = list_run_configs(&self.base_dir)
            .into_iter()
            .map(|(_, c)| c)
            .collect();
        let scope = self
            .folders
            .iter()
            .find(|f| f.path == self.config.only)
            .map(|f| f.label.trim().to_owned())
            .unwrap_or_else(|| "Whole collection".to_owned());
        let base = match &self.config.environment {
            Some(e) => format!("{scope} - {e}"),
            None => scope,
        };
        let mut cfg = rigel_model::RunConfig::named(crate::panels::runs::model::unique_name(
            &existing, &base,
        ));
        cfg.selection = self.config.only.iter().cloned().collect();
        cfg.environment = self.config.environment.clone();
        cfg.iterations = if self.data_file.is_some() {
            0
        } else {
            self.config.iterations
        };
        cfg.delay_ms = self.config.delay_ms;
        cfg.bail = self.config.bail;
        self.sync_option_inputs(cx);
        self.options.to_config(&mut cfg, &self.base_dir);
        cfg.data_file = self.data_file.as_ref().map(|f| {
            f.strip_prefix(&self.base_dir)
                .unwrap_or(f)
                .to_string_lossy()
                .into_owned()
        });
        self.note = Some(
            match save_run_config(&self.base_dir, &cfg) {
                Ok(_) => format!("Saved {} (open Runs to repeat it)", cfg.rel_path()),
                Err(e) => format!("Cannot save: {e}"),
            }
            .into(),
        );
        cx.notify();
    }

    fn pick_data(&mut self, cx: &mut Context<Self>) {
        let pick = file_pick::pick_files(cx, false, "Choose a CSV or JSON data file");
        cx.spawn(async move |this, cx| {
            let Some(paths) = pick.await else { return };
            this.update(cx, |this, cx| {
                this.data_file = paths.into_iter().next();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn export(&mut self, junit: bool, cx: &mut Context<Self>) {
        if self.state.results.is_empty() {
            return;
        }
        let env = self.config.environment.clone();
        // `rigel: <collection> (<project> / <env>)`, as the CLI's JUnit report.
        let name = if junit {
            format!("{} ({})", self.collection.meta.name, self.scope_label())
        } else {
            self.collection.meta.name.clone()
        };
        let results = self.state.results.clone();
        let stats = self
            .state
            .stats
            .clone()
            .unwrap_or_else(|| model::stats_of(&results));
        let dur = self.state.duration_ms;
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let suggested = if junit {
            "rigel-run.xml"
        } else {
            "rigel-run.json"
        };
        let rx = cx.prompt_for_new_path(&dir, Some(suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let res = runtime()
                .spawn_blocking(move || {
                    let text = if junit {
                        model::junit_xml(&name, &results, dur)
                    } else {
                        model::json_report(&name, env.as_deref(), &results, &stats, dur)
                    };
                    std::fs::write(&path, text).map(|_| path)
                })
                .await;
            this.update(cx, |this, cx| {
                this.note = Some(
                    match res {
                        Ok(Ok(p)) => format!("Saved to {}", p.display()),
                        Ok(Err(e)) => format!("Export failed: {e}"),
                        Err(e) => format!("Export failed: {e}"),
                    }
                    .into(),
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn chip(
        id: &'static str,
        text: impl Into<SharedString>,
        on: bool,
        p: Palette,
    ) -> gpui::Stateful<gpui::Div> {
        crate::qa::idiv(id)
            .px(s(8.))
            .py(s(3.))
            .rounded(s(radius::S))
            .cursor_pointer()
            .text_size(s(font::S))
            .border_1()
            .border_color(p.c(if on { p.accent } else { p.border }))
            .text_color(p.c(if on { p.accent } else { p.muted }))
            .hover(move |st| st.bg(p.c(p.raised)))
            .child(text.into())
    }

    /// `<project> / <environment>` of the run (the environment picked below).
    pub(crate) fn scope_label(&self) -> String {
        rigel_engine::scope::label(&self.project, self.config.environment.as_deref())
    }

    /// The panel header: which project and environment a run uses (ADR 0030).
    fn scope_header(&self, p: Palette) -> gpui::Stateful<gpui::Div> {
        crate::qa::idiv("runner-scope")
            .flex()
            .items_center()
            .gap(s(6.))
            .px(s(12.))
            .pt(s(10.))
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .child(crate::ui::icon("layers", 13.0, p.c(p.faint)))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(self.scope_label()),
            )
    }

    /// "What this tests": the plain-English summary of what ran, collapsed to one line
    /// (its counts) until clicked.
    fn plain_section(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let sum = self.plain.as_ref()?;
        let open = self.plain_open;
        let head = crate::qa::idiv("runner-plain-toggle")
            .flex()
            .items_center()
            .gap(s(6.))
            .cursor_pointer()
            .tab_index(0)
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .on_click(cx.listener(|this, _, _, cx| {
                this.plain_open = !this.plain_open;
                cx.notify();
            }))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(if open {
                        "▾ What this tests"
                    } else {
                        "▸ What this tests"
                    }),
            )
            .child(format!(
                "{} check(s), {} to review, {} step(s) without a check",
                sum.checks, sum.custom, sum.unchecked_steps
            ));
        Some(
            crate::qa::idiv("runner-plain")
                .flex()
                .flex_col()
                .gap(s(2.))
                .px(s(12.))
                .py(s(6.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(head)
                .when(open, |d| {
                    d.child(
                        crate::qa::idiv("runner-plain-rows")
                            .flex()
                            .flex_col()
                            .max_h(s(180.))
                            .overflow_y_scroll()
                            .children(crate::assure_ui::summary_rows(sum, p)),
                    )
                })
                .into_any_element(),
        )
    }

    fn field(name: &str, p: Palette) -> gpui::Div {
        div()
            .w(s(112.))
            .flex_none()
            .whitespace_nowrap()
            .child(label(name, p))
    }

    fn options_toggle(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let label = if self.options.is_set() {
            "More options •"
        } else {
            "More options"
        };
        Self::chip("run-more", label, self.options_open, p).on_click(cx.listener(
            |this, _, _, cx| {
                this.options_open = !this.options_open;
                cx.notify();
            },
        ))
    }

    fn config_panel(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let running = self.state.is_running();
        let folder_label = self
            .folders
            .iter()
            .find(|f| f.path == self.config.only)
            .map(|f| f.label.trim().to_owned())
            .unwrap_or_else(|| self.config.only.clone().unwrap_or_default());
        let env_label = self
            .config
            .environment
            .clone()
            .unwrap_or_else(|| "No environment".to_owned());
        let data_label = self
            .data_file
            .as_ref()
            .and_then(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "None".to_owned());

        let row = |name: &str| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(Self::field(name, p))
        };

        if self.mode == options_ui::Mode::Tests {
            let sw = self.mode_switch(p, cx);
            let panel = self.tests_panel(p, cx);
            let opts = self.options_open.then(|| self.options_panel(p, window, cx));
            return div()
                .flex()
                .flex_col()
                .flex_none()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .px(s(12.))
                        .pt(s(10.))
                        .child(sw)
                        .child(div().flex_1())
                        .child(self.options_toggle(p, cx)),
                )
                .child(panel)
                .children(opts.map(|o| {
                    div()
                        .p(s(12.))
                        .border_b_1()
                        .border_color(p.c(p.border))
                        .child(o)
                }));
        }
        let mode_row = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .child(self.mode_switch(p, cx))
            .child(div().flex_1())
            .child(self.options_toggle(p, cx));
        let extra = self.options_open.then(|| self.options_panel(p, window, cx));
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(12.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(mode_row)
            .child(row("Folder").child(self.folder_trigger(&folder_label, p, cx)))
            .children(self.folder_menu_list(p, cx))
            .child(row("Environment").child(
                Self::chip("run-env", format!("{env_label}  ▸"), true, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        let envs = &this.collection.environments;
                        let next = match &this.config.environment {
                            None => envs.first().map(|e| e.name.clone()),
                            Some(cur) => envs
                                .iter()
                                .position(|e| &e.name == cur)
                                .and_then(|i| envs.get(i + 1))
                                .map(|e| e.name.clone()),
                        };
                        this.config.environment = next;
                        cx.notify();
                    },
                )),
            ))
            .child(
                row("Iterations")
                    .child(
                        icon_btn("run-iter-dec", "-", "Fewer iterations", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.step_iterations(-1);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .min_w(s(36.))
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(if self.data_file.is_some() {
                                "from data".to_owned()
                            } else {
                                self.config.iterations.to_string()
                            }),
                    )
                    .child(
                        icon_btn("run-iter-inc", "+", "More iterations", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.step_iterations(1);
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(
                row("Delay")
                    .child(
                        icon_btn("run-delay-dec", "-", "Less delay", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.step_delay(-100);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .min_w(s(60.))
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(format!("{} ms", self.config.delay_ms)),
                    )
                    .child(
                        icon_btn("run-delay-inc", "+", "More delay", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.step_delay(100);
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(
                row("Data file")
                    .child(
                        Self::chip("run-data", data_label, self.data_file.is_some(), p)
                            .on_click(cx.listener(|this, _, _, cx| this.pick_data(cx))),
                    )
                    .children(self.data_file.is_some().then(|| {
                        icon_btn("run-data-clear", "x", "Remove data file", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.data_file = None;
                                cx.notify();
                            }),
                        )
                    })),
            )
            .child(
                row("Options")
                    .child(
                        Self::chip("run-bail", "Stop on first failure", self.config.bail, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.config.bail = !this.config.bail;
                                cx.notify();
                            })),
                    )
                    .child(
                        Self::chip(
                            "run-matrix",
                            "Matrix: once per selected choice value",
                            self.config.matrix,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.config.matrix = !this.config.matrix;
                            cx.notify();
                        })),
                    )
                    .child({
                        // Contract: check every exchange against the spec chosen in API design.
                        use crate::panels::spec::logic::contract;
                        let c = contract::status(&self.base_dir);
                        let on = c.as_ref().is_some_and(|(_, on)| *on);
                        let text = match &c {
                            Some((path, _)) => format!(
                                "Contract: {}",
                                path.file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            ),
                            None => "Contract: choose a spec in API design".to_owned(),
                        };
                        Self::chip("run-contract", text, on, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                match contract::status(&this.base_dir) {
                                    Some((_, on)) => contract::set_enabled(&this.base_dir, !on),
                                    None => {
                                        this.note = Some(
                                            "Open a spec in API design and use it as the contract first"
                                                .into(),
                                        );
                                    }
                                }
                                cx.notify();
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    // Run stays drawn while running (busy): a clicked button keeps the
                    // keyboard focus, and replacing it would drop the focus with it, leaving
                    // every shortcut dead until the next click.
                    .child(
                        crate::ui::button(
                            "run-start",
                            "Run",
                            Some("play"),
                            crate::ui::BtnKind::Primary,
                            crate::ui::BtnSize::Sm,
                            running,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    )
                    .when(running, |d| {
                        d.child(
                            Self::chip("run-stop", "Stop", true, p)
                                .text_color(p.c(p.err))
                                .border_color(p.c(p.err))
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .child(
                        Self::chip("run-failed-only", "Failed only", self.state.only_failed, p)
                            .when(self.state.results.is_empty(), |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.state.results.is_empty() {
                                    return;
                                }
                                this.state.only_failed = !this.state.only_failed;
                                this.refresh();
                                cx.notify();
                            })),
                    )
                    .child(
                        Self::chip("run-junit", "Export JUnit", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.export(true, cx))),
                    )
                    .child(
                        Self::chip("run-json", "Export JSON", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.export(false, cx))),
                    )
                    .child(
                        Self::chip("run-load-test", "Load test…", false, p).on_click(
                            cx.listener(|this, _, window, cx| {
                                // The folder or request being run is the load target.
                                crate::panels::load::preselect(this.config.only.clone());
                                window.dispatch_action(Box::new(crate::actions::ToggleLoad), cx)
                            }),
                        ),
                    )
                    .child(
                        Self::chip("run-save-config", "Save as run configuration", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.save_as_config(cx))),
                    ),
            )
            .children(extra)
    }

    fn progress_bar(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let c = self.state.counts();
        let (done, total) = self.state.progress();
        let color = if c.failed > 0 { p.err } else { p.ok };
        let status: String = match &self.state.phase {
            RunPhase::Idle => "Ready".into(),
            RunPhase::Running => format!("Running {done} / {total}"),
            RunPhase::Finished => format!("Finished in {} ms", self.state.duration_ms),
            RunPhase::Cancelled => "Stopped".into(),
            RunPhase::Failed(e) => e.clone(),
        };
        let phase_color = if matches!(self.state.phase, RunPhase::Failed(_)) {
            p.err
        } else {
            p.muted
        };
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .h(s(6.))
                    .w_full()
                    .rounded(s(3.))
                    .bg(p.c(p.raised))
                    .child(
                        div()
                            .h_full()
                            .rounded(s(3.))
                            .bg(p.c(color))
                            .w(gpui::relative(self.state.fraction())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(s(14.))
                    .text_size(s(font::S))
                    .child(div().text_color(p.c(phase_color)).child(status.clone()))
                    .when(matches!(self.state.phase, RunPhase::Failed(_)), |d| {
                        d.child(crate::widgets::errors::copy_btn("run-fail-copy", status, p))
                            .when_some(self.fail_entry, |d, id| {
                                d.child(crate::widgets::errors::details_link(
                                    "run-fail-details",
                                    id,
                                    p,
                                ))
                            })
                    })
                    .child(
                        div()
                            .text_color(p.c(p.ok))
                            .child(format!("{} passed", c.tests_passed)),
                    )
                    .child(
                        div()
                            .text_color(p.c(p.err))
                            .child(format!("{} failed", c.tests_failed)),
                    )
                    .child(
                        div()
                            .text_color(p.c(p.muted))
                            .child(format!("{} requests, {} failing", c.requests, c.failed)),
                    )
                    .children(
                        self.note
                            .clone()
                            .map(|n| div().text_color(p.c(p.faint)).child(n)),
                    ),
            )
            .children(
                self.trend_hint
                    .clone()
                    .map(|h| div().text_size(s(font::S)).text_color(p.c(p.warn)).child(h)),
            )
            .children(self.missing_box(p, cx))
    }

    /// The question before a run: values the environment leaves empty, and names a step
    /// uses that nothing gives a value (each with "Add to environment" and "Pick a step to
    /// pass it"), then Cancel / Run anyway.
    fn missing_box(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.missing.is_none() && self.unset.is_empty() {
            return None;
        }
        let small = |id: (&'static str, usize), text: &'static str| {
            crate::ui::button(
                id,
                text,
                None,
                crate::ui::BtnKind::Secondary,
                crate::ui::BtnSize::Sm,
                false,
                p,
            )
        };
        let unset_rows = self.unset.iter().enumerate().map(|(i, (u, before))| {
            let name = u.name.clone();
            let before = before.clone();
            crate::qa::idiv(("run-unset", i))
                .flex()
                .items_center()
                .gap(s(8.))
                .child(div().flex_1().text_color(p.c(p.text)).child(u.message()))
                .child(
                    small(("run-unset-env", i), "Add to environment").on_click(cx.listener(
                        move |_, _, _, cx| cx.emit(RunnerEvent::AddToEnvironment(name.clone())),
                    )),
                )
                .children(before.map(|path| {
                    small(("run-unset-step", i), "Pick a step to pass it").on_click(
                        cx.listener(move |_, _, _, cx| {
                            cx.emit(RunnerEvent::OpenStep(path.clone()))
                        }),
                    )
                }))
        });
        Some(
            crate::qa::idiv("run-missing")
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err).opacity(0.6))
                .bg(p.c(p.err).opacity(0.06))
                .text_size(s(font::S))
                .children(
                    self.missing
                        .clone()
                        .map(|m| div().text_color(p.c(p.text)).child(m)),
                )
                .children(unset_rows)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(s(8.))
                        .child(
                            crate::ui::button(
                                "run-missing-cancel",
                                "Cancel",
                                None,
                                crate::ui::BtnKind::Secondary,
                                crate::ui::BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.missing = None;
                                this.unset.clear();
                                cx.notify();
                            })),
                        )
                        .child(
                            crate::ui::button(
                                "run-anyway",
                                "Run anyway",
                                None,
                                crate::ui::BtnKind::Danger,
                                crate::ui::BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_anyway = true;
                                this.start(cx);
                            })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// Paths of the requests the trends mark flaky.
pub(crate) fn flaky_paths_of(
    trends: &[rigel_engine::trends::RequestTrend],
) -> std::collections::HashSet<String> {
    trends
        .iter()
        .filter(|t| t.flaky)
        .map(|t| t.path.clone())
        .collect()
}

fn result_row(r: &RequestResult, ix: usize, flaky: bool, p: Palette) -> gpui::Stateful<gpui::Div> {
    let failed = r.failed();
    let passed = r
        .tests
        .iter()
        .filter(|t| t.status == rigel_script::TestStatus::Passed)
        .count();
    let mut crumbs = r.folders.join(" / ");
    if !crumbs.is_empty() {
        crumbs.push_str(" / ");
    }
    let detail = r
        .error
        .clone()
        .or_else(|| {
            r.tests
                .iter()
                .find(|t| t.status == rigel_script::TestStatus::Failed)
                .map(|t| format!("{}: {}", t.name, t.error.clone().unwrap_or_default()))
        })
        .unwrap_or_default();
    crate::qa::idiv(("run-row", ix))
        .flex()
        .items_center()
        .gap(s(8.))
        .h(s(28.))
        .px(s(12.))
        .text_size(s(font::S))
        .child(
            div()
                .w(s(8.))
                .h(s(8.))
                .flex_none()
                .rounded(s(4.))
                .bg(p.c(if r.skipped {
                    p.faint
                } else if failed {
                    p.err
                } else {
                    p.ok
                })),
        )
        .child(
            div()
                .w(s(52.))
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.method(&r.method)))
                .child(r.method.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_color(p.c(p.text))
                .child(format!(
                    "{crumbs}{}{}",
                    r.name,
                    if r.iteration > 0 {
                        format!("  #{}", r.iteration + 1)
                    } else {
                        String::new()
                    }
                )),
        )
        .children(flaky.then(|| crate::ui::pill("flaky", p.c(p.warn)).flex_none()))
        .child(
            div()
                .w(s(200.))
                .flex_none()
                .truncate()
                .text_color(p.c(p.err))
                .child(detail),
        )
        .child(
            div()
                .w(s(48.))
                .flex_none()
                .text_color(p.c(r.status.map(|c| p.status(c)).unwrap_or(p.faint)))
                .child(
                    r.status
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".into()),
                ),
        )
        .child(
            div()
                .w(s(52.))
                .flex_none()
                .text_color(p.c(p.muted))
                .child(format!("{} ms", r.time_ms)),
        )
        .child(
            div()
                .w(s(56.))
                .flex_none()
                .text_color(p.c(p.muted))
                .child(format!("{passed}/{}", r.tests.len())),
        )
}

/// Column titles above the result rows (same widths as `result_row`).
fn result_header(p: Palette) -> gpui::Div {
    let col = |w: f32, t: &'static str| {
        div()
            .w(s(w))
            .flex_none()
            .text_size(s(font::XS))
            .text_color(p.c(p.faint))
            .child(t)
    };
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .h(s(22.))
        .px(s(12.))
        .border_b_1()
        .border_color(p.c(p.border))
        .child(div().w(s(8.)).flex_none())
        .child(col(52., "Method"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child("Request"),
        )
        .child(col(200., "Detail"))
        .child(col(48., "Status"))
        .child(col(52., "Time"))
        .child(col(56., "Tests"))
}

impl Render for RunnerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body = if self.shown.is_empty() {
            let (t, sub) = match self.state.phase {
                RunPhase::Idle => ("Ready to run", "Pick a folder and press Run."),
                RunPhase::Running => ("Running...", "Results appear as requests finish."),
                _ if self.state.results.is_empty() => ("No results", "Nothing ran."),
                _ => ("No failures", "Every request passed."),
            };
            empty_state(t, sub, p).into_any_element()
        } else {
            uniform_list(
                "runner-rows",
                self.shown.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _w, _cx| {
                    range
                        .filter_map(|ix| {
                            let r = this.state.results.get(*this.shown.get(ix)?)?;
                            Some(result_row(
                                r,
                                ix,
                                r.flaky || this.flaky_paths.contains(&r.path),
                                p,
                            ))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1()
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(self.scope_header(p))
            .child(self.config_panel(p, window, cx))
            .child(self.progress_bar(p, cx))
            .children(self.plain_section(p, cx))
            .when(!self.shown.is_empty(), |d| d.child(result_header(p)))
            .child(body)
    }
}
