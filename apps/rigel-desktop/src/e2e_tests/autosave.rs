//! Autosave: edited requests are written to their files after a pause, when switching
//! tabs, or never (Settings > Requests); never over a file changed on disk, never for
//! scratch tabs.

use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::model::AutosaveMode;
use crate::panels::protocols::tab::ProtoView;

fn read(c: &Collection, p: &str) -> String {
    std::fs::read_to_string(c.dir.join(p)).unwrap()
}

fn open_tab(view: &Entity<AppView>, cx: &mut VisualTestContext, path: &str) {
    let p = path.to_owned();
    cx.update(|w, a| view.update(a, |v, cx| v.open_request(&p, w, cx)));
    wait_until(cx, "the tab", |c| {
        view.read_with(c, |v, _| {
            v.tabs.iter().any(|t| t.src.as_deref() == Some(path)) && v.active_live().is_some()
        })
    });
}

fn type_url(view: &Entity<AppView>, cx: &mut VisualTestContext, url: &str) {
    let input = view.read_with(cx, |v, _| v.url_input.clone());
    let u = url.to_owned();
    cx.update(|w, a| input.update(a, |s, cx| s.set_value(u, w, cx)));
    cx.run_until_parked();
}

fn set_mode(view: &Entity<AppView>, cx: &mut VisualTestContext, m: AutosaveMode) {
    view.update(cx, |v, _| v.settings.autosave = m);
}

fn elapse(cx: &mut VisualTestContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

fn unsaved(view: &Entity<AppView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |v, _| v.unsaved_count())
}

#[gpui::test]
fn the_default_is_after_a_pause(cx: &mut TestAppContext) {
    assert_eq!(
        crate::model::Settings::default().autosave,
        AutosaveMode::Pause
    );
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    assert_eq!(
        view.read_with(cx, |v, _| v.settings.autosave),
        AutosaveMode::Pause
    );
}

#[gpui::test]
fn an_edit_is_written_after_the_pause_and_not_before(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    assert_eq!(unsaved(&view, cx), 1);
    elapse(cx, 1000);
    assert!(!read(&c, &a).contains("x/edited"), "not before the pause");
    elapse(cx, 1500);
    assert!(read(&c, &a).contains("x/edited"), "{}", read(&c, &a));
    assert_eq!(unsaved(&view, cx), 0);
}

#[gpui::test]
fn rapid_edits_produce_one_write(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/one");
    elapse(cx, 1500);
    type_url(&view, cx, "http://x/two");
    elapse(cx, 1500);
    // The first edit's timer fired, but the second edit restarted the wait.
    assert!(!read(&c, &a).contains("x/one") && !read(&c, &a).contains("x/two"));
    elapse(cx, 1000);
    let t = read(&c, &a);
    assert!(t.contains("x/two") && !t.contains("x/one"), "{t}");
}

#[gpui::test]
fn switching_tabs_saves_in_that_mode(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Switch);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    elapse(cx, 5000);
    assert!(!read(&c, &a).contains("x/edited"), "no timer in this mode");
    open_tab(&view, cx, &b);
    assert!(read(&c, &a).contains("x/edited"), "{}", read(&c, &a));
    assert_eq!(unsaved(&view, cx), 0);
    // Leaving a tab with no edits writes nothing.
    let stamp = |p: &str| {
        std::fs::metadata(c.dir.join(p))
            .unwrap()
            .modified()
            .unwrap()
    };
    let (ta, tb) = (stamp(&a), stamp(&b));
    open_tab(&view, cx, &a);
    open_tab(&view, cx, &b);
    assert_eq!(stamp(&a), ta, "an unedited tab is not rewritten");
    assert_eq!(stamp(&b), tb, "an unedited tab is not rewritten");
}

#[gpui::test]
fn off_never_writes(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Off);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    elapse(cx, 5000);
    open_tab(&view, cx, &b);
    elapse(cx, 5000);
    assert!(!read(&c, &a).contains("x/edited"));
    assert_eq!(unsaved(&view, cx), 1);
}

