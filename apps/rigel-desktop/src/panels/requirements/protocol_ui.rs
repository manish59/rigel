//! Run a validation protocol from the Requirements screen, fill in its manual steps and
//! read the evidence (ADR 0041). The run and every file read happen off the UI thread; the
//! screen swaps between the requirements, the "Run protocol" card, a progress line and the
//! evidence of one run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, SharedString, Window, div,
};
use gpui_component::input::{Input, InputState};
use rigel_assure::protocol::{
    Evidence, GitState, ManualResult, PolicyHook, ProtocolOptions, ReportOptions, ReportOutcome,
    SignOptions, Step, StepResult, VerifyReport, add_report, fingerprint, git_state, run_protocol,
    sign_step, verify,
};
use rigel_assure::protocol_policy::GovernanceHook;
use rigel_assure::protocols::Protocols;

use super::evidence::{self, Tone};
use super::{RequirementsEvent, RequirementsView};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, icon, pill, segmented, vscroll};
use crate::widgets::file_pick;

/// One environment the protocol can run in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvChoice {
    /// Its name.
    pub name: String,
    /// Production: the run is read-only.
    pub prod: bool,
}

/// What the app tells the screen about the open project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProtocolCtx {
    /// The project's environments.
    pub envs: Vec<EnvChoice>,
    /// The environment selected in the app.
    pub env: Option<String>,
    /// The project is trusted (scripts may run).
    pub trusted: bool,
}

/// What the screen shows.
#[derive(Default)]
pub(crate) enum Screen {
    /// The requirements and traceability.
    #[default]
    Main,
    /// The "Run protocol" card.
    Dialog(Box<Dialog>),
    /// A run is going.
    Running(Box<Dialog>),
    /// The evidence of one run.
    Evidence(Box<EvView>),
}

/// What is known about the project's git state.
pub(crate) enum GitInfo {
    /// Not asked (the project is not trusted).
    Unknown,
    /// Asked; the answer is on its way.
    Checking,
    /// Answered.
    Known(GitState),
}

/// The "Run protocol" card.
pub(crate) struct Dialog {
    /// Index into the environments (`None`: the project has none).
    pub(crate) env: Option<usize>,
    pub(crate) folder: Entity<InputState>,
    pub(crate) git: GitInfo,
    pub(crate) error: Option<String>,
}

/// The form of one pending manual step.
pub(crate) struct StepForm {
    comment: Entity<InputState>,
    screenshot: Option<PathBuf>,
    busy: bool,
    error: Option<String>,
}

/// Result of "Verify".
pub(crate) enum VerifyState {
    Idle,
    Running,
    Done(Box<Result<VerifyReport, String>>),
}

/// Result of "Export PDF".
pub(crate) enum PdfState {
    Idle,
    Running,
    Done(Box<Result<ReportOutcome, String>>),
}

/// The evidence of one run.
pub(crate) struct EvView {
    pub(crate) dir: PathBuf,
    pub(crate) ev: Evidence,
    pub(crate) fingerprint: String,
    pub(crate) forms: HashMap<String, StepForm>,
    pub(crate) verify: VerifyState,
    /// The last "Export PDF".
    pub(crate) pdf: PdfState,
    /// Sends the project's governance policy refused during the run, one line each.
    pub(crate) denied: Vec<String>,
    setup_open: bool,
    copied: bool,
    /// Why the last "open" failed.
    pub(crate) error: Option<String>,
}

impl EvView {
    fn new(dir: PathBuf, ev: Evidence, fingerprint: String) -> Self {
        Self {
            dir,
            ev,
            fingerprint,
            forms: HashMap::new(),
            verify: VerifyState::Idle,
            pdf: PdfState::Idle,
            denied: Vec::new(),
            setup_open: false,
            copied: false,
            error: None,
        }
    }
}

/// Where the tester's name is remembered between runs.
fn tester_file() -> PathBuf {
    crate::paths::config_dir().join("protocol-tester.txt")
}

pub(super) fn tone_color(p: Palette, t: Tone) -> gpui::Hsla {
    p.c(match t {
        Tone::Ok => p.ok,
        Tone::Err => p.err,
        Tone::Warn => p.warn,
        Tone::Muted => p.muted,
    })
}

/// At most `n` characters of `text`, with an ellipsis when cut.
fn clip(text: &str, n: usize) -> String {
    let mut it = text.chars();
    let head: String = it.by_ref().take(n).collect();
    if it.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub(super) fn label(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

pub(super) fn field(
    key: &'static str,
    title: &str,
    input: &Entity<InputState>,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    crate::qa::idiv(key)
        .flex()
        .flex_col()
        .gap(s(3.))
        .child(label(title, p))
        .child(
            div()
                .min_h(s(crate::theme::control_h()))
                .px(s(6.))
                .flex()
                .items_center()
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.bg))
                .child(Input::new(input).appearance(false).bordered(false)),
        )
}

