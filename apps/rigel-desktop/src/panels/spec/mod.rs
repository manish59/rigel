//! API design window: OpenAPI spec editor with live diagnostics and outline,
//! lint problems with rule configuration and SARIF export, spec diff with
//! breaking changes, OpenAPI-driven test generation, documentation site
//! generation and the contract-check switch. State and actions live here;
//! drawing is in [`view`].

pub mod demo;
pub mod logic;
mod view;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, Subscription, Window};
use gpui_component::input::InputState;
use rigel_app_core::editor::Language;
use rigel_spec::Spec;
use rigel_spec::diff::DiffReport;
use rigel_spec::docs::{self, DocsOptions};
use rigel_spec::lint::{self, LintConfig, RuleSetting};
use rigel_spec::testgen::{self, CaseKind, GenOptions, GeneratedTest};

use crate::exec::runtime;
use crate::widgets::editor::{CodeEditor, Edited};
use logic::Analysis;

/// The tabs of the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    /// Spec text, outline and diagnostics summary.
    Editor,
    /// Lint findings and rule configuration.
    Problems,
    /// Breaking-change view against another spec.
    Diff,
    /// Test generation.
    Tests,
    /// Documentation site.
    Docs,
    /// Contract checking of sends and runs.
    Contract,
}

impl Tab {
    /// Every tab in display order.
    pub const ALL: [Tab; 6] = [
        Tab::Editor,
        Tab::Problems,
        Tab::Diff,
        Tab::Tests,
        Tab::Docs,
        Tab::Contract,
    ];

    /// Tab title.
    pub fn label(self) -> &'static str {
        match self {
            Tab::Editor => "Editor",
            Tab::Problems => "Problems",
            Tab::Diff => "Changes",
            Tab::Tests => "Test generation",
            Tab::Docs => "Documentation",
            Tab::Contract => "Contract",
        }
    }

    /// Name used by `RIGEL_OPEN_TOOL=spec-<name>`.
    pub fn from_name(name: &str) -> Option<Tab> {
        Some(match name {
            "editor" => Tab::Editor,
            "problems" | "lint" => Tab::Problems,
            "diff" | "changes" => Tab::Diff,
            "tests" | "testgen" => Tab::Tests,
            "docs" => Tab::Docs,
            "contract" => Tab::Contract,
            _ => return None,
        })
    }
}

/// Which spec picker is open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picker {
    /// The spec being edited.
    Spec,
    /// The baseline of the diff.
    Base,
}

/// What the window tells its host.
pub enum SpecEvent {
    /// Files were written under the collection (refresh the tree).
    Wrote,
}

/// A written-files summary shown in the tab that wrote them.
pub(crate) struct Note {
    pub text: String,
    pub error: bool,
}

/// The API design window entity.
pub struct SpecView {
    pub(crate) root: PathBuf,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) editor: Entity<CodeEditor>,
    pub(crate) dirty: bool,
    pub(crate) analysis: Analysis,
    gen_: u64,
    /// Bumped per preview, diff or docs refresh so a slow, stale job cannot overwrite a newer one.
    job_gen: u64,
    pub(crate) cfg: LintConfig,
    pub(crate) cfg_path: PathBuf,
    pub(crate) tab: Tab,
    pub(crate) picker: Option<Picker>,
    /// Problems filter: 0 all, 1 errors, 2 warnings, 3 other.
    pub(crate) sev: usize,
    pub(crate) show_rules: bool,
    pub(crate) base: Option<PathBuf>,
    pub(crate) diff: Option<Result<DiffReport, String>>,
    pub(crate) only_breaking: bool,
    pub(crate) kinds: BTreeSet<CaseKind>,
    pub(crate) target: Entity<InputState>,
    pub(crate) preview: Vec<GeneratedTest>,
    pub(crate) preview_sel: usize,
    pub(crate) docs_title: Entity<InputState>,
    pub(crate) docs_out: Entity<InputState>,
    pub(crate) docs_files: Vec<(String, usize)>,
    pub(crate) docs_written: Option<PathBuf>,
    pub(crate) note: Option<Note>,
    polling: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SpecEvent> for SpecView {}

