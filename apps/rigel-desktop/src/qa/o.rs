//! QA cases, suite O: version control (see `docs/qa/cases/O.md`).
//!
//! Every remote is a local bare repository in the case's temp folder, reached by a
//! `file://` URL: no network, no real repositories, no credentials. The runner points git
//! at a throwaway config (`GIT_CONFIG_GLOBAL`), so your identity, hooks and credential
//! helpers are never used. Setup and "a teammate's" commits are plain git commands; every
//! step of the user is a click or typing in the app.

use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::panels::git::GitPanel;
use crate::panels::vcs::VcsView;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        ("O1.1", "Clone a collection by URL (file://)", o1_1),
        ("O1.2", "Git panel: request changes, commit and push", o1_2),
        (
            "O1.3",
            "Git panel: pull shows the incoming request changes",
            o1_3
        ),
        ("O1.4", "Git panel: create and switch branches", o1_4),
        ("O1.5", "Git panel: diverged pull, then rebase", o1_5),
        ("O1.6", "Git panel: a folder that is not a repository", o1_6),
        (
            "O2.1",
            "Review changes: field-level diff, stage, commit",
            o2_1
        ),
        ("O2.2", "Review changes: compare two revisions", o2_2),
        (
            "O2.3",
            "Merge: per-field conflict resolver, then continue",
            o2_3
        ),
        (
            "O2.4",
            "Merge: continue with an open conflict is refused; abort",
            o2_4
        ),
    ]
}

// ---- setup ---------------------------------------------------------------------------

/// Run git in `dir` (setup and "a teammate"); records a failure when it fails.
fn git(q: &mut Qa, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        Ok(o) => {
            q.fail(format!(
                "setup: git {args:?} failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ));
            String::new()
        }
        Err(e) => {
            q.fail(format!("setup: cannot run git: {e}"));
            String::new()
        }
    }
}

/// `file://` URL of a local path.
fn file_url(p: &Path) -> String {
    format!("file://{}", p.display())
}

/// Make the collection copy a repository with one commit, pushed to a bare remote in the
/// scratch folder. Returns the bare remote's path.
fn repo_with_remote(q: &mut Qa) -> PathBuf {
    let root = q.collection();
    let bare = q.scratch().join("remote.git");
    let _ = std::fs::remove_dir_all(&bare);
    git(q, &root, &["init", "-q", "-b", "main"]);
    git(q, &root, &["add", "."]);
    git(q, &root, &["commit", "-q", "-m", "init"]);
    let b = bare.display().to_string();
    git(q, &q.scratch(), &["init", "-q", "--bare", "-b", "main", &b]);
    git(q, &root, &["remote", "add", "origin", &file_url(&bare)]);
    git(q, &root, &["push", "-q", "-u", "origin", "main"]);
    bare
}

/// A teammate's clone of `bare`.
fn teammate(q: &mut Qa, bare: &Path) -> PathBuf {
    let other = q.scratch().join("teammate");
    let _ = std::fs::remove_dir_all(&other);
    let o = other.display().to_string();
    git(q, &q.scratch(), &["clone", "-q", &file_url(bare), &o]);
    other
}

/// Replace `from` by `to` in the request file `rel` under `dir`.
fn edit(q: &mut Qa, dir: &Path, rel: &str, from: &str, to: &str) {
    let p = dir.join(rel);
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    if !text.contains(from) {
        q.fail(format!("setup: {rel} has no {from:?}"));
    }
    let _ = std::fs::write(&p, text.replacen(from, to, 1));
}

const HEALTH: &str = "01-public/01-health.req.toml";
const ECHO: &str = "01-public/05-echo-delete.req.toml";

// ---- Git panel -----------------------------------------------------------------------

fn read_panel<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&GitPanel) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| v.git_panel.as_ref().map(|p| f(p.read(cx))))
        .flatten()
}

/// Open the Git panel from the palette; waits for its first snapshot.
async fn open_panel(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    if !q.palette(cx, "Git: toggle panel").await {
        return false;
    }
    let ok = q
        .wait(cx, "the Git panel", 10, |v, cx| {
            v.git_panel.as_ref().is_some_and(|p| {
                let s = p.read(cx).qa_snapshot();
                s.branch.is_some() || s.not_a_repo
            })
        })
        .await;
    sleep(cx, 300).await;
    ok
}

