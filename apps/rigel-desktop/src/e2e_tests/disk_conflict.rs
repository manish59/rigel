//! A request file changes on disk (an agent, an editor, `git pull`) while its tab is open.
//! The app re-scans when its window is activated again; edits must never be overwritten
//! silently, in either direction.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;

const FILE: &str = "a.req.toml";

fn on_disk(url: &str) -> String {
    format!("name = \"A\"\nmethod = \"GET\"\nurl = \"{url}\"\n")
}

fn url(view: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |v, cx| {
        v.active_live()
            .map(|l| l.draft.read(cx).request.url.clone())
            .unwrap_or_default()
    })
}

/// Open the tab and type an unsaved edit into it.
fn open_and_edit(view: &Entity<AppView>, cx: &mut VisualTestContext) {
    cx.update(|w, a| view.update(a, |v, cx| v.open_request(FILE, w, cx)));
    wait_until(cx, "the request tab", |c| {
        view.read_with(c, |v, _| v.active_live().is_some())
    });
    view.update(cx, |v, cx| {
        let draft = v.active_live().map(|l| l.draft.clone()).unwrap();
        draft.update(cx, |d, _| {
            d.request.url = "http://mine/edited".into();
            d.dirty = true;
        });
        let ix = v.active;
        v.tabs[ix].dirty = true;
    });
}

/// Someone else writes the file; the window becomes active again.
fn external_write(view: &Entity<AppView>, cx: &mut VisualTestContext, c: &Collection) {
    c.file(FILE, on_disk("http://theirs/changed"));
    view.update(cx, |v, cx| v.revalidate(cx));
    wait_until(cx, "the conflict banner", |c| {
        redraw(c);
        c.debug_bounds("disk-reload").is_some()
    });
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let b = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} drawn"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn dirty_tab_and_outside_change_asks_reload_or_keep_mine(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(FILE, on_disk("http://127.0.0.1:9/a"));
    let (view, cx) = open_app(cx, &c.dir);
    open_and_edit(&view, cx);
    external_write(&view, cx, &c);

    // Both versions are kept: the tab still has the edit, the file has their change.
    assert_eq!(url(&view, cx), "http://mine/edited");
    assert!(
        std::fs::read_to_string(c.dir.join(FILE))
            .unwrap()
            .contains("theirs")
    );
    assert!(view.read_with(cx, |v, _| v.disk.conflict(v.tabs[v.active].id)));
    // Saving is refused until a choice is made.
    let blocked = view.read_with(cx, |v, _| v.disk_blocks_save(v.active));
    assert!(blocked.is_some_and(|m| m.contains("changed on disk")));
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.simulate_keystrokes("secondary-s");
    cx.run_until_parked();
    assert!(
        std::fs::read_to_string(c.dir.join(FILE))
            .unwrap()
            .contains("theirs"),
        "the save did not overwrite their change"
    );

    // Reload: the tab shows the file on disk, and the edit is gone on purpose.
    click(cx, "disk-reload");
    wait_until(cx, "the reloaded tab", |c| {
        url(&view, c) == "http://theirs/changed"
    });
    assert!(view.read_with(cx, |v, _| !v.tabs[v.active].dirty));
    // (gpui keeps debug bounds of elements no longer drawn: check the state.)
    assert!(view.read_with(cx, |v, _| !v.disk.conflict(v.tabs[v.active].id)));
}

#[gpui::test]
fn keep_mine_then_save_overwrites_deliberately(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(FILE, on_disk("http://127.0.0.1:9/a"));
    let (view, cx) = open_app(cx, &c.dir);
    open_and_edit(&view, cx);
    external_write(&view, cx, &c);

    click(cx, "disk-keep");
    assert_eq!(url(&view, cx), "http://mine/edited");
    assert!(view.read_with(cx, |v, _| v.disk_blocks_save(v.active).is_none()));
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.simulate_keystrokes("secondary-s");
    wait_until(cx, "the save", |_| {
        std::fs::read_to_string(c.dir.join(FILE))
            .unwrap()
            .contains("mine/edited")
    });
}

#[gpui::test]
fn clean_tab_follows_the_file_on_disk(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(FILE, on_disk("http://127.0.0.1:9/a"));
    let (view, cx) = open_app(cx, &c.dir);
    cx.update(|w, a| view.update(a, |v, cx| v.open_request(FILE, w, cx)));
    wait_until(cx, "the request tab", |c| {
        view.read_with(c, |v, _| v.active_live().is_some())
    });
    c.file(FILE, on_disk("http://theirs/changed"));
    view.update(cx, |v, cx| v.revalidate(cx));
    wait_until(cx, "the reloaded tab", |c| {
        redraw(c);
        url(&view, c) == "http://theirs/changed"
    });
    assert!(
        view.read_with(cx, |v, _| !v.disk.conflict(v.tabs[v.active].id)),
        "no question asked"
    );
}