#[gpui::test]
fn a_file_changed_on_disk_is_not_overwritten(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    // Someone else writes the file before the pause is over.
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/changed\"\n",
    );
    view.update(cx, |v, cx| v.revalidate(cx));
    wait_until(cx, "the conflict", |c| {
        view.read_with(c, |v, _| v.disk.conflict(v.tabs[v.active].id))
    });
    elapse(cx, 5000);
    assert!(read(&c, &a).contains("theirs"), "{}", read(&c, &a));
    assert!(!read(&c, &a).contains("x/mine"));
    assert_eq!(unsaved(&view, cx), 1);
}

#[gpui::test]
fn an_untitled_tab_is_not_written(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    cx.update(|w, a| view.update(a, |v, cx| v.new_scratch(w, cx)));
    cx.run_until_parked();
    type_url(&view, cx, "http://x/scratch");
    elapse(cx, 5000);
    let files = std::fs::read_dir(&c.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
        .count();
    assert_eq!(files, 0);
    assert!(view.read_with(cx, |v, _| v.tabs.iter().all(|t| t.src.is_none())));
}

fn edit_active_ws_url(view: &Entity<AppView>, cx: &mut VisualTestContext, url: &str) {
    let u = url.to_owned();
    cx.update(|w, a| {
        view.update(a, |v, cx| {
            let Some(ProtoView::Realtime(rt)) = v.active_proto().map(|p| p.view.clone()) else {
                panic!("not a realtime tab");
            };
            rt.update(cx, |r, cx| r.set_url(&u, w, cx));
        })
    });
    cx.run_until_parked();
}

fn ws_file(c: &Collection) -> String {
    let p = "ws.req.toml";
    c.file(
        p,
        "name = \"w\"\nkind = \"websocket\"\nmethod = \"GET\"\nurl = \"ws://127.0.0.1:1/a\"\n",
    );
    p.to_owned()
}

fn refresh(view: &Entity<AppView>, cx: &mut VisualTestContext) {
    let id = view.read_with(cx, |v, _| v.tabs[v.active].id);
    view.update(cx, |v, cx| v.proto_refresh(id, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn an_outside_write_without_a_rescan_is_not_overwritten(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    // An agent writes the file; no re-scan runs (there is no file watcher).
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/changed\"\n",
    );
    elapse(cx, 5000);
    let t = read(&c, &a);
    assert!(t.contains("theirs") && !t.contains("x/mine"), "{t}");
    assert!(view.read_with(cx, |v, _| v.disk.conflict(v.tabs[v.active].id)));
    assert_eq!(unsaved(&view, cx), 1);
}

#[gpui::test]
fn save_also_refuses_an_outside_write(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Off);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/x\"\n",
    );
    let r = view.update(cx, |v, cx| {
        let ix = v.active;
        v.save_tab(ix, cx)
    });
    assert!(r.is_err());
    assert!(read(&c, &a).contains("theirs"));
    assert!(view.read_with(cx, |v, _| v.disk.conflict(v.tabs[v.active].id)));
}

#[gpui::test]
fn keep_mine_then_saves_after_the_pause(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/x\"\n",
    );
    elapse(cx, 3000);
    let id = view.read_with(cx, |v, _| v.tabs[v.active].id);
    view.update(cx, |v, cx| v.disk_keep_mine(id, cx));
    elapse(cx, 3000);
    assert!(read(&c, &a).contains("x/mine"), "{}", read(&c, &a));
}

#[gpui::test]
fn a_restored_dirty_proto_draft_is_not_written(cx: &mut TestAppContext) {
    let c = Collection::new();
    let w = ws_file(&c);
    let before = read(&c, &w);
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &w);
    // As a draft restored from the session: dirty without an edit this session.
    view.update(cx, |v, _| {
        let ix = v.active;
        v.tabs[ix].dirty = true;
        if let Some(pr) = v.tabs[ix].live.as_mut().and_then(|l| l.proto.as_mut()) {
            pr.force_dirty = true;
        }
    });
    for _ in 0..4 {
        refresh(&view, cx);
        elapse(cx, 1000);
    }
    elapse(cx, 5000);
    assert_eq!(read(&c, &w), before);
    assert!(view.read_with(cx, |v, _| v.autosave_gen.is_empty()));
    // Leaving it and quitting do not write it either.
    view.update(cx, |v, cx| v.autosave_flush(cx));
    assert_eq!(read(&c, &w), before);
}

