//! The Git panel: a right-side drawer with branch, request-level changes,
//! commit, pull, push and Publish. All git work runs off the UI thread.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, IntoElement, SharedString, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_vcs::Strategy;
use rigel_vcs::publish::PublishMode;

use super::model::{
    DiffLine, PublishEnv, PublishReport, PullReport, Snapshot, commit, integrate, load_snapshot,
    publish_flow, pull, push, switch_branch,
};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};

/// Requests the Git panel makes of the app.
pub enum GitEvent {
    /// Open the Version control window (semantic diff, merge, pull requests).
    OpenReview,
}

impl gpui::EventEmitter<GitEvent> for GitPanel {}

/// What the `--qa` driver read from the Git panel (suite O, removed): kept for the panel's
/// tests.
#[allow(dead_code)]
impl GitPanel {
    /// The commit message field.
    pub fn qa_message(&self) -> Entity<InputState> {
        self.message.clone()
    }

    /// The new-branch name field.
    pub fn qa_branch_input(&self) -> Entity<InputState> {
        self.branch.clone()
    }

    /// The repository state shown.
    pub fn qa_snapshot(&self) -> Snapshot {
        self.snap.clone()
    }

    /// The running operation, if any.
    pub fn qa_busy(&self) -> Option<&'static str> {
        self.busy
    }

    /// The last result: `(is_error, text)`.
    pub fn qa_notice(&self) -> Option<(bool, String)> {
        self.notice.clone()
    }

    /// Forget the last result, so the next operation's notice can be told apart from it.
    pub fn qa_clear_notice(&mut self) {
        self.notice = None;
    }

    /// The incoming or published request diff under the notice.
    pub fn qa_detail(&self) -> Vec<String> {
        self.detail
            .iter()
            .map(|l| format!("{} {}", l.sign, l.text))
            .collect()
    }

    /// Pull found diverged branches (Rebase / Merge shown).
    pub fn qa_diverged(&self) -> bool {
        self.diverged
    }
}

/// Git panel state.
pub struct GitPanel {
    root: PathBuf,
    snap: Snapshot,
    busy: Option<&'static str>,
    /// `(is_error, text)` last result.
    notice: Option<(bool, String)>,
    /// Incoming or published request diff to show under the notice.
    detail: Vec<DiffLine>,
    /// URL to open ("Open PR").
    pr_url: Option<String>,
    /// Pull diverged: offer rebase / merge.
    diverged: bool,
    /// Policy `ask`: waiting for Direct / PR.
    asking: bool,
    message: Entity<InputState>,
    branch: Entity<InputState>,
}

