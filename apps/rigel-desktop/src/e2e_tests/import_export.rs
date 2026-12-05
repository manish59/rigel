//! Import and export dialogs driven with clicks at the drawn controls and keystrokes
//! (QA suite M).

use gpui::TestAppContext;

use super::{Collection, open_app, wait_until};
use crate::panels::host::Tool;

const POSTMAN: &str = r#"{"info":{"name":"Round","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
  "item":[{"name":"Ping","request":{"method":"GET","url":"https://x.test/ping"}}]}"#;

/// After the Import button is clicked and the new collection opens, the shortcuts work
/// without a click first (QA M1.17 found ⇧⌘I dead: focus stayed on the closed dialog).
#[gpui::test]
fn shortcuts_work_after_an_import(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request("A", "GET", "/a", "", "");
    let file = c.file("in/round.postman_collection.json", POSTMAN);
    let out = tempfile::tempdir().unwrap();
    let (view, vcx) = open_app(cx, &c.dir);
    vcx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    vcx.simulate_keystrokes("cmd-shift-i");
    wait_until(vcx, "the import dialog", |c| {
        view.read_with(c, |v, _| v.tools.qa_import().is_some())
    });
    let imp = view.read_with(vcx, |v, _| v.tools.qa_import().unwrap());
    let target = out.path().to_path_buf();
    imp.update(vcx, |i, cx| {
        i.qa_set_target(target, cx);
        i.qa_pick(file, cx);
    });
    wait_until(vcx, "the preview", |c| {
        imp.read_with(c, |i, _| i.qa_plan().is_some())
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let go = vcx.debug_bounds("imp-go").expect("Import button drawn");
    vcx.simulate_click(go.center(), gpui::Modifiers::none());
    let want = out.path().canonicalize().unwrap();
    wait_until(vcx, "the imported collection", |c| {
        view.read_with(c, |v, _| {
            v.tools.qa_import().is_none()
                && v.ws
                    .as_ref()
                    .is_some_and(|w| w.root.canonicalize().is_ok_and(|r| r.starts_with(&want)))
        })
    });
    vcx.simulate_keystrokes("cmd-shift-i");
    wait_until(vcx, "the import dialog again (keyboard alive)", |c| {
        view.read_with(c, |v, _| v.tools.open == Some(Tool::Import))
    });
}

/// With many export warnings shown, Close and Save stay inside the window (QA M2.1 found
/// them pushed below the window edge after a Bruno export).
#[gpui::test]
fn export_buttons_stay_in_view_with_warnings(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    // Bruno cannot express custom methods or JWT auth: one warning per request.
    for i in 0..12 {
        c.request(&format!("R{i}"), "PURGE", &format!("/r{i}"), "", "");
    }
    let out = tempfile::tempdir().unwrap();
    let (view, vcx) = open_app(cx, &c.dir);
    // The QA window size (a smaller laptop screen than the test default).
    vcx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    vcx.update(|w, a| view.update(a, |v, cx| v.toggle_tool(Tool::Export, w, cx)));
    wait_until(vcx, "the export dialog", |c| {
        view.read_with(c, |v, _| v.tools.qa_export().is_some())
    });
    let exp = view.read_with(vcx, |v, _| v.tools.qa_export().unwrap());
    let parent = out.path().to_path_buf();
    exp.update(vcx, |e, cx| {
        e.set_format(crate::panels::export::logic::Format::Bruno, cx);
        e.qa_save_to(parent, cx);
    });
    wait_until(vcx, "the saved note", |c| {
        exp.read_with(c, |e, _| e.qa_note().is_some())
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let viewport = vcx.update(|w, _| w.viewport_size());
    for id in ["exp-close", "exp-save"] {
        let b = vcx.debug_bounds(id).expect("button drawn");
        assert!(
            b.bottom() <= viewport.height && b.top() >= gpui::px(0.),
            "{id} at {b:?} is outside the window ({viewport:?})"
        );
    }
    let close = vcx.debug_bounds("exp-close").unwrap();
    vcx.simulate_click(close.center(), gpui::Modifiers::none());
    wait_until(vcx, "Close to close the dialog", |c| {
        view.read_with(c, |v, _| v.tools.qa_export().is_none())
    });
}