#[gpui::test]
fn redraws_do_not_restart_the_timer_but_an_edit_does(cx: &mut TestAppContext) {
    let c = Collection::new();
    let w = ws_file(&c);
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &w);
    for _ in 0..5 {
        refresh(&view, cx);
    }
    assert!(
        view.read_with(cx, |v, _| v.autosave_gen.is_empty()),
        "no timer without an edit"
    );
    edit_active_ws_url(&view, cx, "ws://127.0.0.1:1/edited");
    assert_eq!(view.read_with(cx, |v, _| v.autosave_gen.len()), 1);
    let gen_after_edit = view.read_with(cx, |v, _| v.autosave_gen.values().copied().sum::<u64>());
    for _ in 0..5 {
        refresh(&view, cx);
    }
    assert_eq!(
        view.read_with(cx, |v, _| v.autosave_gen.values().copied().sum::<u64>()),
        gen_after_edit,
        "redraws do not restart the wait"
    );
    elapse(cx, 3000);
    assert!(read(&c, &w).contains("/edited"), "{}", read(&c, &w));
}

#[gpui::test]
fn no_save_while_a_discard_prompt_is_open(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    let before = read(&c, &a);
    type_url(&view, cx, "http://x/edited");
    elapse(cx, 500);
    cx.update(|w, a| {
        view.update(a, |v, cx| {
            let ix = v.active;
            v.close_tab(ix, false, w, cx)
        })
    });
    assert!(view.read_with(cx, |v, _| v.confirm.is_some()));
    elapse(cx, 5000);
    assert_eq!(
        read(&c, &a),
        before,
        "the timer must not save under the prompt"
    );
    // "Don't save" closes the tab and leaves the file as it was.
    cx.update(|w, a| view.update(a, |v, cx| v.confirm_accept(w, cx)));
    elapse(cx, 5000);
    assert_eq!(read(&c, &a), before);
    assert!(view.read_with(cx, |v, _| v.tabs.is_empty()));
}

#[gpui::test]
fn cancelling_the_prompt_resumes_autosave(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    cx.update(|w, a| {
        view.update(a, |v, cx| {
            let ix = v.active;
            v.close_tab(ix, false, w, cx)
        })
    });
    elapse(cx, 3000);
    assert!(!read(&c, &a).contains("x/edited"));
    view.update(cx, |v, cx| {
        v.confirm = None;
        v.autosave_resume(cx);
    });
    elapse(cx, 3000);
    assert!(read(&c, &a).contains("x/edited"), "{}", read(&c, &a));
}

#[gpui::test]
fn quitting_inside_the_pause_saves_instead_of_asking(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    // (The test window is ephemeral and never prompts; what matters is that the edit is
    // on disk and no longer counts as unsaved before the prompt would be decided.)
    view.update(cx, |v, cx| v.should_close(cx));
    assert!(read(&c, &a).contains("x/edited"));
    assert_eq!(unsaved(&view, cx), 0, "nothing left to ask about");
}

#[gpui::test]
fn quitting_with_a_conflict_still_asks(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/x\"\n",
    );
    view.update(cx, |v, cx| v.should_close(cx));
    assert!(read(&c, &a).contains("theirs"));
    assert_eq!(unsaved(&view, cx), 1, "still unsaved, so the prompt asks");
}

#[gpui::test]
fn quit_in_switch_mode_saves_edited_tabs(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Switch);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    view.update(cx, |v, cx| v.should_close(cx));
    assert!(read(&c, &a).contains("x/edited"));
}

#[gpui::test]
fn changing_the_mode_cancels_the_running_timer(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    set_mode(&view, cx, AutosaveMode::Off);
    elapse(cx, 5000);
    assert!(!read(&c, &a).contains("x/edited"));
    assert_eq!(unsaved(&view, cx), 1);
}