/// Click `button` and wait for the operation's notice.
async fn run_op(q: &mut Qa, cx: &mut AsyncWindowContext, button: &str) -> Option<(bool, String)> {
    // Clear the last notice: two operations can end with the same text ("Switched branch").
    let _ = q.view.update(cx, |v, cx| {
        if let Some(p) = &v.git_panel {
            p.update(cx, |p, _| p.qa_clear_notice());
        }
    });
    q.click(cx, button).await;
    q.wait(cx, &format!("{button} to finish"), 20, move |v, cx| {
        v.git_panel.as_ref().is_some_and(|p| {
            let p = p.read(cx);
            p.qa_busy().is_none() && p.qa_notice().is_some()
        })
    })
    .await;
    sleep(cx, 300).await;
    let n = read_panel(q, cx, |p| p.qa_notice()).flatten();
    q.note(format!("{button}: {n:?}"));
    n
}

async fn o1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // A remote repository that holds the collection.
    let bare = repo_with_remote(q);
    let url = file_url(&bare);
    let input = q.read(cx, |v, _| v.clone_input.clone());
    q.fill(cx, input, &url).await;
    q.shot(cx, "url").await;
    q.click(cx, "w-clone").await;
    let data = crate::paths::data_dir();
    // Compare canonical paths: the temp data folder is /var/… on one side, /private/var/… on
    // the other.
    let data = data.canonicalize().unwrap_or(data);
    let ok = q
        .wait(cx, "the cloned collection to open", 30, move |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| {
                    w.root.canonicalize().is_ok_and(|r| r.starts_with(&data))
                        && w.root.join("rigel.toml").is_file()
                })
        })
        .await;
    q.check("the clone opened from the app's data folder", ok);
    let rows = q.read(cx, |v, _| v.rows.len()).unwrap_or(0);
    q.check(
        format!("the sidebar lists the collection ({rows} rows)"),
        rows >= 4,
    );
    q.shot(cx, "cloned").await;
    // A URL that embeds a password is refused before git runs.
    q.click(cx, "coll-close-0").await;
    q.wait(cx, "the welcome screen", 5, |v, _| v.ws.is_none())
        .await;
    let input = q.read(cx, |v, _| v.clone_input.clone());
    q.fill(cx, input, "https://user:secret@example.test/repo.git")
        .await;
    q.click(cx, "w-clone").await;
    sleep(cx, 1500).await;
    let opened = q.read(cx, |v, _| v.ws.is_some()).unwrap_or(true);
    q.check("a URL with an embedded password opens nothing", !opened);
    q.shot(cx, "refused").await;
}

async fn o1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let bare = repo_with_remote(q);
    q.open_collection(cx).await;
    // Change a request in the app and save it.
    if !q.open(cx, HEALTH).await {
        return;
    }
    q.set_url(cx, "{{base_url}}/health?from=git").await;
    q.key(cx, "escape");
    q.key(cx, "cmd-s");
    sleep(cx, 500).await;
    if !open_panel(q, cx).await {
        return;
    }
    let snap = read_panel(q, cx, |p| p.qa_snapshot()).unwrap_or_default();
    q.eq("branch", snap.branch.as_deref(), Some("main"));
    q.check(
        format!("the request change is listed ({:?})", snap.changes.len()),
        !snap.changes.is_empty(),
    );
    q.eq("files to commit", snap.file_count, 1);
    q.shot(cx, "changes").await;
    let msg = read_panel(q, cx, |p| p.qa_message());
    q.fill(cx, msg, "qa: health asks from git").await;
    let n = run_op(q, cx, "git-commit").await;
    q.check(
        "Commit says Committed",
        n.as_ref()
            .is_some_and(|(e, t)| !e && t.starts_with("Committed")),
    );
    q.shot(cx, "committed").await;
    let n = run_op(q, cx, "git-push").await;
    q.check(
        "Push says Pushed",
        n.as_ref().is_some_and(|(e, t)| !e && t == "Pushed"),
    );
    let head = git(q, &bare, &["log", "-1", "--format=%s", "main"]);
    q.eq(
        "the remote has the commit",
        head.as_str(),
        "qa: health asks from git",
    );
    q.shot(cx, "pushed").await;
}

