//! Version control window: semantic diff, staging and merge conflict resolution
//! against real temp git repos. Pairs of `_passes` / `_fails_correctly`.

use std::path::Path;
use std::process::Command;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_vcs::Resolution;

use super::{Collection, open_app, wait_until};
use crate::panels::host::Tool;
use crate::panels::vcs::{Tab, VcsView};

/// Run git in `dir` without the user's global or system config (as on a CI runner).
/// `init` also writes a repo-local identity: the app's own commits and merges need it.
fn git(dir: &Path, args: &[&str]) {
    let run = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(run(args), "git {args:?} failed");
    if args.first() == Some(&"init") {
        assert!(run(&["config", "user.name", "t"]));
        assert!(run(&["config", "user.email", "t@t"]));
    }
}

fn repo_with_request() -> (Collection, String) {
    let mut c = Collection::new();
    let rel = c.request("List users", "GET", "/users", "", "");
    git(&c.dir, &["init", "-q", "-b", "main"]);
    git(&c.dir, &["add", "."]);
    git(&c.dir, &["commit", "-q", "-m", "init"]);
    (c, rel)
}

fn open_vcs<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    tab: Tab,
) -> (Entity<VcsView>, &'a mut VisualTestContext) {
    let (app, vcx) = open_app(cx, dir);
    vcx.update(|_, a| app.update(a, |v, cx| v.open_vcs(tab, None, cx)));
    let vcs = app.read_with(vcx, |v, _| v.tools.vcs.clone());
    assert_eq!(app.read_with(vcx, |v, _| v.tools.open), Some(Tool::Vcs));
    (vcs, vcx)
}

#[gpui::test]
async fn changes_show_fields_and_stage_passes(cx: &mut TestAppContext) {
    let (c, rel) = repo_with_request();
    let text = std::fs::read_to_string(c.dir.join(&rel)).unwrap();
    std::fs::write(c.dir.join(&rel), text.replace("GET", "POST")).unwrap();
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Changes);
    wait_until(vcx, "the semantic diff", |c| {
        vcs.read_with(c, |v, _| {
            v.diff_summary().iter().any(|(_, f)| f == &["method"])
        })
    });
    vcx.update(|_, a| vcs.update(a, |v, cx| v.t_stage(vec![rel.clone()], true, cx)));
    wait_until(vcx, "the file to be staged", |c| {
        vcs.read_with(c, |v, _| v.staged_of(&rel) == (true, false))
    });
}

#[gpui::test]
async fn changes_outside_a_repo_show_nothing_fails_correctly(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request("List users", "GET", "/users", "", "");
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Changes);
    for _ in 0..20 {
        vcx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(vcs.read_with(vcx, |v, _| v.diff_summary().is_empty()));
}

fn conflicting_branches() -> (Collection, String) {
    let (c, rel) = repo_with_request();
    let text = std::fs::read_to_string(c.dir.join(&rel)).unwrap();
    git(&c.dir, &["switch", "-q", "-c", "other"]);
    std::fs::write(c.dir.join(&rel), text.replace("GET", "PUT")).unwrap();
    git(&c.dir, &["commit", "-q", "-am", "put"]);
    git(&c.dir, &["switch", "-q", "main"]);
    std::fs::write(c.dir.join(&rel), text.replace("GET", "POST")).unwrap();
    git(&c.dir, &["commit", "-q", "-am", "post"]);
    (c, rel)
}

#[gpui::test]
async fn merge_conflict_is_resolved_per_field_passes(cx: &mut TestAppContext) {
    let (c, rel) = conflicting_branches();
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Merge);
    vcx.update(|_, a| vcs.update(a, |v, cx| v.t_merge("other", cx)));
    wait_until(vcx, "the conflict", |c| {
        vcs.read_with(c, |v, _| {
            v.conflict_summary() == [(rel.clone(), "method".to_owned())]
        })
    });
    vcx.update(|_, a| {
        vcs.update(a, |v, cx| {
            v.t_resolve(&rel, "method", Resolution::Theirs, cx)
        })
    });
    wait_until(vcx, "the conflict to settle", |c| {
        vcs.read_with(c, |v, _| v.conflict_summary().is_empty())
    });
    vcx.update(|_, a| vcs.update(a, |v, cx| v.t_continue(cx)));
    wait_until(vcx, "the merge commit", |c| {
        vcs.read_with(c, |v, _| !v.merging())
    });
    assert!(
        std::fs::read_to_string(c.dir.join(&rel))
            .unwrap()
            .contains("PUT")
    );
}

#[gpui::test]
async fn continue_with_open_conflicts_fails_correctly(cx: &mut TestAppContext) {
    let (c, rel) = conflicting_branches();
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Merge);
    vcx.update(|_, a| vcs.update(a, |v, cx| v.t_merge("other", cx)));
    wait_until(vcx, "the conflict", |c| {
        vcs.read_with(c, |v, _| !v.conflict_summary().is_empty())
    });
    vcx.update(|_, a| vcs.update(a, |v, cx| v.t_continue(cx)));
    wait_until(vcx, "the refusal", |c| {
        vcs.read_with(c, |v, _| {
            v.notice_text().is_some_and(|t| t.contains("unresolved"))
        })
    });
    assert!(vcs.read_with(vcx, |v, _| v.merging()));
    assert!(
        std::fs::read_to_string(c.dir.join(&rel))
            .unwrap()
            .contains("POST")
    );
}

