//! Autosave: edited requests are written to their files after a pause, when switching
//! tabs, or never (Settings > Requests); never over a file changed on disk, never for
//! scratch tabs.

use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::model::AutosaveMode;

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