async fn o1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let bare = repo_with_remote(q);
    let other = teammate(q, &bare);
    edit(q, &other, HEALTH, "/health", "/health?v=2");
    git(q, &other, &["commit", "-q", "-am", "teammate: health v2"]);
    git(q, &other, &["push", "-q"]);
    q.open_collection(cx).await;
    if !open_panel(q, cx).await {
        return;
    }
    q.shot(cx, "before").await;
    let n = run_op(q, cx, "git-pull").await;
    q.check(
        format!("Pull reports the request changes ({n:?})"),
        n.as_ref()
            .is_some_and(|(e, t)| !e && t.starts_with("Pulled") && t.contains("request change")),
    );
    let detail = read_panel(q, cx, |p| p.qa_detail()).unwrap_or_default();
    q.check(
        format!("the incoming change is listed per request ({detail:?})"),
        !detail.is_empty(),
    );
    let text = std::fs::read_to_string(q.collection().join(HEALTH)).unwrap_or_default();
    q.contains("the file has the teammate's change", &text, "/health?v=2");
    q.shot(cx, "pulled").await;
    let n = run_op(q, cx, "git-pull").await;
    q.check(
        "a second pull is up to date",
        n.is_some_and(|(_, t)| t.contains("up to date")),
    );
}

async fn o1_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    repo_with_remote(q);
    q.open_collection(cx).await;
    if !open_panel(q, cx).await {
        return;
    }
    let input = read_panel(q, cx, |p| p.qa_branch_input());
    q.fill(cx, input, "feature/qa").await;
    run_op(q, cx, "git-newbranch").await;
    q.wait(cx, "the new branch", 10, |v, cx| {
        v.git_panel
            .as_ref()
            .is_some_and(|p| p.read(cx).qa_snapshot().branch.as_deref() == Some("feature/qa"))
    })
    .await;
    q.shot(cx, "created").await;
    let branches = read_panel(q, cx, |p| p.qa_snapshot().branches).unwrap_or_default();
    let Some(ix) = branches.iter().position(|b| b == "main") else {
        q.fail(format!("main is not listed ({branches:?})"));
        return;
    };
    run_op(q, cx, &format!("gb-{ix}")).await;
    let ok = q
        .wait(cx, "back on main", 10, |v, cx| {
            v.git_panel
                .as_ref()
                .is_some_and(|p| p.read(cx).qa_snapshot().branch.as_deref() == Some("main"))
        })
        .await;
    q.check("clicking main switches back", ok);
    let head = git(q, &q.collection(), &["branch", "--show-current"]);
    q.eq("git agrees", head.as_str(), "main");
    q.shot(cx, "switched").await;
}

async fn o1_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let bare = repo_with_remote(q);
    let other = teammate(q, &bare);
    edit(q, &other, ECHO, "/echo", "/echo?by=teammate");
    git(q, &other, &["commit", "-q", "-am", "teammate: echo"]);
    git(q, &other, &["push", "-q"]);
    // A local commit on another request.
    let root = q.collection();
    edit(q, &root, HEALTH, "/health", "/health?by=me");
    git(q, &root, &["commit", "-q", "-am", "me: health"]);
    q.open_collection(cx).await;
    if !open_panel(q, cx).await {
        return;
    }
    run_op(q, cx, "git-pull").await;
    let diverged = read_panel(q, cx, |p| p.qa_diverged()).unwrap_or(false);
    q.check("pull reports diverged branches", diverged);
    let shown = q.shown(cx, "git-rebase").await && q.shown(cx, "git-merge").await;
    q.check("Rebase and Merge are offered", shown);
    q.shot(cx, "diverged").await;
    let n = run_op(q, cx, "git-rebase").await;
    q.check(
        "Rebase integrates",
        n.is_some_and(|(e, t)| !e && t.starts_with("Integrated")),
    );
    let log = git(q, &root, &["log", "--format=%s", "-3"]);
    q.check(
        format!("my commit sits on top of the teammate's ({log:?})"),
        log.lines().next() == Some("me: health") && log.lines().nth(1) == Some("teammate: echo"),
    );
    q.shot(cx, "rebased").await;
}

async fn o1_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    if !open_panel(q, cx).await {
        return;
    }
    let snap = read_panel(q, cx, |p| p.qa_snapshot()).unwrap_or_default();
    q.check("the panel knows it is not a repository", snap.not_a_repo);
    q.shot(cx, "not-a-repo").await;
    // Only Review changes and Refresh are offered: nothing to commit, pull or push.
    for id in ["git-commit", "git-pull", "git-push", "git-newbranch"] {
        let shown = q.shown(cx, id).await;
        q.check(format!("{id} is not offered outside a repository"), !shown);
    }
    q.click(cx, "git-refresh").await;
    sleep(cx, 500).await;
    let snap = read_panel(q, cx, |p| p.qa_snapshot()).unwrap_or_default();
    q.check("Refresh keeps the not-a-repository state", snap.not_a_repo);
}

