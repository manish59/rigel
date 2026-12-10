//! Version control window: semantic change review with staging, three-way
//! merge conflict resolution, and GitHub pull requests for the collection repo.
//!
//! State and actions live here; rendering is in `view` and `diff`, and the
//! git / GitHub work in `model` (no gpui, unit-tested).

pub(crate) mod diff;
pub mod model;
mod view;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Entity, Subscription, Window};
use gpui_component::input::{InputEvent, InputState};
use rigel_vcs::provider::{NewComment, PrFilter, PullRequestInfo, ReviewEvent};
use rigel_vcs::{DiffSource, FileDiff, Hunk, MergeOutcome, Resolution};
use serde_json::Value as Json;

use crate::exec::runtime;
use model::{Overview, Remote, ReviewData};

/// An operation that stopped because git needs the author identity; retried after saving it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Retry {
    /// Commit the staged changes with this message.
    Commit(String),
    /// Merge this branch (or the upstream).
    Merge(Option<String>),
    /// Commit the resolved merge.
    Continue,
}

/// Which part of the window is showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    /// Semantic diff, staging and commit.
    Changes,
    /// Merge conflicts.
    Merge,
    /// Pull requests.
    Pulls,
}

/// What the Changes tab compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Src {
    /// Working tree against HEAD.
    Working,
    /// The index against HEAD.
    Staged,
    /// The working tree against the index.
    Unstaged,
    /// Two revisions typed by the user.
    Compare,
}

/// The version control window.
pub struct VcsView {
    root: Option<PathBuf>,
    tab: Tab,
    ov: Overview,
    busy: Option<&'static str>,
    /// `(is_error, text)` of the last result.
    notice: Option<(bool, String)>,
    // -- changes
    src: Src,
    raw: bool,
    compare: Option<(String, String)>,
    diffs: Vec<FileDiff>,
    sel: Option<String>,
    /// Only files whose path ends with this (set by "Show changes").
    filter: Option<String>,
    hunks: Vec<Hunk>,
    old_rev: Entity<InputState>,
    new_rev: Entity<InputState>,
    commit_msg: Entity<InputState>,
    // -- merge
    merge_sel: Option<String>,
    /// `file: field -> how` settled in this merge, newest last.
    settled: Vec<String>,
    raw_edit: Entity<InputState>,
    raw_edit_file: Option<String>,
    // -- pull requests
    remote: Option<Arc<Remote>>,
    prs: Option<Vec<PullRequestInfo>>,
    pr_filter: usize,
    pr_sel: Option<u64>,
    review: Option<ReviewData>,
    creating: bool,
    pr_draft: bool,
    /// Set while git needs the author's name and email; the op to retry after saving.
    pub(super) identity: Option<Retry>,
    id_name: Entity<InputState>,
    id_email: Entity<InputState>,
    review_body: Entity<InputState>,
    comment_body: Entity<InputState>,
    comment_line: Entity<InputState>,
    comment_file: Option<String>,
    pr_title: Entity<InputState>,
    pr_body: Entity<InputState>,
    _subs: Vec<Subscription>,
}

fn input(
    window: &mut Window,
    cx: &mut Context<VcsView>,
    placeholder: &str,
    multi: bool,
) -> Entity<InputState> {
    cx.new(|cx| {
        let st = InputState::new(window, cx).placeholder(placeholder.to_owned());
        if multi { st.multi_line(true) } else { st }
    })
}

