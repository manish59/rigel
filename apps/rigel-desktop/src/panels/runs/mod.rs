//! Runs window: saved run configurations, run history, run detail, compare.
//!
//! Left: the collection's `runs/*.run.toml` configurations. Middle: the history
//! of the selected configuration (read lazily from `.rigel/runs/*/meta.json`).
//! Right: the live run, a stored run's detail, a comparison of two runs, or the
//! configuration editor. State and logic live here; rendering is in `view.rs`.

mod demo;
pub mod exec;
pub mod model;
mod view;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, SharedString, Subscription, UniformListScrollHandle, Window,
};
use gpui_component::input::{InputEvent, InputState};
use rigel_engine::Trust;
use rigel_engine::run_store::diff::{CrossServiceDiff, RunDiff};
use rigel_engine::run_store::responses::StoredResponse;
use rigel_engine::run_store::{
    self, BaselineCheck, Comparison, Retention, RunMeta, Snapshot, baseline,
};
use rigel_engine::runner::RunSummary;
use rigel_model::run_config::{RUNS_DIR, RunConfig};
use rigel_model::{Collection, Folder, Item};

use crate::exec::runtime;
use exec::{Msg, RunJob};

/// Runs shown in the history without loading more (meta files only).
const HISTORY_LIMIT: usize = 300;

/// What the Runs window needs to know about the open collection.
#[derive(Debug, Clone)]
pub struct RunsContext {
    /// Collection root.
    pub root: PathBuf,
    /// Workspace trust level.
    pub trust: Trust,
    /// Environment active in the app; the default for new configurations.
    pub env_name: Option<String>,
}

/// Which history the middle column shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sel {
    /// Every stored run.
    All,
    /// One saved configuration (index into the list).
    Config(usize),
}

/// What the right pane shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// Nothing selected yet.
    Empty,
    /// A run in progress.
    Live,
    /// A stored run.
    Detail,
    /// Two runs compared.
    Compare,
    /// The configuration editor.
    Editor,
    /// The "Run with..." form.
    RunWith,
}

/// What the request inspector under the results shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectTab {
    /// Assertions, console and steps.
    Details,
    /// The stored response body, in the response viewer.
    Body,
    /// The stored response headers.
    Headers,
}

/// Severity of the transient status note shown in the Runs window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    /// Neutral informational message.
    Info,
    /// Success confirmation (e.g. copied to clipboard, saved, pinned).
    Ok,
    /// Error message (e.g. failed to read record or export).
    Err,
}

/// Tab of the run detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    /// Requests and assertions.
    Results,
    /// Request and step timings.
    Timeline,
    /// Configuration and environment as run.
    Snapshot,
    /// Pass rate, p50/p95 and flaky flags across the saved runs.
    Trends,
}

/// A stored run, loaded.
pub struct Detail {
    /// Index entry.
    pub meta: RunMeta,
    /// Full summary (secrets masked).
    pub summary: RunSummary,
    /// Config and environment as run.
    pub snapshot: Snapshot,
    /// Request currently inspected (index into results).
    pub selected: Option<usize>,
    /// Timeline rows: `(request index, step index)`; `None` is the request itself.
    pub timeline: Vec<(usize, Option<usize>)>,
    /// Longest request, the timeline scale.
    pub max_ms: u64,
    /// Diff against the configuration's baseline, when one was pinned.
    pub baseline_check: Option<BaselineCheck>,
    /// This run is the pinned baseline of its configuration.
    pub is_baseline: bool,
    /// The record kept responses (`responses.ndjson.zst`).
    pub has_responses: bool,
    /// Stored responses, loaded on first use.
    pub responses: Option<Arc<Vec<StoredResponse>>>,
    /// Loading them is in progress.
    pub responses_loading: bool,
    /// Body viewer of the inspected request: `(result index, viewer)`.
    pub body_viewer: Option<(usize, Entity<crate::panels::response::viewer::Viewer>)>,
    /// Git branch of the collection when the run was opened, if inside a repo.
    pub git_ref: Option<String>,
    /// Known secret values from the collection's environment/keychain for redacting packets.
    pub known_secrets: Vec<String>,
}

impl Detail {
    /// Stored response of result `ix`, once loaded.
    pub fn stored_response(&self, ix: usize) -> Option<&StoredResponse> {
        let key = model::response_key(&self.summary, ix)?;
        self.responses.as_ref()?.iter().find(|r| {
            r.path == key.path && r.iteration == key.iteration && r.occurrence == key.occurrence
        })
    }
}

/// Two runs compared.
pub struct CompareView {
    /// Older run.
    pub a: RunMeta,
    /// Newer run.
    pub b: RunMeta,
    /// Full summary of the newer run (for failure packet generation).
    pub summary_b: RunSummary,
    /// The differences.
    pub cmp: Comparison,
    /// Cross-service diff (assertions, outcomes, DB/Kafka/Redis steps, published evidence, latency).
    pub cross_service: CrossServiceDiff,
    /// Response differences, or why they cannot be shown.
    pub responses: Result<RunDiff, String>,
    /// Request expanded in the response list (index into `responses.requests`).
    pub open_req: Option<usize>,
    /// Older run is the baseline.
    pub against_baseline: bool,
    /// Git branch of the collection when compared, if inside a repo.
    pub git_ref: Option<String>,
    /// Known secret values from the collection's environment/keychain for redacting packets.
    pub known_secrets: Vec<String>,
}