// ---- Version control window ----------------------------------------------------------

fn read_vcs<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&VcsView) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| f(v.tools.vcs.read(cx)))
}

async fn o2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    repo_with_remote(q);
    let root = q.collection();
    // An edit made outside the app (an editor, a script).
    edit(q, &root, HEALTH, "method = \"GET\"", "method = \"POST\"");
    q.open_collection(cx).await;
    if !q.palette(cx, "Git: review changes").await {
        return;
    }
    let ok = q
        .wait(cx, "the field-level diff", 10, |v, cx| {
            v.tools
                .vcs
                .read(cx)
                .diff_summary()
                .iter()
                .any(|(p, f)| p.ends_with("01-health.req.toml") && f.iter().any(|x| x == "method"))
        })
        .await;
    q.check("the diff names the changed field (method)", ok);
    q.click(cx, "vcs-file-0").await;
    q.shot(cx, "diff").await;
    q.click(cx, "vcs-stage-0").await;
    let rel = read_vcs(q, cx, |v| v.diff_summary().first().map(|d| d.0.clone()))
        .flatten()
        .unwrap_or_default();
    let r2 = rel.clone();
    q.wait(cx, "the file to be staged", 10, move |v, cx| {
        v.tools.vcs.read(cx).staged_of(&r2).0
    })
    .await;
    q.shot(cx, "staged").await;
    let msg = read_vcs(q, cx, |v| v.qa_commit_msg());
    q.fill(cx, msg, "qa: health is a POST").await;
    q.click(cx, "vcs-commit").await;
    let ok = q
        .wait(cx, "the commit", 10, |v, cx| {
            v.tools
                .vcs
                .read(cx)
                .notice_text()
                .is_some_and(|t| t.starts_with("Committed"))
        })
        .await;
    q.check("the Changes tab commits", ok);
    let head = git(q, &root, &["log", "-1", "--format=%s"]);
    q.eq("git has the commit", head.as_str(), "qa: health is a POST");
    q.shot(cx, "committed").await;
}

async fn o2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    repo_with_remote(q);
    let root = q.collection();
    git(q, &root, &["tag", "v1"]);
    edit(q, &root, HEALTH, "/health", "/health?rev=2");
    git(q, &root, &["commit", "-q", "-am", "rev 2"]);
    q.open_collection(cx).await;
    if !q.palette(cx, "Git: review changes").await {
        return;
    }
    sleep(cx, 500).await;
    q.click(cx, "vcs-src-3").await;
    let (old, new) = match read_vcs(q, cx, |v| v.qa_revs()) {
        Some(r) => r,
        None => return,
    };
    let url_changed = |v: &crate::app::AppView, cx: &gpui::App| {
        v.tools
            .vcs
            .read(cx)
            .diff_summary()
            .iter()
            .any(|(p, f)| p.ends_with("01-health.req.toml") && f.iter().any(|x| x == "url"))
    };
    // Revision expressions are accepted: HEAD~1 against HEAD shows the last commit.
    q.fill(cx, Some(old.clone()), "HEAD~1").await;
    q.fill(cx, Some(new.clone()), "HEAD").await;
    q.click(cx, "vcs-compare").await;
    let ok = q
        .wait(cx, "the diff of HEAD~1 against HEAD", 10, url_changed)
        .await;
    q.check("HEAD~1..HEAD shows the url change", ok);
    q.shot(cx, "expression").await;
    // A range or a leading dash is still refused, with a reason.
    q.fill(cx, Some(old.clone()), "HEAD~1..HEAD").await;
    q.click(cx, "vcs-compare").await;
    let refused = q
        .wait(cx, "a range to be refused", 10, |v, cx| {
            v.tools
                .vcs
                .read(cx)
                .notice_text()
                .is_some_and(|n| n.contains("is a range"))
        })
        .await;
    q.check("a range in one field is refused with a reason", refused);
    q.fill(cx, Some(old.clone()), "--output=x").await;
    q.click(cx, "vcs-compare").await;
    let refused = q
        .wait(cx, "an option-like revision to be refused", 10, |v, cx| {
            v.tools
                .vcs
                .read(cx)
                .notice_text()
                .is_some_and(|n| n.contains("must not start with '-'"))
        })
        .await;
    q.check("a revision starting with - is refused", refused);
    q.shot(cx, "refused").await;
    q.fill(cx, Some(old), "v1").await;
    q.fill(cx, Some(new), "main").await;
    q.click(cx, "vcs-compare").await;
    let ok = q
        .wait(cx, "the diff between revisions", 10, url_changed)
        .await;
    q.check("v1..main shows the url change", ok);
    q.shot(cx, "compare").await;
    // Working / Staged / Unstaged views are reachable.
    for i in 0..3 {
        q.click(cx, &format!("vcs-src-{i}")).await;
    }
    q.shot(cx, "working").await;
}

