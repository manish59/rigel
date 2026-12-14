//! "Trust your tests" in the desktop: What this tests (plain-English summary of a folder),
//! Check these tests can fail (prove), Coverage by service, and the New cross test wizard
//! (`cross_wizard.rs`). The logic is `rigel-assure`, shared with the CLI and MCP.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, Window, div};
use gpui_component::layer::deferred;
use rigel_assure::coverage::{Coverage, Status};
use rigel_assure::prove::{ProveOptions, ProveReport};
use rigel_assure::summary::{LineKind, Summary};

use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

/// A context-menu action of this module.
#[derive(Clone, Debug)]
pub enum AssureAct {
    /// What a folder (empty: the collection) tests.
    Summary(String),
    /// Check that a folder's tests can fail.
    Prove(String),
    /// Coverage by service of the project.
    Coverage,
    /// New cross test in a folder.
    NewCrossTest(String),
}

impl AssureAct {
    /// Menu icon.
    pub fn icon(&self) -> &'static str {
        match self {
            AssureAct::Summary(_) => "list-tree",
            AssureAct::Prove(_) => "shield-check",
            AssureAct::Coverage => "chart-pie",
            AssureAct::NewCrossTest(_) => "waypoints",
        }
    }
}

/// Context-menu entries for a folder (`""`: the collection root).
pub(crate) fn menu_entries(folder: &str) -> Vec<(String, AssureAct)> {
    let mut v = vec![
        (
            "What this tests".to_owned(),
            AssureAct::Summary(folder.to_owned()),
        ),
        (
            "Check these tests can fail…".to_owned(),
            AssureAct::Prove(folder.to_owned()),
        ),
        (
            if folder.is_empty() {
                "New cross test…".to_owned()
            } else {
                "New cross test here…".to_owned()
            },
            AssureAct::NewCrossTest(folder.to_owned()),
        ),
    ];
    if folder.is_empty() {
        v.push(("Coverage by service".to_owned(), AssureAct::Coverage));
    }
    v
}

/// Proving in progress or done.
pub enum ProveState {
    /// Runs are going.
    Running,
    /// Finished.
    Done(Box<ProveReport>),
    /// Could not start or a run failed.
    Failed(String),
}

/// The open dialog.
pub enum Dialog {
    /// What a folder tests.
    Summary {
        /// Folder (empty: collection).
        scope: String,
        /// The summary, or why there is none.
        result: Result<Summary, String>,
    },
    /// Check these tests can fail.
    Prove {
        /// Folder (empty: collection).
        scope: String,
        /// Progress / result.
        state: ProveState,
    },
    /// Coverage by service.
    Coverage(Box<Coverage>),
}

/// State of this module in the window.
#[derive(Default)]
pub struct AssureHost {
    /// The open dialog, if any.
    pub dialog: Option<Dialog>,
    /// The New cross test wizard, if open.
    pub wizard: Option<crate::cross_wizard::Wizard>,
    /// Generation of the last background job (older results are dropped).
    gen_: u64,
}

/// Rows of a summary, styled per kind.
pub(crate) fn summary_rows(sum: &Summary, p: Palette) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for st in &sum.steps {
        out.push(
            div()
                .pt(s(4.))
                .text_size(s(font::S))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(format!("{}. {}: {}", st.n, st.name, st.action))
                .into_any_element(),
        );
        for l in &st.lines {
            let color = match l.kind {
                LineKind::Check => p.ok,
                LineKind::Save => p.accent,
                LineKind::Custom => p.muted,
                LineKind::Warning => p.warn,
                LineKind::Note => p.faint,
            };
            out.push(
                div()
                    .flex()
                    .gap(s(6.))
                    .pl(s(14.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .w(s(12.))
                            .flex_none()
                            .text_color(p.c(color))
                            .child(rigel_assure::summary::mark(l.kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if l.kind == LineKind::Warning {
                                p.c(p.warn)
                            } else {
                                p.c(p.text)
                            })
                            .child(l.text.clone()),
                    )
                    .into_any_element(),
            );
        }
    }
    out.push(
        div()
            .pt(s(6.))
            .text_size(s(font::XS))
            .text_color(p.c(p.muted))
            .child(format!(
                "{} check(s), {} to review, {} step(s) without a check",
                sum.checks, sum.custom, sum.unchecked_steps
            ))
            .into_any_element(),
    );
    out
}

fn line(text: impl Into<String>, color: u32, p: Palette) -> AnyElement {
    div()
        .text_size(s(font::S))
        .text_color(p.c(color))
        .child(text.into())
        .into_any_element()
}

fn heading(text: impl Into<String>, p: Palette) -> AnyElement {
    div()
        .pt(s(6.))
        .text_size(s(font::S))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.text))
        .child(text.into())
        .into_any_element()
}

