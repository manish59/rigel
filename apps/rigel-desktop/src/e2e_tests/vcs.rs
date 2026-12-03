//! Version control window: semantic diff, staging and merge conflict resolution
//! against real temp git repos. Pairs of `_passes` / `_fails_correctly`.

use std::path::Path;
use std::process::Command;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_vcs::Resolution;

use super::{Collection, open_app, wait_until};
use crate::panels::host::Tool;
use crate::panels::vcs::{Tab, VcsView};

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "git {args:?} failed");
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
