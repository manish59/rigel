//! Saving with the keyboard and the Save as dialog, driven by keystrokes and clicks at the
//! drawn controls (QA suite B2).

use gpui::TestAppContext;

use super::{Collection, open_app, wait_until};
use crate::app::Confirm;

/// After "Save as" is confirmed with the mouse, the shortcuts keep working: a second ⌘⇧S
/// opens the dialog again (QA B2.2 found the keyboard dead until something was clicked).
#[gpui::test]
fn shortcuts_work_after_save_as(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(
        "a.req.toml",
        "name = \"A\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/a\"\n",
    );
    let (view, cx) = open_app(cx, &c.dir);
    cx.update(|w, a| view.update(a, |v, cx| v.open_request("a.req.toml", w, cx)));
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.run_until_parked();

    let is_save_as = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |v, _| matches!(v.confirm, Some(Confirm::SaveAs { .. })))
    };
    cx.simulate_keystrokes("secondary-shift-s");
    wait_until(cx, "the Save as dialog", |c| is_save_as(c));
    let input = view
        .read_with(cx, |v, _| match &v.confirm {
            Some(Confirm::SaveAs { input, .. }) => Some(input.clone()),
            _ => None,
        })
        .unwrap();
    cx.update(|w, a| input.update(a, |s, cx| s.set_value("copies/A copy", w, cx)));
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let ok = cx.debug_bounds("confirm-ok").expect("Save button drawn");
    cx.simulate_click(ok.center(), gpui::Modifiers::none());
    wait_until(cx, "the tab to follow the copy", |cx| {
        view.read_with(cx, |v, _| {
            v.tabs[v.active]
                .src
                .as_deref()
                .is_some_and(|s| s.starts_with("copies/"))
        })
    });
    assert!(!is_save_as(cx), "the dialog closed");

    cx.simulate_keystrokes("secondary-shift-s");
    wait_until(cx, "the Save as dialog again", |c| is_save_as(c));
}