fn prove_rows(r: &ProveReport, p: Palette) -> Vec<AnyElement> {
    let mut out = Vec::new();
    if !r.baseline_ok {
        out.push(line(
            "The tests do not pass as written; fix them before checking they can fail:",
            p.err,
            p,
        ));
        for f in &r.baseline_failures {
            out.push(line(format!("✗ {f}"), p.err, p));
        }
        return out;
    }
    if r.cannot_fail.is_empty() {
        out.push(line(
            format!(
                "✓ Every one of {} deliberate fault(s) made a test fail.",
                r.faults.len()
            ),
            p.ok,
            p,
        ));
    } else {
        out.push(heading("Tests that cannot fail", p));
        for c in &r.cannot_fail {
            out.push(line(format!("⚠ {c}"), p.warn, p));
        }
    }
    out.push(heading("Faults tried", p));
    for f in &r.faults {
        let (mark, color) = match f.caught {
            Some(true) => ("✓", p.ok),
            Some(false) => ("✗", p.err),
            None => ("?", p.muted),
        };
        out.push(line(
            format!("{mark} {}: {} ({})", f.step_name, f.fault, f.detail),
            color,
            p,
        ));
    }
    if r.not_tried > 0 {
        out.push(line(
            format!("{} more fault(s) not tried (limit reached)", r.not_tried),
            p.muted,
            p,
        ));
    }
    out
}

fn coverage_rows(c: &Coverage, p: Palette) -> Vec<AnyElement> {
    let mut out = Vec::new();
    let mut section = |title: String, v: &[rigel_assure::coverage::Entry]| {
        let n = |st| v.iter().filter(|e| e.status == st).count();
        out.push(heading(
            format!(
                "{title}: {} checked, {} called only, {} never touched",
                n(Status::Checked),
                n(Status::Called),
                n(Status::Never)
            ),
            p,
        ));
        if v.is_empty() {
            out.push(line("(none)", p.faint, p));
        }
        for e in v {
            let (mark, color) = match e.status {
                Status::Checked => ("✓", p.ok),
                Status::Called => ("~", p.warn),
                Status::Never => ("✗", p.err),
            };
            let by = if e.items.is_empty() {
                String::new()
            } else {
                format!("  ({})", e.items.first().cloned().unwrap_or_default())
            };
            out.push(line(format!("{mark} {}{by}", e.name), color, p));
        }
    };
    section(
        match &c.spec {
            Some(s) => format!("Endpoints (from {s})"),
            None => "Endpoints (from requests; add an OpenAPI file to see untouched ones)".into(),
        },
        &c.endpoints,
    );
    if !c.not_in_spec.is_empty() {
        section("Requests not in the spec".into(), &c.not_in_spec);
    }
    section("Tables".into(), &c.tables);
    section("Topics and queues".into(), &c.topics);
    section("Redis keys".into(), &c.keys);
    for e in &c.errors {
        out.push(line(format!("error: {e}"), p.err, p));
    }
    out
}

impl AppView {
    /// Run a context-menu action of this module.
    pub(crate) fn run_assure_act(
        &mut self,
        act: AssureAct,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match act {
            AssureAct::Summary(scope) => self.show_test_summary(scope, cx),
            AssureAct::Prove(scope) => self.start_prove(scope, cx),
            AssureAct::Coverage => self.show_coverage(cx),
            AssureAct::NewCrossTest(folder) => self.open_cross_wizard(folder, window, cx),
        }
    }

    fn assure_root(&mut self, cx: &mut Context<Self>) -> Option<PathBuf> {
        let r = self.ws.as_ref().map(|w| w.root.clone());
        if r.is_none() {
            self.toast("Open a project first", cx);
        }
        r
    }