#[gpui::test]
fn closing_a_tab_in_switch_mode_does_not_save_another_tab(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let d = c.request("d", "GET", "/d", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Off);
    open_tab(&view, cx, &a);
    open_tab(&view, cx, &b);
    open_tab(&view, cx, &d);
    type_url(&view, cx, "http://x/edited");
    open_tab(&view, cx, &b);
    set_mode(&view, cx, AutosaveMode::Switch);
    let before = read(&c, &d);
    // Tab `b` stays active; closing `a` shifts the tabs.
    cx.update(|w, ap| view.update(ap, |v, cx| v.close_tab(0, false, w, cx)));
    elapse(cx, 100);
    assert_eq!(read(&c, &d), before, "an unrelated tab was written");
    assert_eq!(unsaved(&view, cx), 1);
}

#[gpui::test]
fn a_restored_draft_is_not_written_on_deactivation(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    set_mode(&view, cx, AutosaveMode::Switch);
    open_tab(&view, cx, &a);
    let before = read(&c, &a);
    // Dirty with no edit this session, as a draft restored from the session.
    view.update(cx, |v, _| {
        let ix = v.active;
        v.tabs[ix].dirty = true;
    });
    view.update(cx, |v, cx| v.autosave_on_deactivate(cx));
    assert_eq!(read(&c, &a), before);
}

#[gpui::test]
fn state_is_pruned_on_close(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/edited");
    elapse(cx, 3000);
    type_url(&view, cx, "http://x/again");
    cx.update(|w, ap| view.update(ap, |v, cx| v.close_tab(0, true, w, cx)));
    view.read_with(cx, |v, _| {
        assert!(v.autosave_gen.is_empty());
        assert!(v.autosave_failed.is_empty());
        assert!(v.autosave_edited.is_empty());
    });
}

#[cfg(unix)]
#[gpui::test]
fn the_failure_message_shows_once_and_a_manual_save_resets_it(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    let lock = |mode| {
        std::fs::set_permissions(&c.dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    lock(0o555);
    type_url(&view, cx, "http://x/one");
    elapse(cx, 3000);
    let id = view.read_with(cx, |v, _| v.tabs[v.active].id);
    let (toast, failed) = view.read_with(cx, |v, _| {
        (v.toast.clone(), v.autosave_failed.contains(&id))
    });
    if !failed {
        // Running as a user who ignores permissions (root): nothing to test.
        lock(0o755);
        return;
    }
    assert!(toast.unwrap_or_default().starts_with("Save failed"));
    view.update(cx, |v, _| v.toast = None);
    type_url(&view, cx, "http://x/two");
    elapse(cx, 3000);
    assert!(
        view.read_with(cx, |v, _| v.toast.is_none()),
        "the message shows once"
    );
    // A working Save clears the flag.
    lock(0o755);
    let r = view.update(cx, |v, cx| {
        let ix = v.active;
        v.save_tab(ix, cx)
    });
    assert!(r.is_ok(), "{r:?}");
    assert!(view.read_with(cx, |v, _| !v.autosave_failed.contains(&id)));
}

fn no_conflict(view: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |v, _| !v.disk.conflict(v.tabs[v.active].id))
}

#[gpui::test]
fn save_as_then_edit_autosaves_without_a_false_conflict(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    cx.update(|w, a| view.update(a, |v, cx| v.new_scratch(w, cx)));
    cx.run_until_parked();
    type_url(&view, cx, "http://x/first");
    view.update(cx, |v, cx| v.save_as("Fresh", cx));
    cx.run_until_parked();
    let src = view
        .read_with(cx, |v, _| v.tabs[v.active].src.clone())
        .expect("saved to a file");
    type_url(&view, cx, "http://x/second");
    elapse(cx, 3000);
    assert!(read(&c, &src).contains("x/second"), "{}", read(&c, &src));
    assert!(no_conflict(&view, cx));
    type_url(&view, cx, "http://x/third");
    let r = view.update(cx, |v, cx| {
        let ix = v.active;
        v.save_tab(ix, cx)
    });
    assert!(r.is_ok(), "{r:?}");
}

#[gpui::test]
fn reopening_a_file_changed_while_closed_is_not_a_conflict(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    cx.update(|w, ap| view.update(ap, |v, cx| v.close_tab(0, true, w, cx)));
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://later/x\"\n",
    );
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    elapse(cx, 3000);
    assert!(read(&c, &a).contains("x/mine"), "{}", read(&c, &a));
    assert!(no_conflict(&view, cx));
}