impl VcsView {
    /// Create the window state (call `set_context` to point it at a collection).
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let old_rev = input(window, cx, "Older: branch, tag, commit or HEAD~1", false);
        let new_rev = input(window, cx, "Newer: branch, tag, commit or HEAD", false);
        let commit_msg = input(window, cx, "Commit message for the staged changes", false);
        let raw_edit = input(window, cx, "File contents", true);
        let review_body = input(
            window,
            cx,
            "Review comment (required to request changes)",
            true,
        );
        let comment_body = input(window, cx, "Comment on the selected file", true);
        let comment_line = input(window, cx, "Line (optional)", false);
        let pr_title = input(window, cx, "Title", false);
        let pr_body = input(window, cx, "Describe the change", true);
        let id_name = input(window, cx, "Your name", false);
        let id_email = input(window, cx, "you@example.com", false);
        let subs = [&commit_msg, &comment_line, &review_body, &comment_body]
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
            tab: Tab::Changes,
            ov: Overview::default(),
            busy: None,
            notice: None,
            src: Src::Working,
            raw: false,
            compare: None,
            diffs: Vec::new(),
            sel: None,
            filter: None,
            hunks: Vec::new(),
            old_rev,
            new_rev,
            commit_msg,
            merge_sel: None,
            settled: Vec::new(),
            raw_edit,
            raw_edit_file: None,
            remote: None,
            prs: None,
            pr_filter: 0,
            pr_sel: None,
            review: None,
            creating: false,
            pr_draft: false,
            identity: None,
            id_name,
            id_email,
            review_body,
            comment_body,
            comment_line,
            comment_file: None,
            pr_title,
            pr_body,
            _subs: subs,
        }
    }

    /// Point the window at the collection folder `root` and show `tab`.
    /// `filter` limits the Changes list to one request file.
    pub fn open(
        &mut self,
        root: PathBuf,
        tab: Tab,
        filter: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.root.as_ref() != Some(&root) {
            self.remote = None;
            self.prs = None;
            self.review = None;
            self.pr_sel = None;
            self.settled.clear();
        }
        self.root = Some(root);
        self.tab = tab;
        self.filter = filter;
        self.notice = None;
        self.reload(cx);
        if tab == Tab::Pulls {
            self.load_prs(cx);
        }
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.notice = None;
        if tab == Tab::Pulls && self.prs.is_none() {
            self.load_prs(cx);
        }
        cx.notify();
    }

    // ---- plumbing ---------------------------------------------------------------

    fn ok(&mut self, t: impl Into<String>) {
        self.notice = Some((false, t.into()));
    }

    fn fail(&mut self, t: impl Into<String>) {
        self.notice = Some((true, t.into()));
    }

    /// Run blocking `f` off the UI thread, then `done` on it; one job at a time.
    fn job<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<Self>,
        f: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(label);
        self.notice = None;
        cx.notify();
        let h = runtime().spawn_blocking(f);
        cx.spawn(async move |this, cx| {
            let r = h.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match r {
                    Ok(v) => done(this, v, cx),
                    Err(e) => this.fail(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Like [`Self::job`] for a future (pull request calls).
    fn job_async<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<Self>,
        fut: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(label);
        self.notice = None;
        cx.notify();
        let h = runtime().spawn(fut);
        cx.spawn(async move |this, cx| {
            let r = h.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match r {
                    Ok(v) => done(this, v, cx),
                    Err(e) => this.fail(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn diff_source(&self) -> Option<DiffSource> {
        Some(match self.src {
            Src::Working => DiffSource::WorkingTree,
            Src::Staged => DiffSource::Staged,
            Src::Unstaged => DiffSource::Unstaged,
            Src::Compare => {
                let (o, n) = self.compare.clone()?;
                DiffSource::Revs { old: o, new: n }
            }
        })
    }

    /// Reload the repository state, the diff list and the hunks of the selected file.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let src = self.diff_source();
        let want_hunks = self.raw && matches!(self.src, Src::Staged | Src::Unstaged);
        let staged = self.src == Src::Staged;
        let sel = self.sel.clone();
        let filter = self.filter.clone();
        let src_err = self.src == Src::Compare && src.is_none();
        let h = runtime().spawn_blocking(move || {
            let ov = model::load_overview(&root);
            let diffs = match &src {
                Some(s) if !ov.not_a_repo => model::load_diffs(&root, s),
                _ => Ok(Vec::new()),
            };
            let diffs = diffs.map(|d| {
                d.into_iter()
                    .filter(|f| filter.as_ref().is_none_or(|x| f.path.ends_with(x.as_str())))
                    .collect::<Vec<_>>()
            });
            let hunks = match (&sel, want_hunks) {
                (Some(p), true) => model::file_hunks(&root, p, staged).unwrap_or_default(),
                _ => Vec::new(),
            };
            (ov, diffs, hunks)
        });
        cx.spawn(async move |this, cx| {
            let Ok((ov, diffs, hunks)) = h.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.ov = ov;
                match diffs {
                    Ok(d) => {
                        this.diffs = d;
                        if src_err {
                            this.notice = None;
                        }
                    }
                    Err(e) => {
                        this.diffs.clear();
                        this.fail(e);
                    }
                }
                if !this
                    .sel
                    .as_ref()
                    .is_some_and(|s| this.diffs.iter().any(|d| &d.path == s))
                {
                    this.sel = this.diffs.first().map(|d| d.path.clone());
                }
                this.hunks = hunks;
                if this.ov.merge_in_progress
                    && !this
                        .merge_sel
                        .as_ref()
                        .is_some_and(|f| this.ov.conflicts.iter().any(|c| &c.file == f))
                {
                    this.merge_sel = this.ov.conflicts.first().map(|c| c.file.clone());
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- changes -----------------------------------------------------------------

    fn set_src(&mut self, src: Src, cx: &mut Context<Self>) {
        self.src = src;
        self.hunks.clear();
        self.reload(cx);
    }

    fn select_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.sel = Some(path);
        self.hunks.clear();
        self.reload(cx);
    }

    fn set_raw(&mut self, raw: bool, cx: &mut Context<Self>) {
        self.raw = raw;
        self.reload(cx);
    }

    fn run_compare(&mut self, cx: &mut Context<Self>) {
        let (o, n) = (
            self.old_rev.read(cx).value().trim().to_owned(),
            self.new_rev.read(cx).value().trim().to_owned(),
        );
        if o.is_empty() || n.is_empty() {
            self.fail("Enter both revisions to compare");
            cx.notify();
            return;
        }
        self.compare = Some((o, n));
        self.reload(cx);
    }

    fn stage(&mut self, paths: Vec<String>, on: bool, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.job(
            if on { "Staging" } else { "Unstaging" },
            cx,
            move || model::set_staged(&root, &paths, on),
            |this, r, cx| {
                if let Err(e) = r {
                    this.fail(e);
                }
                this.reload(cx);
            },
        );
    }

    fn stage_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(root), Some(path)) = (self.root.clone(), self.sel.clone()) else {
            return;
        };
        let staged = self.src == Src::Staged;
        self.job(
            if staged {
                "Unstaging hunk"
            } else {
                "Staging hunk"
            },
            cx,
            move || model::apply_hunk(&root, &path, index, staged),
            |this, r, cx| {
                match r {
                    Ok(()) => this.ok("Done"),
                    Err(e) => this.fail(e),
                }
                this.reload(cx);
            },
        );
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let msg = self.commit_msg.read(cx).value().to_string();
        self.commit_msg
            .update(cx, |m, cx| m.set_value("", window, cx));
        self.commit_with(msg, root, cx);
    }

    fn commit_with(&mut self, msg: String, root: PathBuf, cx: &mut Context<Self>) {
        let retry = Retry::Commit(msg.clone());
        self.job(
            "Committing",
            cx,
            move || model::commit_staged(&root, &msg),
            move |this, r, cx| {
                match r {
                    Ok(id) => this.ok(format!("Committed {}", &id[..id.len().min(8)])),
                    Err(e) => this.fail_or_ask(e, retry),
                }
                this.reload(cx);
            },
        );
    }

    /// Show `e`, or, when git needs the author identity, the inline identity prompt.
    fn fail_or_ask(&mut self, e: String, retry: Retry) {
        if model::is_identity_error(&e) {
            self.notice = None;
            self.identity = Some(retry);
        } else {
            self.fail(e);
        }
    }

    /// Save the identity from the prompt, then run the stopped operation again.
    pub(super) fn save_identity(&mut self, global: bool, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let name = self.id_name.read(cx).value().to_string();
        let email = self.id_email.read(cx).value().to_string();
        let r2 = root.clone();
        self.job(
            "Saving your name and email",
            cx,
            move || model::set_identity(&r2, &name, &email, global),
            move |this, r, cx| match r {
                Ok(()) => match this.identity.take() {
                    Some(Retry::Commit(msg)) => this.commit_with(msg, root, cx),
                    Some(Retry::Merge(b)) => this.start_merge(b, cx),
                    Some(Retry::Continue) => this.merge_continue(cx),
                    None => {}
                },
                Err(e) => this.fail(e),
            },
        );
    }

    /// Close the identity prompt without saving.
    pub(super) fn cancel_identity(&mut self, cx: &mut Context<Self>) {
        self.identity = None;
        cx.notify();
    }

    // ---- merge -------------------------------------------------------------------

    fn start_merge(&mut self, branch: Option<String>, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.settled.clear();
        let retry = Retry::Merge(branch.clone());
        self.job(
            "Merging",
            cx,
            move || model::merge(&root, branch.as_deref()),
            move |this, r, cx| {
                match r {
                    Ok(MergeOutcome::UpToDate) => this.ok("Already up to date"),
                    Ok(MergeOutcome::Merged { auto_resolved, .. }) => this.ok(format!(
                        "Merged; {} file(s) combined field by field",
                        auto_resolved.len()
                    )),
                    Ok(MergeOutcome::Conflicted { conflicts, .. }) => this.ok(format!(
                        "{} conflicting field(s) need a decision",
                        conflicts.len()
                    )),
                    Err(e) => this.fail_or_ask(e, retry),
                }
                this.reload(cx);
            },
        );
    }

    fn resolve(&mut self, file: String, field: String, how: Resolution, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let label = match &how {
            Resolution::Ours => "ours",
            Resolution::Theirs => "theirs",
            Resolution::Base => "base",
            Resolution::Custom(_) => "edited",
        };
        let note = if field.is_empty() {
            format!("{file}: whole file -> {label}")
        } else {
            format!("{file}: {field} -> {label}")
        };
        self.job(
            "Resolving",
            cx,
            move || model::resolve(&root, &file, &field, how),
            move |this, r, cx| {
                match r {
                    Ok(out) => {
                        this.settled.push(note);
                        if out.merge_ready {
                            this.ok("All conflicts resolved. Continue the merge to commit it.");
                        } else if out.file_resolved {
                            this.ok(format!("{} resolved", out.file));
                        }
                    }
                    Err(e) => this.fail(e),
                }
                this.raw_edit_file = None;
                this.reload(cx);
            },
        );
    }

    fn select_conflict_file(&mut self, file: String, cx: &mut Context<Self>) {
        // The raw editor reloads the file on the next render.
        self.raw_edit_file = None;
        self.merge_sel = Some(file);
        cx.notify();
    }

    /// Fill the raw editor with the selected conflicted file when it changed.
    fn sync_raw_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(root), Some(file)) = (self.root.clone(), self.merge_sel.clone()) else {
            return;
        };
        if self.tab != Tab::Merge || self.raw_edit_file.as_ref() == Some(&file) {
            return;
        }
        self.raw_edit_file = Some(file.clone());
        let text = model::read_file(&root, &file);
        let editor = self.raw_edit.clone();
        cx.defer_in(window, move |_, window, cx| {
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        });
    }

    fn save_raw(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.merge_sel.clone() else {
            return;
        };
        let text = self.raw_edit.read(cx).value().to_string();
        self.resolve(
            file,
            String::new(),
            Resolution::Custom(Json::String(text)),
            cx,
        );
    }

    fn merge_continue(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.job(
            "Committing merge",
            cx,
            move || model::merge_continue(&root),
            |this, r, cx| {
                match r {
                    Ok(id) => {
                        this.settled.clear();
                        this.ok(format!("Merge committed {}", &id[..id.len().min(8)]));
                    }
                    Err(e) => this.fail_or_ask(e, Retry::Continue),
                }
                this.reload(cx);
            },
        );
    }

    fn merge_abort(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.job(
            "Aborting merge",
            cx,
            move || model::merge_abort(&root),
            |this, r, cx| {
                match r {
                    Ok(()) => {
                        this.settled.clear();
                        this.ok("Merge aborted; your branch is as it was");
                    }
                    Err(e) => this.fail(e),
                }
                this.reload(cx);
            },
        );
    }

    // ---- pull requests --------------------------------------------------------------

    fn filter_of(&self) -> PrFilter {
        match self.pr_filter {
            0 => PrFilter::Open,
            1 => PrFilter::Closed,
            _ => PrFilter::All,
        }
    }

    /// Build the GitHub client once (keychain read and `origin` lookup are blocking).
    fn with_remote(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Arc<Remote>, &mut Context<Self>) + 'static,
    ) {
        if let Some(r) = self.remote.clone() {
            then(self, r, cx);
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        self.job(
            "Connecting to GitHub",
            cx,
            move || model::remote(&root),
            |this, r, cx| match r {
                Ok(r) => {
                    let r = Arc::new(r);
                    this.remote = Some(r.clone());
                    then(this, r, cx);
                }
                Err(e) => {
                    this.prs = Some(Vec::new());
                    this.fail(e);
                }
            },
        );
    }

    fn load_prs(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter_of();
        self.with_remote(cx, move |this, r, cx| {
            this.job_async(
                "Loading pull requests",
                cx,
                async move { model::list_prs(&r, filter).await },
                |this, res, _| match res {
                    Ok(p) => this.prs = Some(p),
                    Err(e) => {
                        this.prs = Some(Vec::new());
                        this.fail(e);
                    }
                },
            );
        });
    }

    /// Screenshot runs only: open pull request `n`.
    pub fn demo_open_pr(&mut self, n: u64, cx: &mut Context<Self>) {
        self.open_pr(n, cx);
    }

    fn open_pr(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.pr_sel = Some(number);
        self.creating = false;
        self.review = None;
        self.comment_file = None;
        self.with_remote(cx, move |this, r, cx| {
            this.job_async(
                "Loading pull request",
                cx,
                async move { model::load_review(&root, &r, number).await },
                |this, res, _| match res {
                    Ok(d) => this.review = Some(d),
                    Err(e) => this.fail(e),
                },
            );
        });
    }

    fn submit_review(&mut self, event: ReviewEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(n), Some(remote)) = (self.pr_sel, self.remote.clone()) else {
            return;
        };
        let body = self.review_body.read(cx).value().to_string();
        if event == ReviewEvent::RequestChanges && body.trim().is_empty() {
            self.fail("Write what needs to change before requesting changes");
            cx.notify();
            return;
        }
        self.review_body
            .update(cx, |b, cx| b.set_value("", window, cx));
        self.job_async(
            "Submitting review",
            cx,
            async move { model::submit_review(&remote, n, event, &body).await },
            move |this, r, cx| match r {
                Ok(()) => {
                    this.ok(match event {
                        ReviewEvent::Approve => "Approved",
                        ReviewEvent::RequestChanges => "Requested changes",
                        ReviewEvent::Comment => "Comment posted",
                    });
                    this.open_pr(n, cx);
                }
                Err(e) => this.fail(e),
            },
        );
    }

    fn post_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(n), Some(remote)) = (self.pr_sel, self.remote.clone()) else {
            return;
        };
        let body = self.comment_body.read(cx).value().to_string();
        let line = self
            .comment_line
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .ok();
        let file = self.comment_file.clone();
        let c = NewComment { body, file, line };
        self.comment_body
            .update(cx, |b, cx| b.set_value("", window, cx));
        self.comment_line
            .update(cx, |b, cx| b.set_value("", window, cx));
        self.job_async(
            "Posting comment",
            cx,
            async move { model::add_comment(&remote, n, c).await },
            move |this, r, cx| match r {
                Ok(()) => {
                    this.ok("Comment posted");
                    this.open_pr(n, cx);
                }
                Err(e) => this.fail(e),
            },
        );
    }

    fn checkout_pr(&mut self, cx: &mut Context<Self>) {
        let (Some(n), Some(root)) = (self.pr_sel, self.root.clone()) else {
            return;
        };
        self.job(
            "Checking out",
            cx,
            move || model::checkout_pr(&root, n),
            |this, r, cx| {
                match r {
                    Ok(b) => this.ok(format!("Switched to {b}")),
                    Err(e) => this.fail(e),
                }
                this.reload(cx);
            },
        );
    }

    fn create_pr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let title = self.pr_title.read(cx).value().to_string();
        let body = self.pr_body.read(cx).value().to_string();
        let draft = self.pr_draft;
        self.pr_title
            .update(cx, |b, cx| b.set_value("", window, cx));
        self.pr_body.update(cx, |b, cx| b.set_value("", window, cx));
        self.with_remote(cx, move |this, r, cx| {
            this.job_async(
                "Creating pull request",
                cx,
                async move { model::create_pr(&root, &r, title, body, draft).await },
                |this, res, cx| match res {
                    Ok(pr) => {
                        this.ok(format!("Opened pull request #{}", pr.number));
                        this.creating = false;
                        let n = pr.number;
                        this.prs = None;
                        this.load_prs(cx);
                        this.pr_sel = Some(n);
                    }
                    Err(e) => this.fail(e),
                },
            );
        });
    }
}

/// Read access for tests and the `--qa` driver (suite O, removed).
#[allow(dead_code)]
impl VcsView {
    /// Test accessor: the diff list as `(path, field paths)`.
    pub fn diff_summary(&self) -> Vec<(String, Vec<String>)> {
        self.diffs
            .iter()
            .map(|d| {
                (
                    d.path.clone(),
                    d.fields.iter().map(|f| f.path.clone()).collect(),
                )
            })
            .collect()
    }

    /// Test accessor: open conflicts as `(file, field)`.
    pub fn conflict_summary(&self) -> Vec<(String, String)> {
        self.ov
            .conflicts
            .iter()
            .map(|c| (c.file.clone(), c.field.clone()))
            .collect()
    }

    /// Test accessor: merge in progress.
    pub fn merging(&self) -> bool {
        self.ov.merge_in_progress
    }

    /// Test accessor: last notice.
    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|(_, t)| t.as_str())
    }

    /// Test accessor: staged state of a path as `(staged, unstaged)`.
    pub fn staged_of(&self, path: &str) -> (bool, bool) {
        self.staged_state(path)
    }

    /// The commit message field of the Changes tab.
    pub fn qa_commit_msg(&self) -> Entity<InputState> {
        self.commit_msg.clone()
    }

    /// The two revision fields of "Compare" (old, new).
    pub fn qa_revs(&self) -> (Entity<InputState>, Entity<InputState>) {
        (self.old_rev.clone(), self.new_rev.clone())
    }

    /// Local branches offered by the Merge tab.
    pub fn qa_branches(&self) -> Vec<String> {
        self.ov.branches.clone()
    }
}