/// Two branches that change the same field differently: `other` PUT, `main` POST.
fn conflicting(q: &mut Qa) {
    repo_with_remote(q);
    let root = q.collection();
    git(q, &root, &["switch", "-q", "-c", "other"]);
    edit(q, &root, HEALTH, "method = \"GET\"", "method = \"PUT\"");
    git(q, &root, &["commit", "-q", "-am", "put"]);
    git(q, &root, &["switch", "-q", "main"]);
    edit(q, &root, HEALTH, "method = \"GET\"", "method = \"POST\"");
    git(q, &root, &["commit", "-q", "-am", "post"]);
}

/// Open the Merge tab and merge `other` by clicking its button; waits for the conflict.
async fn merge_other(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.open_collection(cx).await;
    if !q.palette(cx, "Git: merge and resolve conflicts").await {
        return false;
    }
    sleep(cx, 500).await;
    q.shot(cx, "merge-tab").await;
    let branches = read_vcs(q, cx, |v| v.qa_branches()).unwrap_or_default();
    q.note(format!("branches: {branches:?}"));
    q.click(cx, "vcs-merge-b-0").await;
    let ok = q
        .wait(cx, "the conflict", 15, |v, cx| {
            v.tools
                .vcs
                .read(cx)
                .conflict_summary()
                .iter()
                .any(|(f, field)| f.ends_with("01-health.req.toml") && field == "method")
        })
        .await;
    q.check("the conflict is on the method field", ok);
    ok
}

async fn o2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    conflicting(q);
    if !merge_other(q, cx).await {
        return;
    }
    q.click(cx, "vcs-cfile-0").await;
    q.shot(cx, "conflict").await;
    // "Use theirs" on the first conflict.
    q.click(cx, "vcs-pick-1").await;
    let ok = q
        .wait(cx, "the conflict to settle", 10, |v, cx| {
            v.tools.vcs.read(cx).conflict_summary().is_empty()
        })
        .await;
    q.check("Use theirs settles it", ok);
    q.shot(cx, "resolved").await;
    q.click(cx, "vcs-continue").await;
    let done = q
        .wait(cx, "the merge commit", 15, |v, cx| {
            !v.tools.vcs.read(cx).merging()
        })
        .await;
    q.check("Continue completes the merge", done);
    let text = std::fs::read_to_string(q.collection().join(HEALTH)).unwrap_or_default();
    q.contains("the file holds their method", &text, "method = \"PUT\"");
    q.contains("the merge keeps the test script", &text, "[scripts.tests]");
    q.contains("the merge keeps the docs", &text, "Is the server up?");
    let parents = git(q, &q.collection(), &["log", "-1", "--format=%P"]);
    q.eq(
        "the merge commit has two parents",
        parents.split_whitespace().count(),
        2,
    );
    q.shot(cx, "merged").await;
}

async fn o2_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    conflicting(q);
    if !merge_other(q, cx).await {
        return;
    }
    // Continue is disabled while a field is open: clicking it does nothing.
    q.click(cx, "vcs-continue").await;
    sleep(cx, 800).await;
    let open = read_vcs(q, cx, |v| v.conflict_summary().len()).unwrap_or(0);
    q.check("Continue with an open conflict does nothing", open == 1);
    let merging = read_vcs(q, cx, |v| v.merging()).unwrap_or(false);
    q.check("the merge is still in progress", merging);
    q.shot(cx, "refused").await;
    q.click(cx, "vcs-abort").await;
    let aborted = q
        .wait(cx, "the abort", 10, |v, cx| !v.tools.vcs.read(cx).merging())
        .await;
    q.check("Abort ends the merge", aborted);
    let text = std::fs::read_to_string(q.collection().join(HEALTH)).unwrap_or_default();
    q.contains("the file is back to ours", &text, "method = \"POST\"");
    q.shot(cx, "aborted").await;
}