#[gpui::test]
fn a_reorder_of_a_sibling_does_not_conflict_the_edited_tab(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let d = c.request("d", "GET", "/d", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    // Dropping d before a rewrites the `seq` of the siblings, a's file included.
    view.update(cx, |v, cx| v.drop_for_test(&d, &a, cx));
    cx.run_until_parked();
    let _ = &b;
    elapse(cx, 3000);
    assert!(read(&c, &a).contains("x/mine"), "{}", read(&c, &a));
    assert!(no_conflict(&view, cx));
}

#[gpui::test]
fn dont_save_on_one_tab_lets_another_autosave(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/a-edit");
    open_tab(&view, cx, &b);
    type_url(&view, cx, "http://x/b-edit");
    open_tab(&view, cx, &a);
    let (a_before, b_before) = (read(&c, &a), read(&c, &b));
    cx.update(|w, ap| {
        view.update(ap, |v, cx| {
            let ix = v.active;
            v.close_tab(ix, false, w, cx)
        })
    });
    assert!(view.read_with(cx, |v, _| v.confirm.is_some()));
    // Well past the pause with the prompt open: nothing is written.
    elapse(cx, 2500);
    assert_eq!(read(&c, &b), b_before, "not while the prompt is open");
    assert_eq!(read(&c, &a), a_before);
    cx.update(|w, ap| view.update(ap, |v, cx| v.confirm_accept(w, cx)));
    elapse(cx, 5000);
    assert_eq!(read(&c, &a), a_before, "Don't save leaves it as it was");
    assert!(read(&c, &b).contains("x/b-edit"), "{}", read(&c, &b));
}

#[gpui::test]
fn a_tab_moved_to_another_folder_keeps_its_baseline(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    type_url(&view, cx, "http://x/mine");
    // The tab's file moves to another top-level folder (the same bytes), as
    // `move_across` does: the tab follows and the remembered version moves with it.
    let other = tempfile::tempdir().unwrap().keep();
    let root = view.read_with(cx, |v, _| v.ws.as_ref().unwrap().root.clone());
    std::fs::rename(root.join(&a), other.join(&a)).unwrap();
    view.update(cx, |v, _| {
        v.disk.move_seen(&root.join(&a), other.join(&a));
        v.tabs[0].folder = Some(other.clone());
    });
    elapse(cx, 3000);
    let t = std::fs::read_to_string(other.join(&a)).unwrap();
    assert!(t.contains("x/mine"), "{t}");
    assert!(no_conflict(&view, cx));
}

#[gpui::test]
fn the_real_move_across_keeps_the_tab_and_its_baseline(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    // The tab belongs to another top-level folder (the file moved there, same bytes).
    let other_dir = tempfile::tempdir().unwrap();
    let other = other_dir.path().to_path_buf();
    let root = view.read_with(cx, |v, _| v.ws.as_ref().unwrap().root.clone());
    std::fs::rename(root.join(&a), other.join(&a)).unwrap();
    view.update(cx, |v, _| {
        v.disk.move_seen(&root.join(&a), other.join(&a));
        v.tabs[0].folder = Some(other.clone());
    });
    type_url(&view, cx, "http://x/moved");
    // Move it back into the current folder with the app's own code.
    view.update(cx, |v, cx| v.move_across(&other, &a, "", cx));
    let (src, folder, seen_new, seen_old) = view.read_with(cx, |v, _| {
        (
            v.tabs[0].src.clone(),
            v.tabs[0].folder.clone(),
            v.disk.seen_hash(&root.join(&a)).is_some(),
            v.disk.seen_hash(&other.join(&a)).is_some(),
        )
    });
    assert_eq!(src.as_deref(), Some(a.as_str()));
    assert_eq!(folder.as_deref(), Some(root.as_path()));
    assert!(seen_new && !seen_old, "the baseline moved with the file");
    elapse(cx, 3000);
    assert!(read(&c, &a).contains("x/moved"), "{}", read(&c, &a));
    assert!(no_conflict(&view, cx));
}

#[gpui::test]
fn save_as_stops_tracking_the_old_file(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    let root = view.read_with(cx, |v, _| v.ws.as_ref().unwrap().root.clone());
    assert!(view.read_with(cx, |v, _| v.disk.seen_hash(&root.join(&a)).is_some()));
    view.update(cx, |v, cx| v.save_as("copy", cx));
    let (old, new_src) = view.read_with(cx, |v, _| {
        (
            v.disk.seen_hash(&root.join(&a)).is_some(),
            v.tabs[0].src.clone(),
        )
    });
    let new_src = new_src.expect("the tab is on the new file");
    assert_ne!(new_src, a);
    assert!(!old, "the old path is no longer tracked");
    assert!(view.read_with(cx, |v, _| v.disk.seen_hash(&root.join(&new_src)).is_some()));
}

#[gpui::test]
fn every_proto_kind_opens_without_being_rewritten(cx: &mut TestAppContext) {
    let c = Collection::new();
    let kinds = [
        "websocket",
        "socketio",
        "sse",
        "graphql-ws",
        "grpc",
        "kafka",
        "message",
        "db",
    ];
    let mut files = Vec::new();
    for k in kinds {
        let rel = format!("{k}.req.toml");
        c.file(&rel, format!("name = \"{k}\"\nkind = \"{k}\"\n"));
        files.push(rel);
    }
    let (view, cx) = open_app(cx, &c.dir);
    for f in &files {
        let before = read(&c, f);
        open_tab(&view, cx, f);
        for _ in 0..3 {
            refresh(&view, cx);
            elapse(cx, 1000);
        }
        elapse(cx, 3000);
        assert_eq!(read(&c, f), before, "{f} was rewritten without an edit");
    }
    assert_eq!(unsaved(&view, cx), 0);
}

#[gpui::test]
fn a_draft_restored_after_the_file_changed_while_closed_conflicts(cx: &mut TestAppContext) {
    use rigel_workspace::{SessionState, TabState};
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &a);
    let (root, baseline) = view.read_with(cx, |v, _| {
        let root = v.ws.as_ref().unwrap().root.clone();
        let h = v.disk.seen_hash(&root.join(&a));
        (root, h)
    });
    let baseline = baseline.expect("a baseline for the open tab");
    cx.update(|w, ap| view.update(ap, |v, cx| v.close_tab(0, true, w, cx)));
    let mut draft = rigel_workspace::load_request(&root.join(&a)).unwrap();
    draft.url = "http://x/draft".into();
    // While the app was closed, git rewrote the file.
    c.file(
        &a,
        "name = \"a\"\nmethod = \"GET\"\nurl = \"http://theirs/pulled\"\n",
    );
    let state = SessionState {
        version: rigel_workspace::SESSION_VERSION,
        collections: vec![root.clone()],
        tabs: vec![TabState {
            request_path: Some(a.clone()),
            collection: 0,
            draft: Some(draft),
            file_hash: Some(baseline),
            scroll: (0.0, 0.0),
            response: None,
        }],
        active: Some(0),
    };
    cx.update(|w, ap| view.update(ap, |v, cx| v.restore_session(state, w, cx)));
    cx.run_until_parked();
    type_url(&view, cx, "http://x/edited-after-restore");
    elapse(cx, 5000);
    let t = read(&c, &a);
    assert!(
        t.contains("theirs/pulled") && !t.contains("edited-after-restore"),
        "{t}"
    );
    assert!(view.read_with(cx, |v, _| v.disk.conflict(v.tabs[v.active].id)));
}

#[gpui::test]
fn save_as_of_a_proto_tab_writes_the_view_and_marks_it_saved(cx: &mut TestAppContext) {
    let c = Collection::new();
    let w = ws_file(&c);
    let (view, cx) = open_app(cx, &c.dir);
    open_tab(&view, cx, &w);
    edit_active_ws_url(&view, cx, "ws://127.0.0.1:1/via-save-as");
    view.update(cx, |v, cx| v.save_as("copy", cx));
    cx.run_until_parked();
    let src = view
        .read_with(cx, |v, _| v.tabs[v.active].src.clone())
        .unwrap();
    assert!(read(&c, &src).contains("via-save-as"), "{}", read(&c, &src));
    assert_eq!(unsaved(&view, cx), 0);
    // Marked saved: a redraw does not make it dirty again.
    refresh(&view, cx);
    assert_eq!(unsaved(&view, cx), 0);
}