    /// Show "What this tests" for `scope` (a folder; empty: the collection).
    pub(crate) fn show_test_summary(&mut self, scope: String, cx: &mut Context<Self>) {
        let Some(root) = self.assure_root(cx) else {
            return;
        };
        self.assure.gen_ += 1;
        let gen_ = self.assure.gen_;
        let sc = scope.clone();
        let job = runtime().spawn_blocking(move || {
            rigel_model::fs::load_collection(&root)
                .map_err(|e| e.to_string())
                .and_then(|c| rigel_assure::summarize(&c, &sc))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.assure.gen_ == gen_ {
                    this.assure.dialog = Some(Dialog::Summary { scope, result });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Check these tests can fail": a passing run, then one run per fault, in the
    /// background. Refused for untrusted collections and production environments.
    pub(crate) fn start_prove(&mut self, scope: String, cx: &mut Context<Self>) {
        let Some(root) = self.assure_root(cx) else {
            return;
        };
        let Some(ws) = self.ws.as_ref() else { return };
        if ws.trust.level() != rigel_engine::Trust::Full {
            self.toast(
                "Checking tests runs their scripts: trust this project first",
                cx,
            );
            return;
        }
        let env_name = ws
            .active_env
            .and_then(|i| ws.envs.get(i))
            .map(|e| e.name.clone());
        let http = self.client.clone();
        self.assure.gen_ += 1;
        let gen_ = self.assure.gen_;
        self.assure.dialog = Some(Dialog::Prove {
            scope: scope.clone(),
            state: ProveState::Running,
        });
        cx.notify();
        let sc = scope.clone();
        // The engine future is not `Send`: drive it on a blocking thread.
        let job = runtime().spawn_blocking(move || -> Result<ProveReport, String> {
            let c = rigel_model::fs::load_collection(&root).map_err(|e| e.to_string())?;
            let env = rigel_assure::local::pick_environment(&root, &c, env_name.as_deref())?;
            // Secret values from the keychain, as a run fills them.
            let mut opts = rigel_engine::RunOptions {
                environment: env,
                ..Default::default()
            };
            crate::panels::env::host::fill_run_secrets(&root, &mut opts);
            rigel_assure::prove::refuse_production(opts.environment.as_ref())?;
            // The policy guard and secret references, as Send has them (RIGEL-AUDIT-001).
            opts.trust = rigel_engine::Trust::Full;
            crate::panels::safety::apply_run_safety(&root, &c.meta.name, &mut opts)
                .map_err(|e| format!("The safety policy could not load: {e}"))?;
            let local = rigel_assure::local::LocalRun {
                root: root.clone(),
                environment: opts.environment,
                overrides: Default::default(),
                trust: rigel_engine::Trust::Full,
                http,
                store: None,
                guard: opts.guard,
                secret_resolver: opts.secret_resolver,
            };
            tokio::runtime::Handle::current().block_on(rigel_assure::prove(
                &c,
                &sc,
                ProveOptions::default(),
                |c, f| {
                    let local = local.clone();
                    let sc = sc.clone();
                    async move { local.run(c, &sc, f).await }
                },
            ))
        });
        cx.spawn(async move |this, cx| {
            let state = match job.await.map_err(|e| e.to_string()).and_then(|r| r) {
                Ok(r) => ProveState::Done(Box::new(r)),
                Err(e) => ProveState::Failed(e),
            };
            this.update(cx, |this, cx| {
                if this.assure.gen_ == gen_ {
                    this.assure.dialog = Some(Dialog::Prove { scope, state });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Show coverage by service for the project of the open collection.
    pub(crate) fn show_coverage(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.assure_root(cx) else {
            return;
        };
        self.assure.gen_ += 1;
        let gen_ = self.assure.gen_;
        let job = runtime().spawn_blocking(move || {
            let project = rigel_model::project::find_project(&root).unwrap_or_else(|| root.clone());
            rigel_assure::coverage(&project, None)
        });
        cx.spawn(async move |this, cx| {
            let Ok(cov) = job.await else { return };
            this.update(cx, |this, cx| {
                if this.assure.gen_ == gen_ {
                    this.assure.dialog = Some(Dialog::Coverage(Box::new(cov)));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Close the dialog (Esc). True when one was open.
    pub(crate) fn close_assure(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.assure.dialog.take().is_some();
        if open {
            self.assure.gen_ += 1;
            cx.notify();
        }
        open
    }

    /// The open dialog.
    pub(crate) fn render_assure_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.assure.dialog.as_ref()?;
        let p = pal(cx);
        let folder = |scope: &str| {
            if scope.is_empty() {
                "the project".to_owned()
            } else {
                format!("`{scope}`")
            }
        };
        let (glyph, title, rows, prove_scope): (&str, String, Vec<AnyElement>, Option<String>) =
            match d {
                Dialog::Summary { scope, result } => (
                    "list-tree",
                    format!("What {} tests", folder(scope)),
                    match result {
                        Ok(sum) => summary_rows(sum, p),
                        Err(e) => vec![line(e.clone(), p.err, p)],
                    },
                    Some(scope.clone()),
                ),
                Dialog::Prove { scope, state } => (
                    "shield-check",
                    format!("Can the tests of {} fail?", folder(scope)),
                    match state {
                        ProveState::Running => vec![line(
                            "Running the tests once as written, then once per deliberate fault \
                             (a changed response, a changed expected value, a skipped step)…",
                            p.muted,
                            p,
                        )],
                        ProveState::Done(r) => prove_rows(r, p),
                        ProveState::Failed(e) => vec![line(e.clone(), p.err, p)],
                    },
                    None,
                ),
                Dialog::Coverage(c) => (
                    "chart-pie",
                    "Coverage by service".to_owned(),
                    coverage_rows(c, p),
                    None,
                ),
            };
        let card = crate::qa::idiv("as-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(680.))
            .max_w_full()
            .max_h(gpui::relative(0.85))
            .p(s(18.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(icon(glyph, 18.0, p.c(p.accent)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                crate::qa::idiv("as-body")
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(kbd("Esc", p))
                            .child("closes"),
                    )
                    .children(prove_scope.map(|scope| {
                        button(
                            "as-prove",
                            "Check these tests can fail",
                            Some("shield-check"),
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.start_prove(scope.clone(), cx)),
                        )
                    }))
                    .child(
                        button(
                            "as-close",
                            "Close",
                            None,
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_assure(cx);
                        })),
                    ),
            );
        Some(
            deferred(
                crate::qa::idiv("as-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .child(card),
            )
            .with_priority(57)
            .into_any_element(),
        )
    }
}