/// A line with a coloured icon (warnings and notes on the run card).
pub(super) fn note(icon_name: &str, tone: gpui::Hsla, text: String, p: Palette) -> gpui::Div {
    div()
        .flex()
        .items_start()
        .gap(s(8.))
        .p(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(tone)
        .bg(tone.opacity(0.08))
        .text_size(s(font::S))
        .text_color(p.c(p.text))
        .child(div().mt(s(1.)).child(icon(icon_name, 14.0, tone)))
        .child(div().flex_1().min_w_0().child(text))
}

impl RequirementsView {
    /// Tell the screen about the open project's environments and trust.
    pub fn set_context(&mut self, ctx: ProtocolCtx, cx: &mut Context<Self>) {
        let was = self.ctx.trusted;
        self.ctx = ctx;
        // Trusted since the card was opened: ask git now.
        if self.ctx.trusted && !was && matches!(self.screen, Screen::Dialog(_)) {
            self.check_git(cx);
        }
        if self.ctx.trusted != was {
            self.refresh_freeze(cx);
        }
        cx.notify();
    }

    /// The tester input, made once; it is filled from the remembered name.
    fn tester_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(t) = &self.tester {
            return t.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Your name"));
        self.tester = Some(input.clone());
        let job = runtime().spawn_blocking(|| std::fs::read_to_string(tester_file()).ok());
        let target = input.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Some(name) = job.await.ok().flatten() else {
                return;
            };
            cx.update(|window, cx| {
                target.update(cx, |st, cx| {
                    if st.value().trim().is_empty() {
                        st.set_value(name.trim().to_owned(), window, cx);
                    }
                })
            })
            .ok();
        })
        .detach();
        input
    }

    /// Open the "Run protocol" card (not while a run is going).
    pub fn open_run_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.is_none() || matches!(self.screen, Screen::Running(_)) {
            return;
        }
        let tester = self.tester_input(window, cx);
        let folder = cx.new(|cx| InputState::new(window, cx).placeholder("All of the project"));
        let env = self
            .ctx
            .env
            .as_ref()
            .and_then(|n| self.ctx.envs.iter().position(|e| &e.name == n))
            .or((!self.ctx.envs.is_empty()).then_some(0));
        if tester.read(cx).value().trim().is_empty() {
            tester.update(cx, |st, cx| st.focus(window, cx));
        }
        self.screen = Screen::Dialog(Box::new(Dialog {
            env,
            folder,
            git: GitInfo::Unknown,
            error: None,
        }));
        self.check_git(cx);
        cx.notify();
    }

    /// Ask git about the project, off the UI thread (only once the project is trusted: git
    /// reads the repository's configuration).
    fn check_git(&mut self, cx: &mut Context<Self>) {
        let (Some(root), true) = (self.project.clone(), self.ctx.trusted) else {
            return;
        };
        let Screen::Dialog(d) = &mut self.screen else {
            return;
        };
        d.git = GitInfo::Checking;
        let job = runtime().spawn_blocking(move || git_state(&root));
        cx.spawn(async move |this, cx| {
            let state = job.await.unwrap_or_default();
            this.update(cx, |t, cx| {
                if let Screen::Dialog(d) | Screen::Running(d) = &mut t.screen {
                    d.git = GitInfo::Known(state);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Start the run with what the card says.
    pub(crate) fn start_run(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(tester)) = (self.project.clone(), self.tester.clone()) else {
            return;
        };
        let name = tester.read(cx).value().trim().to_owned();
        let Screen::Dialog(d) = &mut self.screen else {
            return;
        };
        if name.is_empty() {
            d.error = Some("Enter your name: it goes on every step you sign.".into());
            cx.notify();
            return;
        }
        if !self.ctx.trusted {
            d.error = Some("Trust this project first: a protocol run executes its scripts.".into());
            cx.notify();
            return;
        }
        d.error = None;
        let mut o = ProtocolOptions::new(root, name.clone());
        o.trust = rigel_engine::Trust::Full;
        o.environment = d
            .env
            .and_then(|i| self.ctx.envs.get(i))
            .map(|e| e.name.clone());
        o.folder = Some(d.folder.read(cx).value().trim().to_owned()).filter(|f| !f.is_empty());
        let Screen::Dialog(dialog) = std::mem::take(&mut self.screen) else {
            return;
        };
        self.screen = Screen::Running(dialog);
        runtime().spawn_blocking(move || {
            let _ = std::fs::create_dir_all(crate::paths::config_dir());
            let _ = std::fs::write(tester_file(), name);
        });
        // The run's future is not `Send`: drive it on a blocking thread.
        let handle = runtime().handle().clone();
        let trusted = self.ctx.trusted;
        let job = runtime().spawn_blocking(move || {
            handle.block_on(async move {
                let policy = governance(&o.root, trusted)?;
                run_governed(o, policy).await
            })
        });
        cx.spawn(async move |this, cx| {
            let res = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
                .map_err(|e| plain_error(&e));
            this.update(cx, |t, cx| {
                let dialog = match std::mem::take(&mut t.screen) {
                    Screen::Running(d) => Some(d),
                    other => {
                        t.screen = other;
                        None
                    }
                };
                match res {
                    Ok((run, denied)) => {
                        let mut v = EvView::new(run.dir, run.evidence, run.fingerprint);
                        v.denied = denied;
                        t.screen = Screen::Evidence(Box::new(v));
                    }
                    Err(e) => {
                        if let Some(mut d) = dialog {
                            d.error = Some(e);
                            t.screen = Screen::Dialog(d);
                        }
                    }
                }
                t.reload(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Open the evidence folder `dir` (read off the UI thread).
    pub fn open_evidence(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let d2 = dir.clone();
        let job = runtime().spawn_blocking(move || evidence::read_evidence(&d2));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |t, cx| {
                match res {
                    Ok((ev, fp)) => t.screen = Screen::Evidence(Box::new(EvView::new(dir, ev, fp))),
                    Err(e) => t.error = Some(plain_error(&e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The evidence on screen (tests).
    pub fn shown_evidence(&self) -> Option<&Evidence> {
        match &self.screen {
            Screen::Evidence(v) => Some(&v.ev),
            _ => None,
        }
    }

    /// A step form of the evidence on screen (made on first use).
    fn step_form(
        &mut self,
        step: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut StepForm> {
        let Screen::Evidence(v) = &mut self.screen else {
            return None;
        };
        if !v.forms.contains_key(step) {
            let comment = cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .placeholder("Comment (optional)")
            });
            v.forms.insert(
                step.to_owned(),
                StepForm {
                    comment,
                    screenshot: None,
                    busy: false,
                    error: None,
                },
            );
        }
        v.forms.get_mut(step)
    }

    /// Choose a screenshot for a pending step.
    fn pick_screenshot(&mut self, step: String, window: &mut Window, cx: &mut Context<Self>) {
        self.step_form(&step, window, cx);
        let pick = file_pick::pick_files(cx, false, "Choose a screenshot");
        cx.spawn(async move |this, cx| {
            let Some(path) = pick.await.and_then(|p| p.into_iter().next()) else {
                return;
            };
            this.update(cx, |t, cx| {
                if let Screen::Evidence(v) = &mut t.screen
                    && let Some(f) = v.forms.get_mut(&step)
                {
                    f.screenshot = Some(path);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Record the result of a pending manual step.
    pub fn sign(
        &mut self,
        step: String,
        result: ManualResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .tester_input(window, cx)
            .read(cx)
            .value()
            .trim()
            .to_owned();
        self.step_form(&step, window, cx);
        let Screen::Evidence(v) = &mut self.screen else {
            return;
        };
        let dir = v.dir.clone();
        let Some(f) = v.forms.get_mut(&step) else {
            return;
        };
        if f.busy {
            return;
        }
        if name.is_empty() {
            f.error = Some("Enter your name in the Tester field first.".into());
            cx.notify();
            return;
        }
        f.error = None;
        f.busy = true;
        let opts = SignOptions {
            step: step.clone(),
            result,
            tester: name,
            comment: Some(f.comment.read(cx).value().trim().to_owned()).filter(|c| !c.is_empty()),
            screenshot: f.screenshot.clone(),
        };
        let job = runtime().spawn_blocking(move || {
            let ev = sign_step(&dir, opts)?;
            let fp = fingerprint(&dir)?;
            Ok::<_, String>((ev, fp))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |t, cx| {
                if let Screen::Evidence(v) = &mut t.screen {
                    match res {
                        Ok((ev, fp)) => {
                            v.ev = ev;
                            v.fingerprint = fp;
                            v.forms.remove(&step);
                            v.verify = VerifyState::Idle;
                            v.copied = false;
                        }
                        Err(e) => {
                            if let Some(f) = v.forms.get_mut(&step) {
                                f.busy = false;
                                f.error = Some(plain_error(&e));
                            }
                        }
                    }
                }
                t.reload(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Check every file of the evidence on screen against its hashes.
    pub fn verify_evidence(&mut self, cx: &mut Context<Self>) {
        let Screen::Evidence(v) = &mut self.screen else {
            return;
        };
        v.verify = VerifyState::Running;
        let dir = v.dir.clone();
        let job = runtime().spawn_blocking(move || verify(&dir));
        cx.spawn(async move |this, cx| {
            let res = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
                .map_err(|e| plain_error(&e));
            this.update(cx, |t, cx| {
                if let Screen::Evidence(v) = &mut t.screen {
                    v.verify = VerifyState::Done(Box::new(res));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Add a PDF report (the built-in template) to the evidence on screen, provably (ADR 0045:
    /// the folder's history keeps the previous state), then open it.
    pub fn export_pdf(&mut self, cx: &mut Context<Self>) {
        let Screen::Evidence(v) = &mut self.screen else {
            return;
        };
        if matches!(v.pdf, PdfState::Running) {
            return;
        }
        v.pdf = PdfState::Running;
        let dir = v.dir.clone();
        let d = dir.clone();
        let job = runtime().spawn_blocking(move || {
            add_report(
                &d,
                ReportOptions {
                    template: None,
                    pdfa: false,
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let res = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
                .map_err(|e| plain_error(&e));
            this.update(cx, |t, cx| {
                // The screen may show another run by now.
                if let Screen::Evidence(v) = &mut t.screen
                    && v.dir == dir
                {
                    if let Ok(out) = &res {
                        // The report is a new file: the folder's fingerprint changed.
                        v.fingerprint = out.fingerprint.clone();
                        v.verify = VerifyState::Idle;
                        v.copied = false;
                        if let Ok(u) = url::Url::from_file_path(dir.join(&out.output)) {
                            cx.open_url(u.as_str());
                        }
                    }
                    v.pdf = PdfState::Done(Box::new(res));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Back to the requirements.
    pub(crate) fn close_protocol(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.screen, Screen::Running(_)) {
            self.screen = Screen::Main;
        }
        cx.notify();
    }

    /// What replaces the requirements while a protocol card, run or evidence is shown.
    pub(crate) fn render_protocol(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let (title, body) = match &self.screen {
            Screen::Main => return div().into_any_element(),
            Screen::Dialog(d) => ("Run protocol", self.render_dialog(d, false, p, cx)),
            Screen::Running(d) => ("Run protocol", self.render_dialog(d, true, p, cx)),
            Screen::Evidence(v) => ("Evidence", self.render_evidence(v, p, cx)),
        };
        let running = matches!(self.screen, Screen::Running(_));
        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .px(s(14.))
            .h(s(44.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(
                button(
                    "proto-back",
                    "Requirements",
                    Some("arrow-left"),
                    BtnKind::Ghost,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(running, |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, _, cx| t.close_protocol(cx))),
            )
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(title),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("proto-scroll", window, cx, body)),
            )
            .into_any_element()
    }

    fn render_dialog(
        &self,
        d: &Dialog,
        running: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let me = cx.entity();
        let mut card = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(560.))
            .max_w_full()
            .p(s(16.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child("Run protocol"),
            )
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "Runs every test that verifies a requirement, lists the manual steps \
                         and writes an evidence folder.",
            ));
        if !self.ctx.envs.is_empty() {
            let names: Vec<&str> = self.ctx.envs.iter().map(|e| e.name.as_str()).collect();
            let sel = d.env.unwrap_or(0);
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(3.))
                    .child(label("Environment", p))
                    .child(div().flex().child(segmented(
                        "pr-env",
                        &names,
                        sel,
                        p,
                        move |i, _, cx| {
                            me.update(cx, |t, cx| {
                                if let Screen::Dialog(d) = &mut t.screen {
                                    d.env = Some(i);
                                    cx.notify();
                                }
                            })
                        },
                    ))),
            );
        }
        if let Some(tester) = &self.tester {
            card = card.child(field("pr-tester", "Tester", tester, p));
        }
        card = card.child(field("pr-folder", "Folder (optional)", &d.folder, p));

        // Warnings.
        if let Some(e) = d.env.and_then(|i| self.ctx.envs.get(i))
            && e.prod
        {
            card = card.child(note(
                "shield-check",
                p.c(p.info),
                format!(
                    "{} is a production environment: the run is read-only.",
                    e.name
                ),
                p,
            ));
        }
        if !self.ctx.trusted {
            card = card.child(
                note(
                    "triangle-alert",
                    p.c(p.warn),
                    "This project is not trusted. A protocol run executes its test scripts, \
                     so trust the project first."
                        .into(),
                    p,
                )
                .child(
                    button(
                        "pr-trust",
                        crate::trust::TRUST_BUTTON,
                        None,
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RequirementsEvent::Trust))),
                ),
            );
        } else {
            match &d.git {
                GitInfo::Unknown | GitInfo::Checking => {
                    card = card.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("Checking the git state of the project…"),
                    );
                }
                GitInfo::Known(g) => {
                    let line = match (&g.reason, &g.commit) {
                        (Some(why), _) => note(
                            "triangle-alert",
                            p.c(p.warn),
                            format!("This will be a dry run: {why}. It is not evidence."),
                            p,
                        ),
                        (None, c) => note(
                            "circle-check",
                            p.c(p.ok),
                            format!(
                                "The tree is clean at {}. This run counts as evidence.",
                                c.as_deref().map_or("HEAD", |c| &c[..c.len().min(7)])
                            ),
                            p,
                        ),
                    };
                    card = card.child(line);
                }
            }
        }
        if let Some(e) = &d.error {
            card = card.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        let can_run = self.ctx.trusted && !running;
        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(s(8.))
                .children(running.then(|| {
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(icon("loader-circle", 14.0, p.c(p.muted)))
                        .child("Running the protocol…")
                }))
                .child(
                    button(
                        "pr-cancel",
                        "Cancel",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .when(running, |d| d.opacity(0.5))
                    .on_click(cx.listener(|t, _, _, cx| t.close_protocol(cx))),
                )
                .child(
                    button(
                        "pr-start",
                        "Run protocol",
                        Some("play"),
                        BtnKind::Primary,
                        BtnSize::Md,
                        running,
                        p,
                    )
                    .when(!can_run, |d| d.opacity(0.5))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if can_run {
                            t.start_run(cx)
                        }
                    })),
                ),
        );
        div()
            .flex()
            .justify_center()
            .p(s(24.))
            .child(card)
            .into_any_element()
    }

    fn render_evidence(&self, v: &EvView, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let ev = &v.ev;
        let vd = evidence::verdict(ev);
        let tone = tone_color(p, vd.tone);
        let mut col = div().flex().flex_col().gap(s(12.)).p(s(16.));

        // Verdict banner.
        col = col.child(
            crate::qa::idiv("ev-verdict")
                .flex()
                .items_center()
                .gap(s(10.))
                .p(s(12.))
                .rounded(s(radius::L))
                .border_1()
                .border_color(tone)
                .bg(tone.opacity(0.10))
                .child(
                    div()
                        .text_size(s(font::L))
                        .font_weight(FontWeight::BOLD)
                        .text_color(tone)
                        .child(vd.label.clone()),
                )
                .children(vd.detail.clone().map(|d| {
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.text))
                        .child(format!("({d})"))
                })),
        );
        if let Some(e) = &v.error {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            );
        }
        if !v.denied.is_empty() {
            col = col.child(
                crate::qa::idiv("ev-denied")
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.warn))
                    .child("The safety policy refused these sends, so they were not made:")
                    .children(v.denied.iter().map(|d| div().child(d.clone()))),
            );
        }

        // Facts, folder and fingerprint.
        let meta = [
            (
                "Environment",
                ev.environment.clone().unwrap_or_else(|| "-".into()),
            ),
            ("Tester", ev.tester.clone()),
            ("Started", ev.started.clone()),
            (
                "Commit",
                ev.commit
                    .as_deref()
                    .map_or_else(|| "none".to_owned(), |c| clip(c, 7)),
            ),
        ];
        col = col.child(
            div()
                .flex()
                .flex_wrap()
                .gap_x(s(24.))
                .gap_y(s(4.))
                .children(meta.into_iter().map(|(k, val)| {
                    div()
                        .flex()
                        .gap(s(6.))
                        .text_size(s(font::S))
                        .child(div().text_color(p.c(p.faint)).child(k))
                        .child(div().text_color(p.c(p.text)).child(val))
                })),
        );
        col = col.child(
            crate::qa::idiv("ev-frozen")
                .text_size(s(font::S))
                .text_color(if ev.freeze_line().0 {
                    p.c(p.ok)
                } else {
                    p.c(p.warn)
                })
                .child(ev.freeze_line().1),
        );
        let dir = v.dir.clone();
        let fp = v.fingerprint.clone();
        let verify_busy = matches!(v.verify, VerifyState::Running);
        let pdf_busy = matches!(v.pdf, PdfState::Running);
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(label("Folder", p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(v.dir.display().to_string()),
                        )
                        .child(
                            button(
                                "ev-open",
                                "Open folder",
                                Some("folder-open"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    if let Ok(u) = url::Url::from_file_path(&dir) {
                                        cx.open_url(u.as_str());
                                    }
                                },
                            )),
                        )
                        .child(
                            button(
                                "ev-verify",
                                "Verify",
                                Some("shield-check"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                verify_busy,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| t.verify_evidence(cx))),
                        )
                        .child(
                            button(
                                "ev-pdf",
                                "Export PDF",
                                Some("file-down"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                pdf_busy,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| t.export_pdf(cx))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(label("Fingerprint", p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .child(v.fingerprint.clone()),
                        )
                        .child(
                            button(
                                "ev-copy",
                                if v.copied { "Copied" } else { "Copy" },
                                Some("copy"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |t, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(fp.clone()));
                                    if let Screen::Evidence(v) = &mut t.screen {
                                        v.copied = true;
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Record the fingerprint outside the folder (a ticket or a commit)."),
                ),
        );
        match &v.pdf {
            PdfState::Idle => {}
            PdfState::Running => {
                col = col.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Writing the PDF report…"),
                );
            }
            PdfState::Done(res) => match res.as_ref() {
                Err(e) => {
                    col = col.child(crate::qa::idiv("ev-pdf-err").child(note(
                        "circle-alert",
                        p.c(p.err),
                        format!("Could not write the PDF: {e}"),
                        p,
                    )));
                }
                Ok(out) => {
                    let path = v.dir.join(&out.output);
                    col = col.child(
                        crate::qa::idiv("ev-pdf-ok")
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(div().flex_1().min_w_0().child(note(
                                "circle-check",
                                p.c(p.ok),
                                format!(
                                    "Saved {} in the evidence folder. The fingerprint above \
                                     changed; record the new one.",
                                    out.output
                                ),
                                p,
                            )))
                            .child(
                                button(
                                    "ev-pdf-open",
                                    "Open PDF",
                                    Some("file-text"),
                                    BtnKind::Secondary,
                                    BtnSize::Sm,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |_, _, _, cx| {
                                        if let Ok(u) = url::Url::from_file_path(&path) {
                                            cx.open_url(u.as_str());
                                        }
                                    },
                                )),
                            ),
                    );
                }
            },
        }
        match &v.verify {
            VerifyState::Idle => {}
            VerifyState::Running => {
                col = col.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Checking the files…"),
                );
            }
            VerifyState::Done(res) => match res.as_ref() {
                Err(e) => {
                    col = col.child(note("circle-alert", p.c(p.err), e.clone(), p));
                }
                Ok(r) if r.ok() => {
                    col = col.child(crate::qa::idiv("ev-verify-ok").child(note(
                        "circle-check",
                        p.c(p.ok),
                        match (r.signatures, &r.run_fingerprint) {
                            (0, _) => format!(
                                "OK: {} files match their hashes. Fingerprint {}.",
                                r.checked, r.fingerprint
                            ),
                            (n, Some(run)) => format!(
                                "OK: {} files match their hashes. Fingerprint {}. \
                                 Fingerprint when the run ended (before {n} signature(s)): {run}.",
                                r.checked, r.fingerprint
                            ),
                            (_, None) => format!(
                                "OK: {} files match their hashes. Fingerprint {}. \
                                 Signed before Rigel kept a signature history: the run's \
                                 fingerprint cannot be shown.",
                                r.checked, r.fingerprint
                            ),
                        },
                        p,
                    )));
                }
                Ok(r) => {
                    col = col.child(crate::qa::idiv("ev-verify-bad").child(note(
                        "circle-alert",
                        p.c(p.err),
                        format!(
                            "The folder does not match its hashes.\n{}",
                            r.to_text().trim_end()
                        ),
                        p,
                    )));
                }
            },
        }

        // Steps, grouped.
        for g in evidence::groups(ev) {
            col = col.child(div().mt(s(6.)).child(label(g.title, p)));
            for ix in g.steps {
                col = col.child(self.render_step(v, ix, p, cx));
            }
        }
        if ev.steps.is_empty() {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("No test verifies a requirement, so this run has no steps."),
            );
        }

        // Deviations.
        col = col.child(div().mt(s(6.)).child(label("Deviations", p)));
        if ev.deviations.is_empty() {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("None."),
            );
        }
        for d in &ev.deviations {
            col = col.child(
                div()
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .mt(s(1.))
                            .child(icon("triangle-alert", 13.0, p.c(p.err))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(p.c(p.text))
                            .child(format!("{}: {} ({})", d.step, clip(&d.detail, 300), d.kind)),
                    ),
            );
        }

        // Setup steps, collapsed.
        if !ev.setup.is_empty() {
            let open = v.setup_open;
            col = col.child(
                crate::qa::idiv("ev-setup")
                    .mt(s(6.))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .cursor_pointer()
                    .child(icon(
                        if open {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        14.0,
                        p.c(p.muted),
                    ))
                    .child(label(&format!("Setup steps ({})", ev.setup.len()), p))
                    .on_click(cx.listener(|t, _, _, cx| {
                        if let Screen::Evidence(v) = &mut t.screen {
                            v.setup_open = !v.setup_open;
                        }
                        cx.notify();
                    })),
            );
            if open {
                for st in &ev.setup {
                    col = col.child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(div().w(s(40.)).flex_none().child(st.status.clone()))
                            .child(div().font_family(font::MONO).child(st.path.clone()))
                            .child(div().flex_1().min_w_0().child(clip(&st.detail, 200))),
                    );
                }
            }
        }
        col.into_any_element()
    }

    fn render_step(&self, v: &EvView, ix: usize, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let st: &Step = &v.ev.steps[ix];
        let (chip_text, chip_tone) = evidence::chip(st.result);
        let mut card = crate::qa::idiv(("ev-step", ix))
            .flex()
            .flex_col()
            .gap(s(5.))
            .p(s(10.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(pill(chip_text, tone_color(p, chip_tone)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.c(p.text))
                            .child(st.name.clone()),
                    )
                    .children(st.verifies.iter().map(|r| badge(r.clone(), p.c(p.accent)))),
            )
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(st.path.clone()),
            );
        let line = |k: &str, text: String| {
            div()
                .flex()
                .gap(s(6.))
                .text_size(s(font::S))
                .child(
                    div()
                        .w(s(64.))
                        .flex_none()
                        .text_color(p.c(p.faint))
                        .child(k.to_owned()),
                )
                .child(div().flex_1().min_w_0().text_color(p.c(p.text)).child(text))
        };
        if let Some(e) = &st.expected {
            card = card.child(line("Expected", e.clone()));
        }
        if !st.actual.is_empty() {
            card = card.child(line("Actual", clip(&st.actual, 400)));
        }
        if let Some(i) = &st.instructions {
            card = card.child(line("Steps", i.clone()));
        }
        if let Some(m) = &st.manual {
            let who = format!(
                "{} by {} at {}",
                if m.result == ManualResult::Pass {
                    "Passed"
                } else {
                    "Failed"
                },
                m.tester,
                m.at
            );
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(icon("lock", 13.0, p.c(p.muted)))
                        .child(format!("Recorded. {who}")),
                )
                .children(m.comment.clone().map(|c| line("Comment", c)))
                .children(m.screenshot.clone().map(|c| line("Screenshot", c)));
        } else if st.result == StepResult::Pending {
            card = card.child(self.render_step_form(v, ix, st, p, cx));
        }
        card.into_any_element()
    }

    fn render_step_form(
        &self,
        v: &EvView,
        ix: usize,
        st: &Step,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = st.path.clone();
        let form = v.forms.get(&st.path);
        let busy = form.is_some_and(|f| f.busy);
        let mut col = div().flex().flex_col().gap(s(6.)).mt(s(4.));
        if let Some(tester) = &self.tester {
            col = col.child(field("step-tester", "Tester", tester, p));
        }
        match form {
            Some(f) => {
                col = col.child(field("step-comment", "Comment", &f.comment, p));
            }
            None => {
                col = col.child(
                    crate::qa::idiv(("ev-form", ix))
                        .text_size(s(font::S))
                        .text_color(p.c(p.accent))
                        .cursor_pointer()
                        .child("Add a comment or a screenshot")
                        .on_click({
                            let path = path.clone();
                            cx.listener(move |t, _, w, cx| {
                                t.step_form(&path, w, cx);
                                cx.notify();
                            })
                        }),
                );
            }
        }
        if let Some(f) = form {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child({
                        let path = path.clone();
                        button(
                            ("step-shot", ix),
                            "Attach screenshot",
                            Some("image"),
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(move |t, _, w, cx| t.pick_screenshot(path.clone(), w, cx)),
                        )
                    })
                    .children(f.screenshot.as_ref().map(|s_| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(s_.display().to_string()))
                    })),
            );
            if let Some(e) = &f.error {
                col = col.child(
                    crate::qa::idiv(("step-error", ix))
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(e.clone()),
                );
            }
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child({
                    let path = path.clone();
                    button(
                        ("step-pass", ix),
                        "Pass",
                        Some("check"),
                        BtnKind::Primary,
                        BtnSize::Md,
                        busy,
                        p,
                    )
                    .on_click(cx.listener(move |t, _, w, cx| {
                        t.sign(path.clone(), ManualResult::Pass, w, cx)
                    }))
                })
                .child({
                    let path = path.clone();
                    button(
                        ("step-fail", ix),
                        "Fail",
                        Some("x"),
                        BtnKind::Danger,
                        BtnSize::Md,
                        busy,
                        p,
                    )
                    .on_click(cx.listener(move |t, _, w, cx| {
                        t.sign(path.clone(), ManualResult::Fail, w, cx)
                    }))
                })
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("A recorded result cannot be changed."),
                ),
        )
        .into_any_element()
    }

    /// The "Past runs" list of the Requirements screen.
    pub(crate) fn render_past_runs(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(div().mt(s(8.)).child(label("Past runs", p)));
        if self.data.runs.is_empty() {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("No protocol has been run yet."),
            );
        }
        for (ix, r) in self.data.runs.iter().enumerate() {
            let dir = r.dir.clone();
            col = col.child(
                crate::qa::idiv(("past-run", ix))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .p(s(8.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .cursor_pointer()
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.text))
                                    .child(r.started.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(format!("{} · {}", r.tester, r.environment)),
                            ),
                    )
                    .child(badge(r.verdict.clone(), tone_color(p, r.tone)))
                    .on_click(cx.listener(move |t, _, _, cx| t.open_evidence(dir.clone(), cx))),
            );
        }
        col.into_any_element()
    }
}

/// Plain words for an error from the evidence library.
/// The project's governance policy as a protocol hook, `None` when none applies. A send the
/// policy marks "needs confirmation" is refused: a protocol run has nobody to ask.
pub(crate) fn governance(
    root: &Path,
    trusted: bool,
) -> Result<Option<Arc<GovernanceHook>>, String> {
    let loaded = crate::panels::safety::policy::enforced(root, trusted)?;
    Ok((!loaded.policy.is_empty()).then(|| {
        Arc::new(GovernanceHook::new(
            Arc::new(loaded.policy),
            false,
            "(a protocol run cannot ask for confirmation: change the policy in Safety, or run \
             `rigel protocol run --policy-approve` in a terminal)",
        ))
    }))
}

/// Run `o` with the governance `policy` and the WebSocket, SSE and gRPC backend. Returns the
/// run and the sends the policy refused.
pub(crate) async fn run_governed(
    mut o: ProtocolOptions,
    policy: Option<Arc<GovernanceHook>>,
) -> Result<(rigel_assure::protocol::ProtocolRun, Vec<String>), String> {
    o.protocols = Some(Arc::new(Protocols));
    o.policy = policy.clone().map(|p| p as Arc<dyn PolicyHook>);
    let run = run_protocol(o).await?;
    let denied = policy
        .map(|p| {
            p.denials()
                .into_iter()
                .map(|d| {
                    format!(
                        "{} {}: {}",
                        d.method,
                        d.url,
                        d.reason.as_deref().unwrap_or(&d.decision)
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Ok((run, denied))
}

fn plain_error(e: &str) -> String {
    let e = e.trim();
    if e.is_empty() {
        "Something went wrong.".into()
    } else {
        e.to_owned()
    }
}

/// What the inputs and forms hold (tests and QA).
impl RequirementsView {
    /// Type the tester's name.
    #[cfg(test)]
    pub fn set_tester(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.tester_input(window, cx);
        input.update(cx, |st, cx| st.set_value(name.to_owned(), window, cx));
    }

    /// Type a comment for a pending step.
    #[cfg(test)]
    pub fn set_comment(
        &mut self,
        step: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(f) = self.step_form(step, window, cx) {
            let input = f.comment.clone();
            input.update(cx, |st, cx| st.set_value(text.to_owned(), window, cx));
        }
    }

    /// The error shown under a step, if any.
    #[cfg(test)]
    pub fn step_error(&self, step: &str) -> Option<String> {
        match &self.screen {
            Screen::Evidence(v) => v.forms.get(step).and_then(|f| f.error.clone()),
            _ => None,
        }
    }

    /// `Some(ok)` once "Verify" has answered.
    pub fn verified(&self) -> Option<bool> {
        match &self.screen {
            Screen::Evidence(v) => match &v.verify {
                VerifyState::Done(r) => Some(matches!(r.as_ref(), Ok(r) if r.ok())),
                _ => None,
            },
            _ => None,
        }
    }

    /// The fingerprint shown with the evidence on screen.
    #[cfg(test)]
    pub fn shown_fingerprint(&self) -> Option<String> {
        match &self.screen {
            Screen::Evidence(v) => Some(v.fingerprint.clone()),
            _ => None,
        }
    }

    /// Once "Export PDF" has answered: the file it added, or why it failed.
    #[cfg(test)]
    pub fn pdf_result(&self) -> Option<Result<String, String>> {
        match &self.screen {
            Screen::Evidence(v) => match &v.pdf {
                PdfState::Done(r) => Some(
                    r.as_ref()
                        .as_ref()
                        .map(|o| o.output.clone())
                        .map_err(Clone::clone),
                ),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn project(root: &Path, base: &str, policy: Option<&str>) {
        write(root, "rigel-project.toml", "name = \"P\"\n");
        write(root, "rigel.toml", "name = \"c\"\n");
        write(
            root,
            "environments/qa.toml",
            &format!("name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n"),
        );
        write(
            root,
            "requirements.toml",
            "[[requirement]]\nid = \"REQ-1\"\ntext = \"Answers.\"\nrisk = \"low\"\n",
        );
        write(
            root,
            "01-ok.req.toml",
            "name = \"Ok\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok\"\n\n\
             [scripts.tests]\ncode = \"pm.test('200', () => pm.response.to.have.status(200));\"\n\n\
             [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\n",
        );
        if let Some(p) = policy {
            write(root, ".rigel/policy.toml", p);
        }
    }

    fn opts(root: &Path, out: &Path) -> ProtocolOptions {
        let mut o = ProtocolOptions::new(root, "Ada");
        o.trust = rigel_engine::Trust::Full;
        o.environment = Some("qa".into());
        o.out = Some(out.to_path_buf());
        o
    }

    #[tokio::test]
    async fn a_policy_denying_the_host_stops_the_send_and_is_recorded() {
        let s = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .mount(&s)
            .await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        project(
            &root,
            &s.uri(),
            Some("version = 1\n\n[[rule]]\nid = \"no-get\"\ndeny_methods = [\"GET\"]\n"),
        );
        let hook = governance(&root, true).unwrap();
        assert!(hook.is_some(), "the project's policy file is loaded");
        let out = tmp.path().join("ev");
        let res = run_governed(opts(&root, &out), hook).await;
        match res {
            Ok((_, denied)) => assert!(!denied.is_empty(), "the refusal is reported"),
            Err(e) => assert!(e.contains("policy"), "{e}"),
        }
        assert!(s.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_a_policy_the_run_sends() {
        let s = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .mount(&s)
            .await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        project(&root, &s.uri(), None);
        assert!(governance(&root, true).unwrap().is_none());
        let out = tmp.path().join("ev");
        let (run, denied) = run_governed(opts(&root, &out), None).await.unwrap();
        assert!(denied.is_empty());
        assert!(run.evidence.ok());
        assert_eq!(s.received_requests().await.unwrap().len(), 1);
    }
}