/// A run in progress.
pub struct Live {
    /// Configuration name.
    pub name: String,
    /// Results expected.
    pub expected: usize,
    /// Results received.
    pub done: usize,
    /// Failing requests so far.
    pub failed: usize,
    /// Most recent failure texts.
    pub failures: Vec<String>,
    /// Cancel handle.
    pub cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// Bumped per run so a stale task cannot write into a newer one.
    pub id: u64,
}

/// An option in the "add to selection" picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickItem {
    /// Path stored in the configuration.
    pub path: String,
    /// Label with indent.
    pub label: String,
    /// Folder or request.
    pub folder: bool,
}

/// The configuration editor.
pub struct Editor {
    /// File being edited (none for a new configuration).
    pub path: Option<PathBuf>,
    /// Structured fields (text fields are read from the inputs on save).
    pub cfg: RunConfig,
    /// Name input.
    pub name: Entity<InputState>,
    /// Description input.
    pub desc: Entity<InputState>,
    /// Data file input (path relative to the collection).
    pub data: Entity<InputState>,
    /// `KEY=VALUE` lines.
    pub vars: Entity<InputState>,
    /// `name=a,b,c` lines.
    pub matrix: Entity<InputState>,
    /// The "add to selection" list is open.
    pub picker: bool,
    /// Validation message.
    pub error: Option<String>,
    _subs: Vec<Subscription>,
}

/// The "Run with..." form.
pub struct RunWith {
    /// Configuration index.
    pub index: usize,
    /// Environment to use.
    pub env: Option<String>,
    /// `KEY=VALUE` override lines.
    pub vars: Entity<InputState>,
}

/// The Runs window entity.
pub struct RunsView {
    pub(crate) ctx: Option<RunsContext>,
    pub(crate) tz_offset_min: i32,
    pub(crate) collection: Option<Arc<Collection>>,
    pub(crate) env_names: Vec<String>,
    pub(crate) pick_items: Vec<PickItem>,
    pub(crate) configs: Vec<(PathBuf, RunConfig)>,
    pub(crate) sel: Sel,
    /// Newest first, meta only.
    pub(crate) all_runs: Vec<RunMeta>,
    pub(crate) pane: Pane,
    pub(crate) detail: Option<Detail>,
    pub(crate) detail_loading: Option<String>,
    pub(crate) detail_tab: DetailTab,
    pub(crate) inspect_tab: InspectTab,
    /// Trends over recent saved runs of the open run's configuration.
    pub(crate) trends: Option<Vec<rigel_engine::trends::RequestTrend>>,
    pub(crate) trends_loading: bool,
    pub(crate) toggled: HashSet<usize>,
    pub(crate) only_failed: bool,
    pub(crate) rows: Vec<model::Row>,
    pub(crate) compare_pick: Option<String>,
    pub(crate) compare: Option<CompareView>,
    pub(crate) editor: Option<Editor>,
    pub(crate) run_with: Option<RunWith>,
    pub(crate) live: Option<Live>,
    pub(crate) next_id: u64,
    pub(crate) retention: Retention,
    pub(crate) confirm_delete: Option<usize>,
    pub(crate) note: Option<(NoteKind, SharedString)>,
    pub(crate) note_seq: u64,
    /// Sequence id while the "Copied failure packet" confirmation is active.
    pub(crate) packet_copied: Option<u64>,
    pub(crate) packet_copy_seq: u64,
    pub(crate) scroll_history: UniformListScrollHandle,
    pub(crate) scroll_rows: UniformListScrollHandle,
    pub(crate) scroll_timeline: UniformListScrollHandle,
}