impl GitPanel {
    /// Create the panel for the collection at `root` and load its state.
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx
            .new(|cx| InputState::new(window, cx).placeholder("Commit message (blank: generated)"));
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let mut this = Self {
            root,
            snap: Snapshot::default(),
            busy: None,
            notice: None,
            detail: Vec::new(),
            pr_url: None,
            diverged: false,
            asking: false,
            message,
            branch,
        };
        this.refresh(cx);
        this
    }

    /// Reload branch and changes.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let job = runtime().spawn_blocking(move || load_snapshot(&root));
        cx.spawn(async move |this, cx| {
            if let Ok(snap) = job.await {
                let _ = this.update(cx, |this, cx| {
                    this.snap = snap;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Run `job` in the blocking pool, then `done` on the UI thread; refreshes afterwards.
    fn work<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(label);
        self.notice = None;
        cx.notify();
        let handle = runtime().spawn_blocking(job);
        cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if let Ok(v) = res {
                    done(this, v);
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn fail(&mut self, e: impl std::fmt::Display) {
        self.notice = Some((true, e.to_string()));
    }

    fn ok(&mut self, text: impl Into<String>) {
        self.notice = Some((false, text.into()));
    }

    fn do_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.message.read(cx).value().to_string();
        let root = self.root.clone();
        self.message.update(cx, |m, cx| m.set_value("", window, cx));
        self.work(
            "Committing",
            cx,
            move || commit(&root, &msg),
            |this, r| match r {
                Ok(id) => this.ok(format!("Committed {}", &id[..id.len().min(8)])),
                Err(e) => this.fail(e),
            },
        );
    }

    fn do_pull(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.diverged = false;
        self.detail.clear();
        self.work(
            "Pulling",
            cx,
            move || pull(&root),
            |this, r| match r {
                Ok(PullReport::UpToDate) => this.ok("Already up to date"),
                Ok(PullReport::Updated(lines)) => {
                    this.ok(format!("Pulled; {} request change(s)", lines.len()));
                    this.detail = lines;
                }
                Ok(PullReport::Diverged {
                    ahead,
                    behind,
                    incoming,
                }) => {
                    this.ok(format!(
                        "Diverged: {ahead} local and {behind} upstream commit(s). Rebase or merge?"
                    ));
                    this.diverged = true;
                    this.detail = incoming;
                }
                Err(e) => this.fail(e),
            },
        );
    }

    fn do_integrate(&mut self, strategy: Strategy, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.diverged = false;
        self.work(
            "Integrating",
            cx,
            move || integrate(&root, strategy),
            |this, r| match r {
                Ok(()) => this.ok("Integrated upstream changes"),
                Err(e) => this.fail(e),
            },
        );
    }

    fn do_push(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.work(
            "Pushing",
            cx,
            move || push(&root),
            |this, r| match r {
                Ok(url) => {
                    this.ok("Pushed");
                    this.pr_url = url;
                }
                Err(e) => this.fail(e),
            },
        );
    }

    fn do_switch(&mut self, name: String, create: bool, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.work(
            "Switching branch",
            cx,
            move || switch_branch(&root, &name, create),
            |this, r| match r {
                Ok(()) => this.ok("Switched branch"),
                Err(e) => this.fail(e),
            },
        );
    }

    /// Publish per the `[git]` policy; `choice` answers `ask`.
    fn do_publish(&mut self, choice: Option<PublishMode>, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let root = self.root.clone();
        let msg = self.message.read(cx).value().to_string();
        let msg = (!msg.trim().is_empty()).then_some(msg);
        self.busy = Some("Publishing");
        self.asking = false;
        self.notice = None;
        self.detail.clear();
        cx.notify();
        let handle = runtime().spawn(async move {
            let env = tokio::task::spawn_blocking(PublishEnv::from_env)
                .await
                .map_err(|e| e.to_string())?;
            publish_flow(root, env, choice, msg)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match res {
                    Ok(Ok(PublishReport::NeedsChoice { message })) => {
                        this.asking = true;
                        this.ok(format!("Publish \"{}\": directly or as a pull request?", {
                            message.lines().next().unwrap_or("")
                        }));
                    }
                    Ok(Ok(PublishReport::Done {
                        mode,
                        branch,
                        pull_request_url,
                        fell_back,
                        excluded,
                        ..
                    })) => {
                        let mut t = match mode {
                            PublishMode::Direct => format!("Published to {branch}"),
                            PublishMode::Pr => format!("Pushed {branch}"),
                        };
                        if fell_back {
                            t.push_str(" (base branch is protected: opened a pull request)");
                        }
                        if !excluded.is_empty() {
                            t.push_str(&format!("; left out {} file(s)", excluded.len()));
                        }
                        this.ok(t);
                        this.pr_url = pull_request_url;
                    }
                    Ok(Err(e)) => this.fail(e),
                    Err(e) => this.fail(e),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn btn(id: &'static str, label: &str, p: Palette, primary: bool) -> gpui::Stateful<gpui::Div> {
    let b = crate::qa::idiv(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .child(SharedString::from(label.to_owned()));
    if primary {
        b.bg(p.c(p.accent))
            .text_color(p.c(p.on_accent))
            .hover(move |h| h.bg(p.c(p.accent_hi)))
    } else {
        b.bg(p.c(p.raised))
            .text_color(p.c(p.text))
            .border_1()
            .border_color(p.c(p.border))
            .hover(move |h| h.border_color(p.c(p.accent)))
    }
}

fn heading(text: &str, p: Palette) -> Div2 {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.muted))
        .child(SharedString::from(text.to_uppercase()))
}

type Div2 = gpui::Div;

fn diff_row(i: usize, l: &DiffLine, p: Palette) -> AnyElement {
    let color = match l.sign {
        '+' => p.ok,
        '-' => p.err,
        _ => p.warn,
    };
    div()
        .id(("gd", i))
        .flex()
        .gap(s(8.))
        .text_size(s(font::S))
        .child(
            div()
                .w(s(12.))
                .text_color(p.c(color))
                .child(SharedString::from(l.sign.to_string())),
        )
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .child(SharedString::from(l.text.clone())),
        )
        .into_any_element()
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let busy = self.busy.is_some();
        let snap = &self.snap;

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Git"),
            )
            .child(
                div()
                    .flex()
                    .gap(s(6.))
                    .child(
                        btn("git-review", "Review changes", p, true)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(GitEvent::OpenReview))),
                    )
                    .child(
                        btn("git-refresh", "Refresh", p, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.refresh(cx);
                            },
                        )),
                    ),
            );

        if snap.not_a_repo {
            return div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .p(s(14.))
                .child(header)
                .child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.muted))
                        .child("This project is not inside a git repository."),
                )
                .into_any_element();
        }

        let branch = snap.branch.clone().unwrap_or_else(|| "(detached)".into());
        let sync = match (&snap.upstream, snap.ahead, snap.behind) {
            (None, ..) => "no upstream".to_owned(),
            (_, 0, 0) => "in sync".to_owned(),
            (_, a, b) => format!("{a} ahead, {b} behind"),
        };
        let branches: Vec<AnyElement> = snap
            .branches
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let on = snap.branch.as_deref() == Some(b.as_str());
                let name = b.clone();
                crate::qa::idiv(("gb", i))
                    .px(s(8.))
                    .h(s(22.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::S))
                    .text_size(s(font::S))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
                    .when(!on, |d| {
                        d.bg(p.c(p.raised))
                            .text_color(p.c(p.text))
                            .hover(move |h| h.bg(p.c(p.selection)))
                    })
                    .child(SharedString::from(b.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !on {
                            this.do_switch(name.clone(), false, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();

        let changes: Vec<AnyElement> = snap
            .changes
            .iter()
            .enumerate()
            .map(|(i, l)| diff_row(i, l, p))
            .collect();
        let incoming: Vec<AnyElement> = self
            .detail
            .iter()
            .enumerate()
            .map(|(i, l)| diff_row(1000 + i, l, p))
            .collect();

        let notice = self.notice.as_ref().map(|(err, t)| {
            div()
                .p(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(p.raised))
                .border_1()
                .border_color(p.c(if *err { p.err } else { p.border }))
                .text_size(s(font::S))
                .text_color(p.c(if *err { p.err } else { p.text }))
                .child(SharedString::from(t.clone()))
        });

        let policy = format!("{:?}", snap.policy).to_lowercase();
        let excluded = (!snap.excluded.is_empty()).then(|| {
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.muted))
                .child(SharedString::from(format!(
                    "Not published: {}",
                    snap.excluded
                        .iter()
                        .map(|e| format!("{} ({})", e.path, e.reason))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
        });

        crate::qa::idiv("git-panel")
            .flex()
            .flex_col()
            .gap(s(10.))
            .p(s(14.))
            .size_full()
            .overflow_y_scroll()
            .child(header)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(s(font::M))
                            .child(SharedString::from(branch)),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(sync)),
                    ),
            )
            .child(heading("Branches", p))
            .child(div().flex().flex_wrap().gap(s(4.)).children(branches))
            .child(
                div()
                    .flex()
                    .gap(s(6.))
                    .child(div().flex_1().child(Input::new(&self.branch)))
                    .child(
                        btn("git-newbranch", "Create", p, false).on_click(cx.listener(
                            |this, _, window, cx| {
                                let name = this.branch.read(cx).value().trim().to_owned();
                                if !name.is_empty() {
                                    this.branch.update(cx, |b, cx| b.set_value("", window, cx));
                                    this.do_switch(name, true, cx);
                                }
                            },
                        )),
                    ),
            )
            .child(heading(
                &format!("Changed requests ({} file(s))", snap.file_count),
                p,
            ))
            .child(div().flex().flex_col().gap(s(3.)).children(changes))
            .children(excluded)
            .child(Input::new(&self.message))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(s(6.))
                    .child(
                        btn("git-commit", "Commit", p, false).on_click(
                            cx.listener(|this, _, window, cx| this.do_commit(window, cx)),
                        ),
                    )
                    .child(
                        btn("git-pull", "Pull", p, false)
                            .on_click(cx.listener(|this, _, _, cx| this.do_pull(cx))),
                    )
                    .child(
                        btn("git-push", "Push", p, false)
                            .on_click(cx.listener(|this, _, _, cx| this.do_push(cx))),
                    )
                    .child(
                        btn("git-publish", &format!("Publish ({policy})"), p, true)
                            .on_click(cx.listener(|this, _, _, cx| this.do_publish(None, cx))),
                    ),
            )
            .when(self.asking, |d| {
                d.child(
                    div()
                        .flex()
                        .gap(s(6.))
                        .child(btn("git-direct", "Publish directly", p, false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.do_publish(Some(PublishMode::Direct), cx)
                            }),
                        ))
                        .child(
                            btn("git-pr", "Open pull request", p, true).on_click(cx.listener(
                                |this, _, _, cx| this.do_publish(Some(PublishMode::Pr), cx),
                            )),
                        ),
                )
            })
            .when(self.diverged, |d| {
                d.child(
                    div()
                        .flex()
                        .gap(s(6.))
                        .child(btn("git-rebase", "Rebase", p, false).on_click(
                            cx.listener(|this, _, _, cx| this.do_integrate(Strategy::Rebase, cx)),
                        ))
                        .child(btn("git-merge", "Merge", p, false).on_click(
                            cx.listener(|this, _, _, cx| this.do_integrate(Strategy::Merge, cx)),
                        )),
                )
            })
            .children(self.busy.map(|b| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(format!("{b}…")))
            }))
            .children(notice)
            .children(self.pr_url.clone().map(|url| {
                let u = url.clone();
                btn("git-openpr", "Open pull request in browser", p, false)
                    .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&u)))
                    .tooltip(crate::ui::tip(url))
            }))
            .when(!incoming.is_empty(), |d| {
                d.child(heading("Request changes", p))
                    .child(div().flex().flex_col().gap(s(3.)).children(incoming))
            })
            .opacity(if busy { 0.85 } else { 1.0 })
            .into_any_element()
    }
}

impl crate::app::AppView {
    /// Open or close the Git drawer for the current collection.
    pub fn toggle_git_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_panel.take().is_some() {
            cx.notify();
            return;
        }
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            self.toast = Some("Open a project first".into());
            cx.notify();
            return;
        };
        let panel = cx.new(|cx| GitPanel::new(root, window, cx));
        cx.subscribe(&panel, |this: &mut Self, _, ev: &GitEvent, cx| match ev {
            GitEvent::OpenReview => this.open_vcs(crate::panels::vcs::Tab::Changes, None, cx),
        })
        .detach();
        self.git_panel = Some(panel);
        cx.notify();
    }

    /// The Git drawer overlay, if open.
    pub fn render_git_drawer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.git_panel.clone()?;
        let p = pal(cx);
        Some(
            gpui_component::layer::deferred(
                div()
                    .absolute()
                    .top(s(40.))
                    .right_0()
                    .bottom(s(26.))
                    .w(s(380.))
                    .occlude()
                    .bg(p.c(p.panel))
                    .border_l_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .child(panel),
            )
            .into_any_element(),
        )
    }
}