#[cfg(test)]
impl VcsView {
    /// Test hooks that call the private actions.
    pub fn t_stage(&mut self, paths: Vec<String>, on: bool, cx: &mut Context<Self>) {
        self.stage(paths, on, cx);
    }

    /// Test hook: start a merge.
    pub fn t_merge(&mut self, branch: &str, cx: &mut Context<Self>) {
        self.start_merge(Some(branch.to_owned()), cx);
    }

    /// Test hook: settle one field.
    pub fn t_resolve(&mut self, file: &str, field: &str, how: Resolution, cx: &mut Context<Self>) {
        self.resolve(file.to_owned(), field.to_owned(), how, cx);
    }

    /// Test hook: continue the merge.
    pub fn t_continue(&mut self, cx: &mut Context<Self>) {
        self.merge_continue(cx);
    }

    /// Test hook: a commit of `msg` failed because git does not know the author.
    pub fn t_identity_unknown_on_commit(&mut self, msg: &str) {
        self.fail_or_ask(
            rigel_vcs::VcsError::IdentityUnknown.to_string(),
            Retry::Commit(msg.to_owned()),
        );
    }

    /// Test hook: fill the identity prompt and press "Save and retry".
    pub fn t_save_identity(
        &mut self,
        name: &str,
        email: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.id_name
            .update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
        self.id_email
            .update(cx, |i, cx| i.set_value(email.to_owned(), window, cx));
        self.save_identity(false, cx);
    }

    /// Test accessor: the identity prompt is showing.
    pub fn identity_prompt(&self) -> bool {
        self.identity.is_some()
    }
}