impl RunsView {
    /// Create an empty window; call [`set_context`](Self::set_context) to fill it.
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            ctx: None,
            tz_offset_min: crate::panels::host::tz_offset_min(),
            collection: None,
            env_names: Vec::new(),
            pick_items: Vec::new(),
            configs: Vec::new(),
            sel: Sel::All,
            all_runs: Vec::new(),
            pane: Pane::Empty,
            detail: None,
            detail_loading: None,
            detail_tab: DetailTab::Results,
            inspect_tab: InspectTab::Details,
            trends: None,
            trends_loading: false,
            toggled: HashSet::new(),
            only_failed: false,
            rows: Vec::new(),
            compare_pick: None,
            compare: None,
            editor: None,
            run_with: None,
            live: None,
            next_id: 0,
            retention: Retention::default(),
            confirm_delete: None,
            note: None,
            note_seq: 0,
            packet_copied: None,
            packet_copy_seq: 0,
            scroll_history: UniformListScrollHandle::new(),
            scroll_rows: UniformListScrollHandle::new(),
            scroll_timeline: UniformListScrollHandle::new(),
        }
    }

    /// Point the window at a collection and (re)load configurations and history.
    pub fn set_context(&mut self, ctx: RunsContext, cx: &mut Context<Self>) {
        let changed = self.ctx.as_ref().map(|c| &c.root) != Some(&ctx.root);
        self.ctx = Some(ctx);
        if changed {
            self.sel = Sel::All;
            self.pane = Pane::Empty;
            self.detail = None;
            self.compare = None;
            self.editor = None;
            self.run_with = None;
        }
        self.reload(cx);
        if changed {
            self.play_scene(cx);
        }
    }

    /// Re-read configurations, the collection and the history in the background.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        let root = ctx.root.clone();
        let job = runtime().spawn_blocking(move || {
            let configs = rigel_model::run_config::list_run_configs(&root);
            let runs = run_store::list_runs(&root, None, HISTORY_LIMIT);
            let retention = run_store::load_retention(&root);
            let collection = rigel_model::fs::load_collection(&root).ok();
            (configs, runs, retention, collection)
        });
        cx.spawn(async move |this, cx| {
            let Ok((configs, runs, retention, collection)) = job.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let keep = match this.sel {
                    Sel::Config(i) => this.configs.get(i).map(|(p, _)| p.clone()),
                    Sel::All => None,
                };
                this.configs = configs;
                this.all_runs = runs;
                this.retention = retention;
                if let Some(c) = collection {
                    this.env_names = c.environments.iter().map(|e| e.name.clone()).collect();
                    this.pick_items = pick_items(&c.root);
                    this.collection = Some(Arc::new(c));
                }
                if let Some(path) = keep {
                    this.sel = this
                        .configs
                        .iter()
                        .position(|(p, _)| *p == path)
                        .map_or(Sel::All, Sel::Config);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- derived data ---------------------------------------------------------

    /// Runs of the current selection, newest first.
    pub fn history(&self) -> Vec<&RunMeta> {
        match self.sel {
            Sel::All => self.all_runs.iter().collect(),
            Sel::Config(i) => match self.configs.get(i) {
                Some((_, c)) => self
                    .all_runs
                    .iter()
                    .filter(|m| m.config.as_deref() == Some(c.name.as_str()))
                    .collect(),
                None => vec![],
            },
        }
    }

    /// The selected configuration.
    pub fn selected_config(&self) -> Option<(&PathBuf, &RunConfig)> {
        match self.sel {
            Sel::Config(i) => self.configs.get(i).map(|(p, c)| (p, c)),
            Sel::All => None,
        }
    }

    /// Latest stored run of a configuration.
    pub fn latest_of(&self, name: &str) -> Option<&RunMeta> {
        self.all_runs
            .iter()
            .find(|m| m.config.as_deref() == Some(name))
    }

    fn root(&self) -> Option<PathBuf> {
        self.ctx.as_ref().map(|c| c.root.clone())
    }

    fn set_note(&mut self, kind: NoteKind, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.note_seq += 1;
        self.note = Some((kind, msg.into()));
        cx.notify();
    }

    fn note(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_note(NoteKind::Info, msg, cx);
    }

    fn note_ok(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_note(NoteKind::Ok, msg, cx);
    }

    fn note_err(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_note(NoteKind::Err, msg, cx);
    }

    // ---- selection ------------------------------------------------------------

    /// Select a configuration (or all runs) and show its history.
    pub fn select(&mut self, sel: Sel, cx: &mut Context<Self>) {
        self.sel = sel;
        self.confirm_delete = None;
        if matches!(self.pane, Pane::Editor | Pane::RunWith) {
            self.pane = Pane::Empty;
            self.editor = None;
            self.run_with = None;
        }
        cx.notify();
    }

    /// Load a stored run into the detail pane.
    pub fn open_run(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(root) = self.root() else { return };
        let id = id.to_owned();
        self.detail_loading = Some(id.clone());
        let job = runtime().spawn_blocking({
            let id = id.clone();
            move || {
                let meta = run_store::read_meta(&root, &id)?;
                let summary = run_store::load_summary(&root, &id)?;
                let snapshot = run_store::load_snapshot(&root, &id).unwrap_or_default();
                let known_secrets = collect_known_secrets(&root, meta.environment.as_deref());
                let extra = (
                    run_store::read_baseline_check(&root, &id),
                    baseline::is_baseline(&root, &id),
                    run_store::responses::has_responses(&root, &id),
                    rigel_vcs::Repo::open(&root)
                        .ok()
                        .and_then(|r| r.current_branch()),
                    known_secrets,
                );
                Ok::<_, std::io::Error>((meta, summary, snapshot, extra))
            }
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                if this.detail_loading.as_deref() != Some(id.as_str()) {
                    return;
                }
                this.detail_loading = None;
                match res {
                    Ok(Ok((
                        meta,
                        summary,
                        snapshot,
                        (baseline_check, is_baseline, has_responses, git_ref, known_secrets),
                    ))) => {
                        this.toggled.clear();
                        let mut timeline = Vec::with_capacity(summary.results.len());
                        for (i, r) in summary.results.iter().enumerate() {
                            timeline.push((i, None));
                            timeline.extend((0..r.steps.len()).map(|s| (i, Some(s))));
                        }
                        let max_ms = summary.results.iter().map(|r| r.time_ms).max().unwrap_or(1);
                        let selected = summary.results.iter().position(|r| r.failed());
                        this.detail = Some(Detail {
                            meta,
                            summary,
                            snapshot,
                            selected,
                            timeline,
                            max_ms: max_ms.max(1),
                            baseline_check,
                            is_baseline,
                            has_responses,
                            responses: None,
                            responses_loading: false,
                            body_viewer: None,
                            git_ref,
                            known_secrets,
                        });
                        if this.inspect_tab != InspectTab::Details {
                            this.load_responses(cx);
                        }
                        this.rebuild_rows();
                        this.pane = Pane::Detail;
                        this.compare = None;
                        this.trends = None;
                        if this.detail_tab == DetailTab::Trends {
                            this.load_trends(cx);
                        }
                    }
                    Ok(Err(e)) => this.note_err(format!("Cannot read the run: {e}"), cx),
                    Err(e) => this.note_err(format!("Cannot read the run: {e}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Load the trends of the open run's configuration (last 20 saved runs).
    pub fn load_trends(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        if self.trends_loading {
            return;
        }
        self.trends_loading = true;
        let config = d.meta.config.clone();
        let id = d.meta.id.clone();
        let job = runtime()
            .spawn_blocking(move || rigel_engine::trends::load(&root, config.as_deref(), 20));
        cx.spawn(async move |this, cx| {
            let res = job.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.trends_loading = false;
                // A different run was opened meanwhile: its tab reloads.
                if this.detail.as_ref().map(|d| d.meta.id.as_str()) == Some(id.as_str()) {
                    this.trends = Some(res);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Load the open run's stored responses (once) for the inspector.
    pub fn load_responses(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root() else { return };
        let Some(d) = self.detail.as_mut() else {
            return;
        };
        if d.responses.is_some() || d.responses_loading || !d.has_responses {
            return;
        }
        d.responses_loading = true;
        let id = d.meta.id.clone();
        let job = runtime().spawn_blocking({
            let id = id.clone();
            move || run_store::responses::load_responses(&root, &id)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                let Some(d) = this.detail.as_mut().filter(|d| d.meta.id == id) else {
                    return;
                };
                d.responses_loading = false;
                match res {
                    Ok(Ok(v)) => d.responses = Some(Arc::new(v)),
                    _ => {
                        d.has_responses = false;
                        this.note_err("Cannot read the stored responses.", cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Switch the request inspector between details, body and headers.
    pub fn set_inspect_tab(&mut self, tab: InspectTab, cx: &mut Context<Self>) {
        self.inspect_tab = tab;
        if tab != InspectTab::Details {
            self.load_responses(cx);
        }
        cx.notify();
    }

    /// Body viewer for the inspected request (built on first show).
    pub fn body_viewer(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::panels::response::viewer::Viewer>> {
        let d = self.detail.as_mut()?;
        let ix = d.selected?;
        if let Some((i, v)) = &d.body_viewer
            && *i == ix
        {
            return Some(v.clone());
        }
        let r = d.stored_response(ix)?;
        let body = r.body.clone()?;
        let looks_json = r.header("content-type").is_some_and(|c| c.contains("json"))
            || body.trim_start().starts_with(['{', '[']);
        let doc = crate::json::Doc::build(body.into_bytes(), looks_json);
        let v = cx.new(|cx| crate::panels::response::viewer::Viewer::new(doc, cx));
        d.body_viewer = Some((ix, v.clone()));
        Some(v)
    }

    /// Pin the open run as the baseline of its configuration.
    pub fn pin_baseline(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        match baseline::pin_baseline(&root, &d.meta.id) {
            Ok(key) => {
                if let Some(d) = self.detail.as_mut() {
                    d.is_baseline = true;
                    d.baseline_check = None;
                }
                self.note_ok(format!("Pinned as the baseline of {key}."), cx);
            }
            Err(e) => self.note_err(format!("Cannot pin: {e}"), cx),
        }
    }

    /// Remove the open run's pin.
    pub fn unpin_baseline(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        let cfg = d.meta.config.clone();
        match baseline::unpin_baseline(&root, cfg.as_deref()) {
            Ok(_) => {
                if let Some(d) = self.detail.as_mut() {
                    d.is_baseline = false;
                }
                self.note("Baseline removed.", cx);
            }
            Err(e) => self.note_err(format!("Cannot unpin: {e}"), cx),
        }
    }

    /// Compare the open run with its configuration's baseline.
    pub fn compare_with_baseline(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else { return };
        match d.baseline_check.as_ref().map(|c| c.baseline.clone()) {
            Some(base) => {
                let id = d.meta.id.clone();
                self.compare_runs(&base, &id, cx);
            }
            None => self.note("No baseline to compare with.", cx),
        }
    }

    /// Expand or collapse one request in the response diff.
    pub fn toggle_compare_req(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(c) = self.compare.as_mut() {
            c.open_req = if c.open_req == Some(ix) {
                None
            } else {
                Some(ix)
            };
        }
        cx.notify();
    }

    /// Recompute the results tree after a toggle or filter change.
    pub fn rebuild_rows(&mut self) {
        self.rows = match &self.detail {
            Some(d) => model::rows(&d.summary, &self.toggled, self.only_failed),
            None => vec![],
        };
    }

    /// Mark a run as the "A" side of a comparison, or complete one.
    pub fn pick_for_compare(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.compare_pick.take() {
            Some(first) if first != id => {
                // Older run on the left.
                let (a, b) = if first.as_str() < id {
                    (first, id.to_owned())
                } else {
                    (id.to_owned(), first)
                };
                self.compare_runs(&a, &b, cx);
            }
            Some(_) => {}
            None => {
                self.compare_pick = Some(id.to_owned());
                self.note("Pick a second run to compare with.", cx);
            }
        }
        cx.notify();
    }

    /// Compare an older run `a` with a newer run `b`.
    pub fn compare_runs(&mut self, a: &str, b: &str, cx: &mut Context<Self>) {
        let Some(root) = self.root() else { return };
        let (a, b) = (a.to_owned(), b.to_owned());
        let job = runtime().spawn_blocking(move || {
            let (ma, mb) = (
                run_store::read_meta(&root, &a)?,
                run_store::read_meta(&root, &b)?,
            );
            let summary_a = run_store::load_summary(&root, &a)?;
            let summary_b = run_store::load_summary(&root, &b)?;
            let cmp = run_store::compare(&summary_a, &summary_b);
            let cross_service = run_store::diff::diff_summaries(&summary_a, &summary_b);
            let responses = run_store::diff::diff_runs(&root, &a, &b).map_err(|e| e.to_string());
            let against_baseline =
                baseline::baseline_for(&root, mb.config.as_deref()).as_deref() == Some(a.as_str());
            let git_ref = rigel_vcs::Repo::open(&root)
                .ok()
                .and_then(|r| r.current_branch());
            let mut known_secrets = collect_known_secrets(&root, mb.environment.as_deref());
            if ma.environment != mb.environment {
                known_secrets.extend(collect_known_secrets(&root, ma.environment.as_deref()));
                known_secrets.sort();
                known_secrets.dedup();
            }
            // Open the first changed request.
            let open_req = responses
                .as_ref()
                .ok()
                .and_then(|d| d.requests.iter().position(|r| r.differs()));
            Ok::<_, std::io::Error>(CompareView {
                a: ma,
                b: mb,
                summary_b,
                cmp,
                cross_service,
                responses,
                open_req,
                against_baseline,
                git_ref,
                known_secrets,
            })
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(c)) => {
                        this.compare = Some(c);
                        this.pane = Pane::Compare;
                        this.note = None;
                    }
                    Ok(Err(e)) => this.note_err(format!("Cannot compare: {e}"), cx),
                    Err(e) => this.note_err(format!("Cannot compare: {e}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Compare the open run with the run before it (same configuration).
    pub fn compare_with_previous(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else { return };
        let id = d.meta.id.clone();
        let cfg = d.meta.config.clone();
        let prev = self
            .all_runs
            .iter()
            .filter(|m| m.config == cfg)
            .skip_while(|m| m.id != id)
            .nth(1)
            .map(|m| m.id.clone());
        match prev {
            Some(p) => self.compare_runs(&p, &id, cx),
            None => self.note("No earlier run to compare with.", cx),
        }
    }

    // ---- running --------------------------------------------------------------

    /// Run the selected saved configuration.
    pub fn run_selected(&mut self, cx: &mut Context<Self>) {
        let Some((path, cfg)) = self.selected_config().map(|(p, c)| (p.clone(), c.clone())) else {
            self.note("Select a run configuration first.", cx);
            return;
        };
        let file = self.rel_of(&path);
        self.run_config(cfg, Some(file), BTreeMap::new(), None, None, cx);
    }

    /// `path` relative to the collection, with `/` separators on every OS (it is shown,
    /// stored in run records and used in `rigel run --config <path>`).
    fn rel_of(&self, path: &std::path::Path) -> String {
        match &self.ctx {
            Some(c) => match path.strip_prefix(&c.root) {
                Ok(rel) => rel
                    .components()
                    .map(|p| p.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
                Err(_) => path.to_string_lossy().into_owned(),
            },
            None => path.to_string_lossy().into_owned(),
        }
    }

    /// Start a run of `config`; results stream into the live pane and the record.
    pub fn run_config(
        &mut self,
        config: RunConfig,
        config_file: Option<String>,
        overrides: BTreeMap<String, String>,
        seed: Option<u64>,
        rerun_of: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ctx) = self.ctx.clone() else { return };
        if self.live.is_some() {
            self.note("A run is already in progress.", cx);
            return;
        }
        self.next_id += 1;
        let id = self.next_id;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
        let (ctx_tx, crx) = tokio::sync::oneshot::channel::<()>();
        self.live = Some(Live {
            name: config.name.clone(),
            expected: 0,
            done: 0,
            failed: 0,
            failures: Vec::new(),
            cancel: Some(ctx_tx),
            id,
        });
        self.pane = Pane::Live;
        self.note = None;
        let job = RunJob {
            root: ctx.root.clone(),
            config,
            config_file,
            overrides,
            seed,
            rerun_of,
            trust: ctx.trust,
        };
        // The engine future is not `Send`: drive it on a blocking thread.
        runtime().spawn_blocking(move || exec::execute(job, tx, crx));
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
        if self.live.as_ref().map(|l| l.id) != Some(id) {
            return false;
        }
        let mut finished = false;
        match msg {
            Msg::Started(n) => {
                if let Some(l) = self.live.as_mut() {
                    l.expected = n;
                }
            }
            Msg::Result(r) => {
                if let Some(l) = self.live.as_mut() {
                    l.done += 1;
                    if r.failed() {
                        l.failed += 1;
                        if l.failures.len() < 8 {
                            l.failures.push(format!(
                                "{}: {}",
                                r.name,
                                model::failure_text(&r).unwrap_or_default()
                            ));
                        }
                    }
                }
            }
            Msg::Done(meta) => {
                self.live = None;
                finished = true;
                self.reload(cx);
                self.open_run(&meta.id, cx);
            }
            Msg::Error(e) => {
                self.live = None;
                finished = true;
                self.pane = Pane::Empty;
                self.note_err(e, cx);
            }
            Msg::Cancelled => {
                self.live = None;
                finished = true;
                self.pane = Pane::Empty;
                self.note("Run stopped; nothing was recorded.", cx);
            }
        }
        cx.notify();
        !finished
    }

    /// Stop the run in progress.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.live.as_mut().and_then(|l| l.cancel.take()) {
            let _ = tx.send(());
        }
        cx.notify();
    }

    /// Repeat the open run with the configuration and seed it used.
    pub fn rerun(&mut self, failed_only: bool, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else { return };
        let mut cfg = d
            .snapshot
            .config
            .clone()
            .unwrap_or_else(|| RunConfig::named(d.meta.config.clone().unwrap_or_default()));
        if cfg.name.is_empty() {
            cfg.name = "Ad hoc".into();
        }
        if cfg.environment.is_none() {
            cfg.environment = d.snapshot.environment.clone();
        }
        if failed_only {
            let failed = model::failed_paths(&d.summary);
            if failed.is_empty() {
                self.note("Nothing failed in this run.", cx);
                return;
            }
            cfg.selection = failed;
            cfg.name = format!("{} (failed only)", cfg.name);
            cfg.matrix.clear();
        }
        let (file, overrides, seed, id) = (
            d.snapshot.config_file.clone(),
            d.snapshot.overrides.clone(),
            d.meta.seed,
            d.meta.id.clone(),
        );
        self.run_config(cfg, file, overrides, Some(seed), Some(id), cx);
    }

    // ---- exports --------------------------------------------------------------

    /// Inline secret values from the currently loaded collection environments.
    fn collection_secrets(&self) -> Vec<String> {
        let Some(c) = &self.collection else {
            return Vec::new();
        };
        c.environments
            .iter()
            .flat_map(|e| e.variables.iter())
            .filter(|v| v.secret && !v.value.is_empty())
            .map(|v| v.value.clone())
            .collect()
    }

    /// Copy a compact, secret-masked Markdown failure packet for pasting into
    /// an AI coding agent (works in both Run Detail and Run Compare views).
    pub fn copy_failure_packet(&mut self, cx: &mut Context<Self>) -> bool {
        let mut secrets = self.collection_secrets();
        let packet = match self.pane {
            Pane::Detail => self.detail.as_ref().map(|d| {
                secrets.extend(d.known_secrets.iter().cloned());
                secrets.sort();
                secrets.dedup();
                model::detail_failure_packet(
                    &d.meta,
                    &d.summary,
                    &d.snapshot,
                    d.git_ref.as_deref(),
                    &secrets,
                )
            }),
            Pane::Compare => self.compare.as_ref().map(|c| {
                secrets.extend(c.known_secrets.iter().cloned());
                secrets.sort();
                secrets.dedup();
                model::compare_failure_packet(
                    &c.a,
                    &c.b,
                    &c.summary_b,
                    &c.cmp,
                    &c.cross_service,
                    c.responses.as_ref().ok(),
                    c.against_baseline,
                    c.git_ref.as_deref(),
                    &secrets,
                )
            }),
            _ => None,
        };
        let Some(md) = packet else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        self.packet_copy_seq += 1;
        let seq = self.packet_copy_seq;
        self.packet_copied = Some(seq);
        self.note_ok("Copied failure packet for agent.", cx);
        let nseq = self.note_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2500))
                .await;
            this.update(cx, |this, cx| {
                let mut changed = false;
                if this.packet_copied == Some(seq) {
                    this.packet_copied = None;
                    changed = true;
                }
                if this.note_seq == nseq {
                    this.note = None;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        true
    }

    /// Copy `rigel run --config ...` for the open run or selected configuration.
    pub fn copy_cli(&mut self, cx: &mut Context<Self>) {
        let rel = self
            .detail
            .as_ref()
            .filter(|_| self.pane == Pane::Detail)
            .and_then(|d| d.snapshot.config_file.clone())
            .or_else(|| self.selected_config().map(|(p, _)| self.rel_of(p)));
        match rel {
            Some(rel) => {
                cx.write_to_clipboard(ClipboardItem::new_string(model::cli_command(&rel)));
                self.note_ok(format!("Copied: {}", model::cli_command(&rel)), cx);
            }
            None => self.note("This run was not started from a saved configuration.", cx),
        }
    }

    /// Open the stored HTML report in the default browser.
    pub fn open_report(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        let p = run_store::record_file(&root, &d.meta.id, "report.html");
        cx.open_url(&format!("file://{}", p.display()));
    }

    /// Save a copy of a record file (`junit.xml`, `summary.json`, `report.html`).
    pub fn export(&mut self, file: &'static str, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        let src = run_store::record_file(&root, &d.meta.id, file);
        let suggested = format!("{}-{file}", d.meta.id);
        let dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else { return };
            let res = runtime()
                .spawn_blocking(move || std::fs::copy(&src, &dest).map(|_| dest))
                .await;
            this.update(cx, |this, cx| match res {
                Ok(Ok(p)) => this.note_ok(format!("Saved to {}", p.display()), cx),
                Ok(Err(e)) => this.note_err(format!("Export failed: {e}"), cx),
                Err(e) => this.note_err(format!("Export failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Delete the open run's record.
    pub fn delete_run(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(d)) = (self.root(), &self.detail) else {
            return;
        };
        let id = d.meta.id.clone();
        let _ = run_store::delete_run(&root, &id);
        self.detail = None;
        self.pane = Pane::Empty;
        self.reload(cx);
    }

    /// Change the retention setting and prune now.
    pub fn set_retention(&mut self, keep: usize, cx: &mut Context<Self>) {
        let Some(root) = self.root() else { return };
        self.retention.keep_last = Some(keep.clamp(1, 1000));
        let r = self.retention;
        let job = runtime().spawn_blocking(move || {
            run_store::save_retention(&root, r)?;
            run_store::prune(&root, r, run_store::now_ms())
        });
        cx.spawn(async move |this, cx| {
            let _ = job.await;
            this.update(cx, |this, cx| this.reload(cx)).ok();
        })
        .detach();
        cx.notify();
    }

    // ---- configuration management --------------------------------------------

    /// Open the editor for a new configuration.
    pub fn new_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut cfg = RunConfig::named(model::unique_name(
            &self
                .configs
                .iter()
                .map(|(_, c)| c.clone())
                .collect::<Vec<_>>(),
            "New run",
        ));
        cfg.environment = self.ctx.as_ref().and_then(|c| c.env_name.clone());
        self.open_editor(None, cfg, window, cx);
    }

    /// Open the editor for the selected configuration.
    pub fn edit_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((p, c)) = self.selected_config().map(|(p, c)| (p.clone(), c.clone())) {
            self.open_editor(Some(p), c, window, cx);
        }
    }

    fn open_editor(
        &mut self,
        path: Option<PathBuf>,
        cfg: RunConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mk = |window: &mut Window,
                  cx: &mut Context<Self>,
                  text: String,
                  ph: &'static str,
                  multi: bool| {
            cx.new(|cx| {
                let mut st = InputState::new(window, cx).placeholder(ph);
                if multi {
                    st = st.multi_line(true);
                }
                st.set_value(text, window, cx);
                st
            })
        };
        let name = mk(window, cx, cfg.name.clone(), "Name", false);
        let desc = mk(
            window,
            cx,
            cfg.description.clone(),
            "What this run is for",
            false,
        );
        let data = mk(
            window,
            cx,
            cfg.data_file.clone().unwrap_or_default(),
            "data/users.csv (relative to the project)",
            false,
        );
        let vars = mk(
            window,
            cx,
            model::format_kv(&cfg.variables),
            "KEY=VALUE, one per line",
            true,
        );
        let matrix = mk(
            window,
            cx,
            model::format_matrix(&cfg.matrix),
            "region=eu,us (one variable per line)",
            true,
        );
        let subs = [&name, &desc, &data, &vars, &matrix]
            .into_iter()
            .map(|i| {
                cx.subscribe(i, |_: &mut Self, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        self.editor = Some(Editor {
            path,
            cfg,
            name,
            desc,
            data,
            vars,
            matrix,
            picker: false,
            error: None,
            _subs: subs,
        });
        self.pane = Pane::Editor;
        cx.notify();
    }

    /// Validate and write the editor's configuration.
    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(ed)) = (self.root(), self.editor.as_mut()) else {
            return;
        };
        let mut cfg = ed.cfg.clone();
        cfg.name = ed.name.read(cx).value().trim().to_owned();
        cfg.description = ed.desc.read(cx).value().trim().to_owned();
        let data = ed.data.read(cx).value().trim().to_owned();
        cfg.data_file = (!data.is_empty()).then_some(data);
        cfg.variables = model::parse_kv(&ed.vars.read(cx).value());
        cfg.matrix = model::parse_matrix(&ed.matrix.read(cx).value());
        if cfg.name.is_empty() {
            ed.error = Some("Give the configuration a name.".into());
            cx.notify();
            return;
        }
        let old = ed.path.clone();
        let others: Vec<RunConfig> = self
            .configs
            .iter()
            .filter(|(p, _)| Some(p) != old.as_ref())
            .map(|(_, c)| c.clone())
            .collect();
        if others.iter().any(|c| c.slug() == cfg.slug()) {
            if let Some(ed) = self.editor.as_mut() {
                ed.error = Some("Another configuration already uses this name.".into());
            }
            cx.notify();
            return;
        }
        let res = rigel_model::run_config::save_run_config(&root, &cfg);
        match res {
            Ok(new_path) => {
                if let Some(o) = old.filter(|o| *o != new_path) {
                    let _ = rigel_model::run_config::delete_run_config(&o);
                }
                self.editor = None;
                self.pane = Pane::Empty;
                self.note_ok(format!("Saved {RUNS_DIR}/{}.run.toml", cfg.slug()), cx);
                // Select the saved file once the list reloads.
                let job = runtime().spawn_blocking({
                    let root = root.clone();
                    move || rigel_model::run_config::list_run_configs(&root)
                });
                cx.spawn(async move |this, cx| {
                    let Ok(list) = job.await else { return };
                    this.update(cx, |this, cx| {
                        this.configs = list;
                        if let Some(i) = this.configs.iter().position(|(p, _)| *p == new_path) {
                            this.sel = Sel::Config(i);
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            Err(e) => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.error = Some(e.to_string());
                }
                cx.notify();
            }
        }
    }

    /// Duplicate the selected configuration as "<name> copy".
    pub fn duplicate_config(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some((_, cfg))) = (self.root(), self.selected_config()) else {
            return;
        };
        let mut copy = cfg.clone();
        let all: Vec<RunConfig> = self.configs.iter().map(|(_, c)| c.clone()).collect();
        copy.name = model::unique_name(&all, &format!("{} copy", cfg.name));
        match rigel_model::run_config::save_run_config(&root, &copy) {
            Ok(path) => {
                self.configs.push((path, copy));
                self.configs.sort_by(|a, b| a.0.cmp(&b.0));
                self.note_ok("Duplicated.", cx);
            }
            Err(e) => self.note_err(format!("Cannot duplicate: {e}"), cx),
        }
    }

    /// Delete the configuration at `ix` (second click confirms).
    pub fn delete_config(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.confirm_delete != Some(ix) {
            self.confirm_delete = Some(ix);
            cx.notify();
            return;
        }
        self.confirm_delete = None;
        if let Some((p, _)) = self.configs.get(ix).cloned() {
            match rigel_model::run_config::delete_run_config(&p) {
                Ok(()) => {
                    self.configs.remove(ix);
                    self.sel = Sel::All;
                    self.note("Run configuration deleted (run history is kept).", cx);
                }
                Err(e) => self.note_err(format!("Cannot delete: {e}"), cx),
            }
        }
    }

    /// Open the "Run with..." form for the selected configuration.
    pub fn open_run_with(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Sel::Config(index) = self.sel else {
            self.note("Select a run configuration first.", cx);
            return;
        };
        let Some((_, cfg)) = self.configs.get(index) else {
            return;
        };
        let env = cfg.environment.clone();
        let vars = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("KEY=VALUE overrides for this run only")
        });
        self.run_with = Some(RunWith { index, env, vars });
        self.pane = Pane::RunWith;
        cx.notify();
    }

    /// Run the "Run with..." form.
    pub fn submit_run_with(&mut self, cx: &mut Context<Self>) {
        let Some(rw) = &self.run_with else { return };
        let Some((path, cfg)) = self.configs.get(rw.index).cloned() else {
            return;
        };
        let mut cfg = cfg;
        cfg.environment = rw.env.clone();
        let overrides = model::parse_kv(&rw.vars.read(cx).value());
        let file = self.rel_of(&path);
        self.run_with = None;
        self.run_config(cfg, Some(file), overrides, None, None, cx);
    }
}

/// Collect known secret values for the collection and `env_name` (from inline
/// environment variables, personal `.local/` overlays, and the keychain).
/// Blocking: call off the UI thread (inside `spawn_blocking`).
fn collect_known_secrets(root: &std::path::Path, env_name: Option<&str>) -> Vec<String> {
    let Ok(collection) = rigel_model::fs::load_collection(root) else {
        return Vec::new();
    };
    let mut secrets: Vec<String> = collection
        .environments
        .iter()
        .flat_map(|e| e.variables.iter())
        .filter(|v| v.secret && !v.value.is_empty())
        .map(|v| v.value.clone())
        .collect();
    let target_env = env_name
        .and_then(|n| collection.environment(n).cloned())
        .or_else(|| {
            let chosen = rigel_model::project::context_for(root)
                .ok()
                .and_then(|ctx| ctx.selected_environment().map(str::to_owned));
            let ix = crate::panels::env::grid::pick_selected(
                &collection.environments,
                chosen.as_deref(),
            );
            ix.and_then(|i| collection.environments.get(i)).cloned()
        });
    if let Some(env) = target_env {
        let mut opts = rigel_engine::runner::RunOptions {
            environment: Some(env),
            ..Default::default()
        };
        secrets.extend(crate::panels::env::host::fill_run_secrets(root, &mut opts));
    }
    secrets.sort();
    secrets.dedup();
    secrets
}

/// Folders and requests of the collection, depth first, for the picker.
pub fn pick_items(root: &Folder) -> Vec<PickItem> {
    fn walk(f: &Folder, depth: usize, out: &mut Vec<PickItem>) {
        for item in &f.items {
            match item {
                Item::Folder(sub) => {
                    out.push(PickItem {
                        path: sub.path.clone(),
                        label: format!("{}{}", "    ".repeat(depth), sub.name),
                        folder: true,
                    });
                    walk(sub, depth + 1, out);
                }
                Item::Request(r) => out.push(PickItem {
                    path: r.path.clone(),
                    label: format!(
                        "{}{}  {}",
                        "    ".repeat(depth),
                        r.request.method,
                        r.request.name
                    ),
                    folder: false,
                }),
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out
}