impl SpecView {
    /// Create the window (no collection yet; see [`SpecView::set_root`]).
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| CodeEditor::new("", Language::Text, cx));
        let sub = cx.subscribe(&editor, |this: &mut Self, _, _: &Edited, cx| {
            this.on_edit(cx)
        });
        let target = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("tests/generated")
                .default_value("tests/generated")
        });
        let docs_title =
            cx.new(|cx| InputState::new(window, cx).placeholder("Title (default: the spec's)"));
        let docs_out = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("docs-site")
                .default_value("docs-site")
        });
        Self {
            root: PathBuf::new(),
            files: Vec::new(),
            path: None,
            editor,
            dirty: false,
            analysis: Analysis::default(),
            gen_: 0,
            job_gen: 0,
            cfg: LintConfig::default(),
            cfg_path: PathBuf::new(),
            tab: Tab::Editor,
            picker: None,
            sev: 0,
            show_rules: false,
            base: None,
            diff: None,
            only_breaking: false,
            kinds: CaseKind::ALL.into_iter().collect(),
            target,
            preview: Vec::new(),
            preview_sel: 0,
            docs_title,
            docs_out,
            docs_files: Vec::new(),
            docs_written: None,
            note: None,
            polling: false,
            _subs: vec![sub],
        }
    }

    /// Point the window at a collection: lists its specs and opens the first
    /// when nothing is open yet.
    pub fn set_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.root == root && !self.files.is_empty() {
            return;
        }
        if self.root != root {
            self.path = None;
            self.dirty = false;
            self.analysis = Analysis::default();
            self.preview.clear();
            self.diff = None;
            self.base = None;
        }
        self.root = root.clone();
        let job = runtime().spawn_blocking(move || logic::discover_specs(&root));
        cx.spawn(async move |this, cx| {
            let files = job.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.files = files;
                if this.path.is_none()
                    && let Some(first) = this.files.first().cloned()
                {
                    this.open_file(first, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Show `tab`.
    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.picker = None;
        self.note = None;
        match tab {
            Tab::Tests => self.refresh_preview(cx),
            Tab::Docs => self.refresh_docs(cx),
            Tab::Diff if self.base.is_some() => self.run_diff(cx),
            _ => {}
        }
        cx.notify();
    }

    pub(crate) fn say(&mut self, text: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.note = Some(Note {
            text: text.into(),
            error,
        });
        cx.notify();
    }

    /// Display name of `path` relative to the collection.
    pub(crate) fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    // ---- spec file ----------------------------------------------------------

    /// Open a spec file into the editor.
    pub fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let p2 = path.clone();
        let job = runtime().spawn_blocking(move || std::fs::read_to_string(&p2));
        self.picker = None;
        cx.spawn(async move |this, cx| {
            let res = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            this.update(cx, |this, cx| match res {
                Ok(text) => {
                    let lang = if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                    {
                        Language::Json
                    } else {
                        Language::Text
                    };
                    this.editor.update(cx, |e, cx| {
                        e.set_language(lang, cx);
                        e.set_text(&text, cx);
                    });
                    let (cfg, cfg_path) = logic::load_config(&path);
                    this.cfg = cfg;
                    this.cfg_path = cfg_path;
                    if !this.files.contains(&path) {
                        this.files.push(path.clone());
                    }
                    this.path = Some(path);
                    this.dirty = false;
                    this.note = None;
                    this.analyze(cx);
                    this.refresh_after_change(cx);
                }
                Err(e) => this.say(format!("Cannot read the spec: {e}"), true, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Ask for a spec file with the native dialog.
    pub fn browse(&mut self, for_base: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose an OpenAPI or Swagger file".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(p) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                if for_base {
                    this.set_base(p, cx);
                } else {
                    this.open_file(p, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.gen_ += 1;
        let g = self.gen_;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            this.update(cx, |this, cx| {
                if this.gen_ == g {
                    this.analyze(cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Re-run lint and outline on the current text.
    pub fn analyze(&mut self, cx: &mut Context<Self>) {
        self.gen_ += 1;
        let g = self.gen_;
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let cfg = self.cfg.clone();
        let job = runtime().spawn_blocking(move || logic::analyze(&text, dir.as_deref(), &cfg));
        cx.spawn(async move |this, cx| {
            let Ok(a) = job.await else { return };
            this.update(cx, |this, cx| {
                if this.gen_ == g {
                    this.analysis = a;
                    this.refresh_after_change(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn refresh_after_change(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Tests => self.refresh_preview(cx),
            Tab::Docs => self.refresh_docs(cx),
            Tab::Diff if self.base.is_some() => self.run_diff(cx),
            _ => {}
        }
    }

    /// Write the buffer back to its file.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let text = self.editor.read(cx).text();
        let job = runtime().spawn_blocking({
            let p = path.clone();
            move || rigel_model::fs::atomic_write(&p, text.as_bytes()).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(()) => {
                    this.dirty = false;
                    this.say(format!("Saved {}", this.rel(&path)), false, cx);
                }
                Err(e) => this.say(format!("Cannot save: {e}"), true, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Pretty-print the buffer (JSON specs; YAML is left as written).
    pub fn format(&mut self, cx: &mut Context<Self>) {
        let json = self.path.as_ref().is_some_and(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        });
        if !json {
            self.say(
                "Format works on JSON specs; YAML keeps your layout and comments",
                true,
                cx,
            );
            return;
        }
        let res = self.editor.update(cx, |e, cx| e.beautify(cx));
        match res {
            Ok(()) => self.say("Formatted", false, cx),
            Err(e) => self.say(format!("Cannot format: {}", e.message), true, cx),
        }
    }

    /// Move the caret to a 1-based line/column and show the editor.
    pub fn jump(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = Tab::Editor;
        let text = self.editor.read(cx).text();
        let off = rigel_spec::source::SourceMap::scan(text).offset_of(line, col);
        self.editor.update(cx, |e, cx| {
            e.reveal_bytes(off..off, cx);
            e.focus(window);
        });
        cx.notify();
    }

    // ---- problems -------------------------------------------------------------

    /// Turn a rule on or off and persist `.rigel-lint.toml`.
    pub fn set_rule_enabled(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        let mut s = self.cfg.setting(id).cloned().unwrap_or_default();
        s.enabled = Some(on);
        self.set_rule(id, s, cx);
    }

    /// Cycle a rule's severity (error, warning, info, hint) and persist.
    pub fn cycle_rule_severity(&mut self, id: &str, cx: &mut Context<Self>) {
        use rigel_spec::diag::Severity as S;
        let now = self
            .cfg
            .effective(id)
            .or_else(|| lint::rule(id).map(|r| r.severity));
        let next = match now {
            Some(S::Error) => S::Warning,
            Some(S::Warning) => S::Info,
            Some(S::Info) => S::Hint,
            _ => S::Error,
        };
        let mut s = self.cfg.setting(id).cloned().unwrap_or_default();
        s.severity = Some(next);
        s.enabled = Some(true);
        self.set_rule(id, s, cx);
    }

    fn set_rule(&mut self, id: &str, setting: RuleSetting, cx: &mut Context<Self>) {
        self.cfg.set(id, setting);
        if !self.cfg_path.as_os_str().is_empty() {
            match logic::save_config(&self.cfg_path, &self.cfg) {
                Ok(()) => {}
                Err(e) => self.say(format!("Cannot save the rule settings: {e}"), true, cx),
            }
        }
        self.analyze(cx);
    }

    /// Save the findings as SARIF 2.1.0 (GitHub code scanning).
    pub fn export_sarif(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let shown = self.rel(&path);
        let sarif = lint::render_sarif(&shown, &self.analysis.diags);
        let dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some("rigel-lint.sarif"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(out))) = rx.await else { return };
            this.update(cx, |this, cx| this.write_sarif(&sarif, &out, cx))
                .ok();
        })
        .detach();
    }

    /// Write `sarif` to `out` (the save dialog's answer) and say how it went.
    fn write_sarif(&mut self, sarif: &str, out: &Path, cx: &mut Context<Self>) {
        match std::fs::write(out, sarif) {
            Ok(()) => self.say(format!("Saved SARIF to {}", out.display()), false, cx),
            Err(e) => self.say(format!("Cannot save SARIF: {e}"), true, cx),
        }
    }

    /// What "Export SARIF…" does once the save dialog answered `out` (`--qa` driver).
    pub(crate) fn qa_save_sarif(&mut self, out: &Path, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let sarif = lint::render_sarif(&self.rel(&path), &self.analysis.diags);
        self.write_sarif(&sarif, out, cx);
    }

    // ---- diff -----------------------------------------------------------------

    /// Choose the baseline spec and compare.
    pub fn set_base(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.base = Some(path);
        self.picker = None;
        self.run_diff(cx);
    }

    /// Compare the baseline with the current buffer.
    pub fn run_diff(&mut self, cx: &mut Context<Self>) {
        let Some(base) = self.base.clone() else {
            return;
        };
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        self.job_gen += 1;
        let g = self.job_gen;
        let job =
            runtime().spawn_blocking(move || logic::diff_against(&base, &text, dir.as_deref()));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.job_gen != g {
                    return;
                }
                this.diff = Some(res);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- test generation --------------------------------------------------------

    fn gen_options(&self) -> GenOptions {
        GenOptions {
            kinds: self.kinds.clone(),
            ..GenOptions::default()
        }
    }

    /// Recompute the list of requests that would be written.
    pub fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let opts = self.gen_options();
        self.job_gen += 1;
        let g = self.job_gen;
        let job = runtime().spawn_blocking(move || {
            Spec::from_text(&text, dir.as_deref())
                .map(|s| testgen::generate(&s, &opts))
                .unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let Ok(list) = job.await else { return };
            this.update(cx, |this, cx| {
                if this.job_gen != g {
                    return;
                }
                this.preview_sel = this.preview_sel.min(list.len().saturating_sub(1));
                this.preview = list;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Include or exclude a kind of case.
    pub fn toggle_kind(&mut self, kind: CaseKind, cx: &mut Context<Self>) {
        if !self.kinds.remove(&kind) {
            self.kinds.insert(kind);
        }
        self.refresh_preview(cx);
    }

    /// Write the previewed requests into the target folder.
    pub fn generate(&mut self, cx: &mut Context<Self>) {
        let rel = self.target.read(cx).value().trim().to_owned();
        if rel.is_empty() || rel.starts_with('/') || rel.split('/').any(|s| s == "..") {
            self.say(
                "Choose a folder inside the collection, like tests/generated",
                true,
                cx,
            );
            return;
        }
        if self.preview.is_empty() {
            self.say(
                "Nothing to generate: pick at least one kind of test",
                true,
                cx,
            );
            return;
        }
        let target = self.root.join(&rel);
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let opts = self.gen_options();
        let job = runtime().spawn_blocking(move || {
            let spec = Spec::from_text(&text, dir.as_deref()).map_err(|e| e.message)?;
            let tests = testgen::generate(&spec, &opts);
            let n = tests.len();
            write_into_collection(&tests, &target).map(|()| n)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(n) => {
                    this.say(format!("Wrote {n} requests to {rel}"), false, cx);
                    cx.emit(SpecEvent::Wrote);
                }
                Err(e) => this.say(format!("Cannot generate: {e}"), true, cx),
            })
            .ok();
        })
        .detach();
    }

    // ---- documentation ---------------------------------------------------------

    /// Render the site in memory to list its files.
    pub fn refresh_docs(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let title = self.docs_title.read(cx).value().trim().to_owned();
        self.job_gen += 1;
        let g = self.job_gen;
        let job = runtime().spawn_blocking(move || {
            Spec::from_text(&text, dir.as_deref())
                .map(|s| docs_files(&s, &title))
                .unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let Ok(list) = job.await else { return };
            this.update(cx, |this, cx| {
                if this.job_gen != g {
                    return;
                }
                this.docs_files = list
                    .into_iter()
                    .map(|f| (f.path, f.contents.len()))
                    .collect();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Write the documentation site to the chosen folder.
    pub fn write_docs(&mut self, cx: &mut Context<Self>) {
        let rel = self.docs_out.read(cx).value().trim().to_owned();
        if rel.is_empty() || rel.split('/').any(|s| s == "..") {
            self.say("Choose an output folder inside the collection", true, cx);
            return;
        }
        let out = if Path::new(&rel).is_absolute() {
            PathBuf::from(&rel)
        } else {
            self.root.join(&rel)
        };
        let text = self.editor.read(cx).text();
        let dir = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let title = self.docs_title.read(cx).value().trim().to_owned();
        let out2 = out.clone();
        let job = runtime().spawn_blocking(move || {
            let spec = Spec::from_text(&text, dir.as_deref()).map_err(|e| e.message)?;
            let files = docs_files(&spec, &title);
            docs::write_site(&files, &out2).map_err(|e| e.to_string())?;
            Ok::<usize, String>(files.len())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(n) => {
                    this.docs_written = Some(out.clone());
                    this.say(format!("Wrote {n} files to {}", out.display()), false, cx);
                    cx.emit(SpecEvent::Wrote);
                }
                Err(e) => this.say(format!("Cannot write the site: {e}"), true, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Open the written site in the browser.
    pub fn open_docs(&mut self, cx: &mut Context<Self>) {
        if let Some(out) = &self.docs_written {
            cx.open_url(&format!("file://{}", out.join("index.html").display()));
        }
    }

    // ---- contract -----------------------------------------------------------------

    /// Use the open spec as the contract for sends and runs.
    pub fn use_as_contract(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.dirty {
            self.say(
                "Save the spec first: the contract is read from the file",
                true,
                cx,
            );
            return;
        }
        match logic::contract::set(&self.root, &path) {
            Ok(()) => self.say(
                format!("Checking sends and runs against {}", self.rel(&path)),
                false,
                cx,
            ),
            Err(e) => self.say(format!("Cannot use this spec: {e}"), true, cx),
        }
        self.start_polling(cx);
    }

    /// Switch contract checking on or off.
    pub fn set_contract_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        logic::contract::set_enabled(&self.root, on);
        cx.notify();
    }

    /// Re-render now and then while the Contract tab is open, so verdicts of
    /// sends and runs appear without a click.
    pub(crate) fn start_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.tab == Tab::Contract {
                            cx.notify();
                            true
                        } else {
                            this.polling = false;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }
}

/// Render the documentation site files.
fn docs_files(spec: &Spec, title: &str) -> Vec<docs::SiteFile> {
    docs::render(
        spec,
        &DocsOptions {
            title: (!title.is_empty()).then(|| title.to_owned()),
        },
    )
}

/// Write generated requests under `target`, a folder of an existing
/// collection (a folder file for the target, folder metadata per operation).
fn write_into_collection(tests: &[GeneratedTest], target: &Path) -> Result<(), String> {
    std::fs::create_dir_all(target).map_err(|e| e.to_string())?;
    let folder_file = target.join(rigel_model::fs::FOLDER_FILE);
    if !folder_file.exists() {
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "generated".into());
        std::fs::write(&folder_file, format!("name = {name:?}\n")).map_err(|e| e.to_string())?;
    }
    testgen::write_requests(tests, target).map_err(|e| e.to_string())?;
    Ok(())
}