fn local_config(dir: &Path, key: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "--local", key])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[gpui::test]
async fn unknown_identity_prompts_saves_and_retries_passes(cx: &mut TestAppContext) {
    let (c, rel) = repo_with_request();
    let text = std::fs::read_to_string(c.dir.join(&rel)).unwrap();
    std::fs::write(c.dir.join(&rel), text.replace("GET", "POST")).unwrap();
    git(&c.dir, &["add", "."]);
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Changes);
    wait_until(vcx, "the diff", |c| {
        vcs.read_with(c, |v, _| !v.diff_summary().is_empty())
    });
    vcx.update(|_, a| vcs.update(a, |v, _| v.t_identity_unknown_on_commit("Use POST")));
    assert!(vcs.read_with(vcx, |v, _| v.identity_prompt()));
    // The raw git error never reaches the notice bar.
    assert_eq!(
        vcs.read_with(vcx, |v, _| v.notice_text().map(str::to_owned)),
        None
    );
    vcx.update(|w, a| {
        vcs.update(a, |v, cx| {
            v.t_save_identity("Ann", "ann@example.com", w, cx)
        })
    });
    wait_until(vcx, "the retried commit", |c| {
        vcs.read_with(c, |v, _| {
            v.notice_text().is_some_and(|t| t.starts_with("Committed"))
        })
    });
    assert!(!vcs.read_with(vcx, |v, _| v.identity_prompt()));
    assert_eq!(local_config(&c.dir, "user.name"), "Ann");
    assert_eq!(local_config(&c.dir, "user.email"), "ann@example.com");
}

#[gpui::test]
async fn unknown_identity_with_a_bad_email_fails_correctly(cx: &mut TestAppContext) {
    let (c, rel) = repo_with_request();
    let text = std::fs::read_to_string(c.dir.join(&rel)).unwrap();
    std::fs::write(c.dir.join(&rel), text.replace("GET", "POST")).unwrap();
    git(&c.dir, &["add", "."]);
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Changes);
    wait_until(vcx, "the diff", |c| {
        vcs.read_with(c, |v, _| !v.diff_summary().is_empty())
    });
    vcx.update(|_, a| vcs.update(a, |v, _| v.t_identity_unknown_on_commit("Use POST")));
    vcx.update(|w, a| vcs.update(a, |v, cx| v.t_save_identity("Ann", "not-an-email", w, cx)));
    wait_until(vcx, "the refusal", |c| {
        vcs.read_with(c, |v, _| {
            v.notice_text().is_some_and(|t| t.contains("email"))
        })
    });
    // The prompt stays so the user can fix the address; nothing was written or committed.
    assert!(vcs.read_with(vcx, |v, _| v.identity_prompt()));
    assert_eq!(local_config(&c.dir, "user.name"), "t");
}

/// Compare takes revision expressions (`HEAD~1`) typed into its fields, and still refuses a
/// range or an option-like value (QA O2.2).
#[gpui::test]
async fn compare_accepts_revision_expressions_passes(cx: &mut TestAppContext) {
    let (c, rel) = repo_with_request();
    let text = std::fs::read_to_string(c.dir.join(&rel)).unwrap();
    std::fs::write(c.dir.join(&rel), text.replace("/users", "/users?page=2")).unwrap();
    git(&c.dir, &["commit", "-q", "-am", "page 2"]);
    let (vcs, vcx) = open_vcs(cx, &c.dir, Tab::Changes);
    super::qa_ui::click(vcx, "vcs-src-3");
    let (old, new) = vcs.read_with(vcx, |v, _| v.qa_revs());
    let set = |vcx: &mut VisualTestContext, old_v: &str, new_v: &str| {
        let (old_v, new_v) = (old_v.to_owned(), new_v.to_owned());
        vcx.update(|w, a| {
            old.update(a, |s, cx| s.set_value(old_v, w, cx));
            new.update(a, |s, cx| s.set_value(new_v, w, cx));
        });
    };
    set(vcx, "HEAD~1", "HEAD");
    super::qa_ui::click(vcx, "vcs-compare");
    wait_until(vcx, "the diff of HEAD~1 against HEAD", |c| {
        vcs.read_with(c, |v, _| {
            v.diff_summary().iter().any(|(_, f)| f == &["url"])
        })
    });
    set(vcx, "HEAD~1..HEAD", "HEAD");
    super::qa_ui::click(vcx, "vcs-compare");
    wait_until(vcx, "the range to be refused", |c| {
        vcs.read_with(c, |v, _| {
            v.notice_text().is_some_and(|t| t.contains("is a range"))
        })
    });
    set(vcx, "--output=x", "HEAD");
    super::qa_ui::click(vcx, "vcs-compare");
    wait_until(vcx, "the option-like value to be refused", |c| {
        vcs.read_with(c, |v, _| {
            v.notice_text()
                .is_some_and(|t| t.contains("must not start with '-'"))
        })
    });
    assert!(!c.dir.join("x").exists());
}
